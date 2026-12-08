//! STAGE 04.3: bounded Ring 3 bootstrap and negative privilege tests.
//! Runs before IRQ0 is armed; not a schedulable process or general syscall ABI.
use core::{arch::{asm, global_asm}, ptr, sync::atomic::{AtomicU64, Ordering}};
use crate::{cpu, debug, syscall, memory::vmm::Mapper};

pub(crate) const USER_BASE: u64 = 0x4000_0000_0000;
const STACK: u64 = USER_BASE + 0x2000; // unmapped guard page below
const TOP: u64 = STACK + 4096;
pub(crate) const USER_CS: u64 = 0x803;
pub(crate) const USER_SS: u64 = 0x80b;
const GDT_ENTRIES: usize = 258;
#[repr(C, packed)]
struct Gdtr { limit: u16, base: u64 }
#[repr(align(16))]
struct KernelStack([u8; 32768]);
static mut ENTRY_STACK: KernelStack = KernelStack([0; 32768]);
static mut GDT: [u64; GDT_ENTRIES] = [0; GDT_ENTRIES];
#[unsafe(no_mangle)]
static mut AETHER_USER_RETURN_RSP: u64 = 0;
#[unsafe(no_mangle)]
static mut AETHER_USER_KERNEL_SS: u16 = 0;
static TSS_BASE: AtomicU64 = AtomicU64::new(0);
/// Scheduler only: IF=0, supervisor stack mapped in all roots.
pub(crate) unsafe fn set_rsp0(top: u64) {
    let tss = TSS_BASE.load(Ordering::Relaxed);
    assert!(tss != 0 && top & 15 == 0);
    unsafe { ptr::write_unaligned((tss + 4) as *mut u64, top); }
}
static PHASE: AtomicU64 = AtomicU64::new(0);
static EXIT_CODE: AtomicU64 = AtomicU64::new(u64::MAX);
#[repr(C)]
struct Trap {
    r15: u64, r14: u64, r13: u64, r12: u64, r11: u64, r10: u64, r9: u64, r8: u64,
    rdi: u64, rsi: u64, rbp: u64, rbx: u64, rdx: u64, rcx: u64, rax: u64,
    error: u64, rip: u64, cs: u64, flags: u64, rsp: u64, ss: u64,
}
const _: () = assert!(core::mem::size_of::<Trap>() == 168);
unsafe extern "sysv64" {
    fn aether_enter_user(rip: u64, rsp: u64);
    static aether_user_start: u8;
    static aether_user_end: u8;
    static aether_user_gate_resume: u8;
    static aether_user_pf: u8;
    static aether_user_pf_resume: u8;
    static aether_user_gp: u8;
    static aether_user_gp_resume: u8;
}
fn offset(label: *const u8) -> u64 {
    label as u64 - ptr::addr_of!(aether_user_start) as u64
}
fn fail(reason: &[u8]) -> ! {
    debug::write(b"AETHER RING3 FAILED: ");
    debug::write(reason);
    debug::write(b"\n");
    unsafe { cpu::halt_forever() }
}

fn descriptors() -> Result<(), &'static str> {
    let mut old = Gdtr { limit: 0, base: 0 };
    let tr: u16;
    unsafe {
        asm!("sgdt [{}]", in(reg) &mut old, options(nostack, preserves_flags));
        asm!("str {0:x}", out(reg) tr, options(nomem, nostack, preserves_flags));
    }
    if old.limit != 2047 || tr & 7 != 0 || tr == 0 || tr as usize + 15 > old.limit as usize {
        return Err("unexpected loader GDT/TSS");
    }
    let gdt = ptr::addr_of_mut!(GDT).cast::<u64>();
    unsafe {
        ptr::copy_nonoverlapping(old.base as *const u64, gdt, 256);
        gdt.add(256).write(0x0020_fb00_0000_0000); // present DPL3 64-bit code
        gdt.add(257).write(0x0000_f300_0000_0000); // present DPL3 data
        let low = gdt.add(tr as usize / 8).read();
        let high = gdt.add(tr as usize / 8 + 1).read();
        if (low >> 40) & 0x8f != 0x8b { return Err("invalid busy TSS"); }
        let tss = ((low >> 16) & 0xff_ffff) | ((low >> 32) & 0xff00_0000) | ((high & 0xffff_ffff) << 32);
        if tss == 0 { return Err("null TSS"); }
        TSS_BASE.store(tss, Ordering::Relaxed);
        let top = ptr::addr_of_mut!(ENTRY_STACK.0).cast::<u8>().add(32768) as u64;
        // TR hidden cache still refers to the same loader-owned TSS.
        // RSP0 is unaligned at byte offset 4; preserve existing IST1/IST2.
        ptr::write_unaligned((tss + 4) as *mut u64, top);
        let new = Gdtr { limit: (GDT_ENTRIES * 8 - 1) as u16, base: gdt as u64 };
        asm!("lgdt [{}]", in(reg) &new, options(readonly, nostack, preserves_flags));
    }
    Ok(())
}

pub(crate) fn validate(mapper: &mut Mapper) -> Result<(), &'static str> {
    if cpu::instructions::read_rflags() & 0x200 != 0 { return Err("ring3 setup IF set"); }
    descriptors()?;
    let start = ptr::addr_of!(aether_user_start);
    let size = offset(ptr::addr_of!(aether_user_end)) as usize;
    if size == 0 || size > 4096 { return Err("user image size"); }
    let frames_before = crate::memory::free_count();
    let tables_before = mapper.arena_used();
    let image = unsafe { core::slice::from_raw_parts(start, size) };
    let mut a = mapper.create_space()?;
    let mut b = match mapper.create_space() {
        Ok(space) => space,
        Err(e) => { mapper.destroy_space(a)?; return Err(e); }
    };
    let outcome = (|| -> Result<(), &'static str> {
        mapper.populate(&mut a, USER_BASE, image, true)?;
        mapper.populate(&mut b, USER_BASE, image, true)?;
        mapper.populate(&mut a, STACK, &[], false)?;
        mapper.populate(&mut b, STACK, &[], false)?;
        if a.root() == b.root() { return Err("duplicate process CR3"); }
        debug::write(b"AETHER USER GDT TSS READY\n");
        debug::write(b"AETHER USER RX RW-NX MAPPINGS READY\n");
        debug::write(b"AETHER PRIVATE PROCESS ROOTS READY\n");
        let kernel_root = unsafe { cpu::instructions::read_cr3() };
        for (space, marker) in [(&a, 0xaaaa_1234u64), (&b, 0xbbbb_5678u64)] {
            unsafe {
                space.with_active(|| {
                    if cpu::instructions::read_cr3() != space.root() { fail(b"wrong CR3"); }
                    ptr::write_volatile(STACK as *mut u64, marker);
                })?;
            }
            if unsafe { cpu::instructions::read_cr3() } != kernel_root { return Err("CR3 not restored"); }
        }
        for (space, marker) in [(&a, 0xaaaa_1234u64), (&b, 0xbbbb_5678u64)] {
            unsafe {
                space.with_active(|| {
                    if ptr::read_volatile(STACK as *const u64) != marker { fail(b"private VA alias or stale TLB"); }
                    PHASE.store(1, Ordering::Relaxed);
                    EXIT_CODE.store(u64::MAX, Ordering::Relaxed);
                    aether_enter_user(USER_BASE, TOP);
                    if PHASE.load(Ordering::Relaxed) != 5 || EXIT_CODE.load(Ordering::Relaxed) != 0 {
                        fail(b"private user context exit");
                    }
                    if ptr::read_volatile(STACK as *const u64) != marker { fail(b"private data changed"); }
                })?;
            }
        }
        debug::write(b"AETHER PROCESS CR3 TLB ISOLATION PASS\n");
        debug::write(b"AETHER TWO PRIVATE RING3 CONTEXTS PASS\n");
        if crate::memory::vmm::user_access(USER_BASE, 1, false) { return Err("kernel root user mapping leaked"); }
        Ok(())
    })();
    mapper.destroy_space(a)?;
    mapper.destroy_space(b)?;
    if crate::memory::free_count() != frames_before || mapper.arena_used() != tables_before {
        return Err("address space resource leak");
    }
    outcome?;
    debug::write(b"AETHER PROCESS FRAME TABLE RECLAIM PASS\n");
    debug::write(b"AETHER PROCESS ADDRESS SPACE VALIDATION PASS\n");
    debug::write(b"AETHER SYSCALL ABI VALIDATION PASS\n");
    debug::write(b"AETHER RING3 VALIDATION PASS\n");
    Ok(())
}

// All gates enter with IF=0. Assembly supplies vector and normalized error.
#[unsafe(no_mangle)]
extern "sysv64" fn aether_user_trap(frame: &mut Trap, vector: u64) -> u64 {
    if frame.cs != USER_CS || frame.ss != USER_SS || frame.rsp < STACK || frame.rsp > TOP
        || frame.flags & (0x3000 | 0x200) != 0 {
        fail(b"invalid user trap frame");
    }
    let phase = PHASE.load(Ordering::Relaxed);
    match (vector, phase) {
        (128, 1) if frame.rax == 0x1234 &&
            frame.rip == USER_BASE + offset(ptr::addr_of!(aether_user_gate_resume)) => {
            debug::write(b"AETHER CPL3 ENTRY AND GATE PASS\n");
            frame.rax = 0x5678;
            PHASE.store(2, Ordering::Relaxed);
        }
        (14, 2) if frame.error & 0x1f == 5 &&
            frame.rip == USER_BASE + offset(ptr::addr_of!(aether_user_pf)) => {
            if unsafe { cpu::instructions::read_cr2() } != 0x200000 { fail(b"unexpected CR2"); }
            frame.rip = USER_BASE + offset(ptr::addr_of!(aether_user_pf_resume));
            debug::write(b"AETHER USER KERNEL READ DENIED PASS\n");
            PHASE.store(3, Ordering::Relaxed);
        }
        (13, 3) if frame.error == 0 &&
            frame.rip == USER_BASE + offset(ptr::addr_of!(aether_user_gp)) => {
            frame.rip = USER_BASE + offset(ptr::addr_of!(aether_user_gp_resume));
            debug::write(b"AETHER USER PRIVILEGED CLI DENIED PASS\n");
            PHASE.store(4, Ordering::Relaxed);
        }
        (128, 4) => {
            let args = [frame.rdi, frame.rsi, frame.rdx, frame.r10, frame.r8, frame.r9];
            match syscall::dispatch(frame.rax, args) {
                syscall::Outcome::Return(value) => frame.rax = value,
                syscall::Outcome::Exit(code) => {
                    EXIT_CODE.store(code as u64, Ordering::Relaxed);
                    PHASE.store(5, Ordering::Relaxed);
                    debug::write(b"AETHER USER RETURN TO KERNEL PASS\n");
                    return 1;
                }
            }
        }
        _ => fail(b"unexpected user trap"),
    }
    0
}

global_asm!(r#"
.text
.globl aether_enter_user
aether_enter_user:
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    mov [rip + AETHER_USER_RETURN_RSP], rsp
    mov ax, ss
    mov [rip + AETHER_USER_KERNEL_SS], ax
    push 0x80b
    push rsi
    push 2
    push 0x803
    push rdi
    xor eax, eax
    xor ebx, ebx
    xor ecx, ecx
    xor edx, edx
    xor ebp, ebp
    xor esi, esi
    xor edi, edi
    xor r8d, r8d
    xor r9d, r9d
    xor r10d, r10d
    xor r11d, r11d
    xor r12d, r12d
    xor r13d, r13d
    xor r14d, r14d
    xor r15d, r15d
    iretq

.globl aether_user_gate
aether_user_gate:
    push 0
    push 128
    jmp .Luser_trap
.globl aether_user_pf_gate
aether_user_pf_gate:
    push 14
    jmp .Luser_trap
.globl aether_user_gp_gate
aether_user_gp_gate:
    push 13
.Luser_trap:
    cld
    # Remove vector from stack without losing any user register.
    # Save all GPRs, then move vector to argument and normalize by copying
    # the register block upward by one word.
    push rax
    push rcx
    push rdx
    push rbx
    push rbp
    push rsi
    push rdi
    push r8
    push r9
    push r10
    push r11
    push r12
    push r13
    push r14
    push r15
    mov rsi, [rsp + 120]
    lea rdi, [rsp + 120]
    lea rcx, [rsp + 112]
    mov edx, 15
.Lshift:
    mov rax, [rcx]
    mov [rdi], rax
    sub rcx, 8
    sub rdi, 8
    dec edx
    jnz .Lshift
    add rsp, 8
    mov r12, rsp
    mov rdi, rsp
    and rsp, -16
    call aether_user_trap
    test rax, rax
    jnz .Luser_return
    mov rsp, r12
    pop r15
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdi
    pop rsi
    pop rbp
    pop rbx
    pop rdx
    pop rcx
    pop rax
    add rsp, 8
    iretq
.Luser_return:
    mov rsp, [rip + AETHER_USER_RETURN_RSP]
    mov qword ptr [rip + AETHER_USER_RETURN_RSP], 0
    mov ax, [rip + AETHER_USER_KERNEL_SS]
    mov ss, ax
    mov ds, ax
    mov es, ax
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    ret

# Relocation-free user payload copied into an independent RX page.
.globl aether_user_start
aether_user_start:
    mov eax, 0x1234
    push rax
    pop rax
    int 0x80
.globl aether_user_gate_resume
aether_user_gate_resume:
    cmp eax, 0x5678
    jne .Luser_bad
    mov edi, 0x200000
.globl aether_user_pf
aether_user_pf:
    mov rax, [rdi]
.globl aether_user_pf_resume
aether_user_pf_resume:
.globl aether_user_gp
aether_user_gp:
    cli
.globl aether_user_gp_resume
aether_user_gp_resume:
    # ABI version
    xor eax, eax
    int 0x80
    cmp rax, 1
    jne .Luser_fail
    # Unknown syscall must return -ENOSYS
    mov eax, 0xffff
    int 0x80
    cmp rax, -38
    jne .Luser_fail
    # Supervisor pointer, unmapped guard, cross-page and overflow rejection
    mov eax, 1
    mov edi, 0x200000
    mov esi, 8
    int 0x80
    cmp rax, -14
    jne .Luser_fail
    mov eax, 1
    movabs rdi, 0x400000001000
    mov esi, 8
    int 0x80
    cmp rax, -14
    jne .Luser_fail
    mov eax, 1
    movabs rdi, 0x400000000fff
    mov esi, 2
    int 0x80
    cmp rax, -14
    jne .Luser_fail
    mov eax, 1
    mov rdi, -4
    mov esi, 8
    int 0x80
    cmp rax, -14
    jne .Luser_fail
    mov eax, 1
    mov esi, 257
    int 0x80
    cmp rax, -22
    jne .Luser_fail
    # Copyout to RX code must fail.
    mov eax, 4
    movabs rdi, 0x400000000000
    int 0x80
    cmp rax, -14
    jne .Luser_fail
    # Copyout to stack must succeed and update user memory.
    sub rsp, 16
    mov qword ptr [rsp], 0
    mov eax, 4
    mov rdi, rsp
    int 0x80
    test rax, rax
    jne .Luser_fail
    cmp qword ptr [rsp], 1
    jne .Luser_fail
    add rsp, 16
    mov eax, 3
    int 0x80
    movabs rbx, 0x400000000000
    cmp rax, rbx
    jne .Luser_fail
    # Valid bounded copyin, from the sealed RX page.
    mov eax, 1
    lea rdi, [rip + .Labi_message]
    lea rsi, [rip + .Labi_message_end]
    sub rsi, rdi
    int 0x80
    cmp rax, rsi
    jne .Luser_fail
    mov eax, 2
    xor edi, edi
    int 0x80
.Luser_fail:
    mov eax, 2
    mov edi, 1
    int 0x80
.Luser_bad:
    ud2
.Labi_message:
    .ascii "AETHER USER SYSCALL COPYIN COPYOUT PASS\n"
.Labi_message_end:
.globl aether_user_end
aether_user_end:
"#);
