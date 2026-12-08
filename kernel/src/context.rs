//! IRQ frame ABI: 15 GPRs followed by the long-mode hardware frame.
use core::arch::global_asm;
#[repr(C)]
pub(crate) struct Frame {
    pub(crate) r15: u64,
    pub(crate) r14: u64,
    pub(crate) r13: u64,
    pub(crate) r12: u64,
    pub(crate) r11: u64,
    pub(crate) r10: u64,
    pub(crate) r9: u64,
    pub(crate) r8: u64,
    pub(crate) rdi: u64,
    pub(crate) rsi: u64,
    pub(crate) rbp: u64,
    pub(crate) rbx: u64,
    pub(crate) rdx: u64,
    pub(crate) rcx: u64,
    pub(crate) rax: u64,
    pub(crate) rip: u64,
    pub(crate) cs: u64,
    pub(crate) rflags: u64,
    pub(crate) rsp: u64,
    pub(crate) ss: u64,
}
const _: () = assert!(core::mem::size_of::<Frame>() == 160);
unsafe extern "sysv64" {
    pub(crate) fn aether_enter_frame(frame: *const Frame) -> !;
    pub(crate) fn aether_busy_probe(counter: *const core::sync::atomic::AtomicU64, target: u64) -> u64;
}
global_asm!(r#"
.text
.globl aether_pit_irq0
aether_pit_irq0:
    cld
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
    mov rdi, rsp
    and rsp, -16
    call aether_pit_tick
    mov rsp, rax
    jmp .Lrestore_frame
.globl aether_reschedule_irq
aether_reschedule_irq:
    cld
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
    mov rdi, rsp
    and rsp, -16
    call aether_reschedule
    mov rsp, rax
    jmp .Lrestore_frame
.globl aether_enter_frame
aether_enter_frame:
    mov rsp, rdi
.Lrestore_frame:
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
    iretq

# Busy loop with live register sentinels. No calls, HLT, INT or yield.
.globl aether_busy_probe
aether_busy_probe:
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    mov rax, 0x1111
    mov rbx, 0x2222
    mov rcx, 0x3333
    mov rdx, 0x4444
    mov rbp, 0x5555
    mov r8, 0x8888
    mov r9, 0x9999
    mov r10, 0xaaaa
    mov r11, 0xbbbb
    mov r12, 0xcccc
    mov r13, 0xdddd
    mov r14, 0xeeee
    mov r15, 0xffff
.Lbusy:
    pause
    cmp [rdi], rsi
    jb .Lbusy
    cmp rax, 0x1111
    jne .Lprobe_fail
    cmp rbx, 0x2222
    jne .Lprobe_fail
    cmp rcx, 0x3333
    jne .Lprobe_fail
    cmp rdx, 0x4444
    jne .Lprobe_fail
    cmp rbp, 0x5555
    jne .Lprobe_fail
    cmp r8, 0x8888
    jne .Lprobe_fail
    cmp r9, 0x9999
    jne .Lprobe_fail
    cmp r10, 0xaaaa
    jne .Lprobe_fail
    cmp r11, 0xbbbb
    jne .Lprobe_fail
    cmp r12, 0xcccc
    jne .Lprobe_fail
    cmp r13, 0xdddd
    jne .Lprobe_fail
    cmp r14, 0xeeee
    jne .Lprobe_fail
    cmp r15, 0xffff
    jne .Lprobe_fail
    mov eax, 1
    jmp .Lprobe_done
.Lprobe_fail:
    xor eax, eax
.Lprobe_done:
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    ret
"#);
