//! Build a self-contained GDT, TSS and two IDTs before the UEFI exit.

use core::arch::{asm, global_asm, x86_64::__cpuid};
use core::mem::{offset_of, size_of};
use core::ptr;

use crate::{elf::PAGE, kernel_loader::Pages};
use uefi::{Status, boot::MemoryType};

const PAGE_BYTES: usize = PAGE as usize;
const CONTEXT: usize = 3 * PAGE_BYTES;
const TSS: usize = CONTEXT + 256;
const TSS_BYTES: usize = 104;

pub(crate) struct Cpu {
    pub(crate) physical_limit: u64,
    pub(crate) uc_bits: u64,
    cs: u16,
}

// Rust 1.91 exposes __cpuid as unsafe; newer stable toolchains make it safe.
#[allow(unused_unsafe)]
fn cpuid(leaf: u32) -> core::arch::x86_64::CpuidResult {
    // SAFETY: x86_64 UEFI executes on a CPU with CPUID support.
    unsafe { __cpuid(leaf) }
}

fn msr(index: u32) -> u64 {
    let lo: u32;
    let hi: u32;
    // SAFETY: EFI runs at CPL 0. Callers check support for every MSR read here.
    unsafe {
        asm!("rdmsr", in("ecx") index, out("eax") lo, out("edx") hi,
            options(nomem, nostack, preserves_flags));
    }
    (u64::from(hi) << 32) | u64::from(lo)
}

impl Cpu {
    pub(crate) fn inspect() -> uefi::Result<Self> {
        let cs: u16;
        let cr0: u64;
        let cr4: u64;
        // SAFETY: x86_64 EFI applications execute in long mode at CPL 0.
        unsafe {
            asm!("mov {0:x}, cs", out(reg) cs, options(nomem, nostack, preserves_flags));
            asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags));
            asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
        }
        if cs & 7 != 0 || !(1..256).contains(&(cs >> 3))
            || cr0 & 0x8000_0001 != 0x8000_0001
            || cr4 & (1 << 5) == 0
            || cr4 & ((1 << 12) | (1 << 17) | (1 << 23)) != 0
        {
            return Err(Status::UNSUPPORTED.into());
        }
        let access: u32;
        let usable: u8;
        // SAFETY: LAR checks selector validity without dereferencing a Rust
        // pointer. The existing descriptor must remain usable for the interim IDT.
        unsafe {
            asm!("lar {access:e}, {selector:e}", "setz {usable}",
                selector = in(reg) u32::from(cs), access = out(reg) access,
                usable = lateout(reg_byte) usable, options(nomem, nostack));
        }
        // Present, DPL 0, code/data descriptor, executable, L=1, D=0.
        if usable == 0 || access & 0x0060_f800 != 0x0020_9800 {
            return Err(Status::UNSUPPORTED.into());
        }
        if cpuid(0).eax < 1
            || cpuid(1).edx & ((1 << 5) | (1 << 16)) != ((1 << 5) | (1 << 16))
            || cpuid(0x8000_0000).eax < 0x8000_0008
            || cpuid(0x8000_0001).edx & ((1 << 20) | (1 << 29)) != ((1 << 20) | (1 << 29))
            || msr(0xc000_0080) & (1 << 10) == 0
        {
            return Err(Status::UNSUPPORTED.into());
        }
        let bits = cpuid(0x8000_0008).eax & 0xff;
        if !(32..=52).contains(&bits) {
            return Err(Status::UNSUPPORTED.into());
        }
        let pat = msr(0x277);
        let uc = (0..8).find(|&index| (pat >> (index * 8)) & 0xff == 0)
            .ok_or(Status::UNSUPPORTED)? as u64;
        if pat & 0xff != 6 {
            return Err(Status::UNSUPPORTED.into());
        }
        let uc_bits = ((uc & 1) << 3) | ((uc & 2) << 3) | ((uc & 4) << 5);
        Ok(Self { physical_limit: 1u64 << bits, uc_bits, cs })
    }
}

#[repr(C, packed)]
struct DescriptorPointer {
    limit: u16,
    base: u64,
}

#[repr(C)]
struct Context {
    stack_top: u64,
    root: u64,
    boot_info: u64,
    entry: u64,
    gdt: DescriptorPointer,
    interim_idt: DescriptorPointer,
    idt: DescriptorPointer,
    data_selector: u16,
    tss_selector: u16,
}

const _: () = assert!(CONTEXT + size_of::<Context>() <= TSS);

pub(crate) struct Transition {
    pub(crate) storage: Pages,
}

fn gate(bytes: &mut [u8], target: u64, selector: u16, ist: u8) {
    bytes[..2].copy_from_slice(&(target as u16).to_le_bytes());
    bytes[2..4].copy_from_slice(&selector.to_le_bytes());
    bytes[4] = ist;
    bytes[5] = 0x8e; // present, DPL 0, 64-bit interrupt gate
    bytes[6..8].copy_from_slice(&((target >> 16) as u16).to_le_bytes());
    bytes[8..12].copy_from_slice(&((target >> 32) as u32).to_le_bytes());
}

unsafe extern "sysv64" {
    fn aether_transition(context: *const Context) -> !;
    static aether_transition_end: u8;
    static aether_trap: u8;
    static aether_double_fault: u8;
}

impl Transition {
    pub(crate) fn code_range() -> uefi::Result<(u64, u64)> {
        let start = aether_transition as *const () as u64;
        // SAFETY: The symbol is defined by the assembly block below. Only
        // its address is used, with no memory read.
        let end = unsafe { ptr::addr_of!(aether_transition_end) } as u64;
        let first_page = start & !(PAGE - 1);
        let last_end = end.checked_add(PAGE - 1).ok_or(Status::BAD_BUFFER_SIZE)? & !(PAGE - 1);
        if end <= start {
            return Err(Status::COMPROMISED_DATA.into());
        }
        Ok((first_page, last_end - first_page))
    }

    pub(crate) fn new(cpu: &Cpu, root: u64, stack_top: u64, boot_info: u64, entry: u64) -> uefi::Result<Self> {
        let mut storage = Pages::allocate(8, MemoryType::LOADER_DATA)?;
        let base = storage.address();
        let code_index = usize::from(cpu.cs >> 3);
        let data_index = if code_index == 1 { 2 } else { 1 };
        let tss_index = if matches!(code_index, 3 | 4) { 5 } else { 3 };
        let tss_address = base + TSS as u64;
        let tss_low = (TSS_BYTES as u64 - 1)
            | ((tss_address & 0xff_ffff) << 16)
            | (0x89 << 40)
            | (((tss_address >> 24) & 0xff) << 56);
        let data = storage.bytes_mut();
        for (index, descriptor) in [
            (code_index, 0x0020_9b00_0000_0000u64),
            (data_index, 0x0000_9300_0000_0000),
            (tss_index, tss_low),
            (tss_index + 1, tss_address >> 32),
        ] {
            data[index * 8..index * 8 + 8].copy_from_slice(&descriptor.to_le_bytes());
        }
        let tss = &mut data[TSS..TSS + TSS_BYTES];
        tss[4..12].copy_from_slice(&stack_top.to_le_bytes()); // RSP0
        tss[36..44].copy_from_slice(&(base + 6 * PAGE).to_le_bytes()); // IST1
        tss[44..52].copy_from_slice(&(base + 8 * PAGE).to_le_bytes()); // IST2
        tss[102..104].copy_from_slice(&(TSS_BYTES as u16).to_le_bytes()); // no I/O bitmap
        // SAFETY: These are addresses of assembly labels within code_range.
        let (trap, double_fault) = unsafe {
            (ptr::addr_of!(aether_trap) as u64, ptr::addr_of!(aether_double_fault) as u64)
        };
        for vector in 0..256 {
            let target = if vector == 8 { double_fault } else { trap };
            let offset = vector * 16;
            gate(&mut data[PAGE_BYTES + offset..PAGE_BYTES + offset + 16], target, cpu.cs, 0);
            gate(
                &mut data[2 * PAGE_BYTES + offset..2 * PAGE_BYTES + offset + 16],
                target,
                cpu.cs,
                if vector == 8 { 2 } else { 1 },
            );
        }
        let context = Context {
            stack_top, root, boot_info, entry,
            gdt: DescriptorPointer { limit: 256 * 8 - 1, base },
            interim_idt: DescriptorPointer { limit: 4095, base: base + PAGE },
            idt: DescriptorPointer { limit: 4095, base: base + 2 * PAGE },
            data_selector: (data_index * 8) as u16,
            tss_selector: (tss_index * 8) as u16,
        };
        // SAFETY: The context offset is aligned and within the allocation,
        // and size_of was checked against the following TSS storage.
        unsafe { data.as_mut_ptr().add(CONTEXT).cast::<Context>().write(context) };
        Ok(Self { storage })
    }

    /// # Safety
    /// Boot Services have exited. All prepared regions must stay allocated
    /// and the transition text and context must be mapped in both spaces.
    pub(crate) unsafe fn enter(self) -> ! {
        // SAFETY: Context was initialized by new at this in-bounds offset.
        let context = unsafe { self.storage.base.as_ptr().add(CONTEXT).cast::<Context>() };
        core::mem::forget(self);
        // SAFETY: The caller guarantees the handoff invariants above.
        unsafe { aether_transition(context) }
    }
}

global_asm!(
    r#"
        .text
        .p2align 4
        .globl aether_transition
    aether_transition:
        cli
        cld
        mov rbx, rdi
        mov rsp, [rbx + {stack}]
        lidt [rbx + {interim}]
        lgdt [rbx + {gdt}]
        mov ax, [rbx + {data}]
        mov ss, ax
        mov ds, ax
        mov es, ax
        xor eax, eax
        lldt ax
        mov ax, [rbx + {tss}]
        ltr ax
        lidt [rbx + {idt}]

        lea rsi, [rip + .Laether_exit_ok]
    .Laether_exit_print:
        lodsb
        test al, al
        jz .Laether_switch
        out 0xe9, al
        jmp .Laether_exit_print
    .Laether_switch:
        mov ecx, 0xc0000080
        rdmsr
        bts eax, 11
        wrmsr
        mov rax, cr4
        btr rax, 7
        mov cr4, rax
        mov rax, [rbx + {root}]
        mov cr3, rax
        mov rax, cr0
        bts rax, 16
        mov cr0, rax

        mov rdi, [rbx + {boot}]
        mov rax, [rbx + {entry}]
        xor ebp, ebp
        call rax
        lea rsi, [rip + .Laether_returned]
        jmp .Laether_fatal

        .globl aether_trap
    aether_trap:
        lea rsi, [rip + .Laether_exception]
        jmp .Laether_fatal

        .globl aether_double_fault
    aether_double_fault:
        lea rsi, [rip + .Laether_double]
    .Laether_fatal:
        cli
        cld
    .Laether_print:
        lodsb
        test al, al
        jz .Laether_halt
        out 0xe9, al
        jmp .Laether_print
    .Laether_halt:
        hlt
        jmp .Laether_halt
    .Laether_exit_ok:
        .asciz "AETHER EXIT BOOT SERVICES OK\n"
    .Laether_returned:
        .asciz "AETHER UNEXPECTED KERNEL RETURN\n"
    .Laether_exception:
        .asciz "AETHER EARLY EXCEPTION OR NMI\n"
    .Laether_double:
        .asciz "AETHER DOUBLE FAULT\n"
        .globl aether_transition_end
    aether_transition_end:
    "#,
    stack = const offset_of!(Context, stack_top),
    interim = const offset_of!(Context, interim_idt),
    gdt = const offset_of!(Context, gdt),
    data = const offset_of!(Context, data_selector),
    tss = const offset_of!(Context, tss_selector),
    idt = const offset_of!(Context, idt),
    root = const offset_of!(Context, root),
    boot = const offset_of!(Context, boot_info),
    entry = const offset_of!(Context, entry),
);
