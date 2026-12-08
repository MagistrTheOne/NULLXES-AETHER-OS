//! Cooperative SysV context switch, integer-only kernel target.
//! All switches occur on the BSP at ordinary function-call boundaries with IF=0.
use core::arch::global_asm;

#[repr(C)]
pub(crate) struct Context { pub(crate) rsp: usize }
impl Context { pub(crate) const fn empty() -> Self { Self { rsp: 0 } } }

unsafe extern "sysv64" {
    pub(crate) fn aether_switch(old: *mut Context, new: *const Context);
    pub(crate) fn aether_context_probe() -> u64;
}

global_asm!(r#"
.text
.globl aether_switch
aether_switch:
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    mov [rdi], rsp
    mov rsp, [rsi]
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    ret

# Verify the full SysV nonvolatile integer set across a real yield.
.globl aether_context_probe
aether_context_probe:
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    sub rsp, 8
    mov rbp, 0x12345678
    mov rbx, 0x23456789
    mov r12, 0x3456789a
    mov r13, 0x456789ab
    mov r14, 0x56789abc
    mov r15, 0x6789abcd
    call aether_task_yield
    xor eax, eax
    cmp rbp, 0x12345678
    jne 1f
    cmp rbx, 0x23456789
    jne 1f
    cmp r12, 0x3456789a
    jne 1f
    cmp r13, 0x456789ab
    jne 1f
    cmp r14, 0x56789abc
    jne 1f
    cmp r15, 0x6789abcd
    jne 1f
    mov eax, 1
1:
    add rsp, 8
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    ret
"#);
