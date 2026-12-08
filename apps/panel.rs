#![no_std]
#![no_main]
// AETHER PANEL: a native external ELF app, loaded from disk. All display and
// input operations use the process-owned GUI IPC ABI, not kernel pointers.
use core::arch::{asm,global_asm};
global_asm!(r#"
.section .text.entry,"ax"
.global _start
_start:
    sub rsp, 672
    mov eax,20
    mov edi,160
    mov esi,96
    int 0x80
    test rax,rax
    jnz .Lerror
    mov r12d,0x00402010
.Lredraw:
    xor r13d,r13d
.Lrow:
    xor r14d,r14d
.Lpixel:
    mov eax,r14d
    shl eax,1
    and eax,255
    mov ecx,r13d
    shl ecx,9
    or eax,ecx
    xor eax,r12d
    and eax,0xffffff
    cmp r13d,2
    jb .Lgold
    cmp r13d,94
    jae .Lgold
    cmp r14d,2
    jb .Lgold
    cmp r14d,158
    jb .Lstore
.Lgold:
    mov eax,0xd4af37
.Lstore:
    mov [rsp+r14*4],eax
    inc r14d
    cmp r14d,160
    jb .Lpixel
    mov eax,21
    imul edi,r13d,160
    mov rsi,rsp
    mov edx,160
    int 0x80
    cmp rax,160
    jne .Lerror
    inc r13d
    cmp r13d,96
    jb .Lrow
    mov eax,22
    int 0x80
    test rax,rax
    jnz .Lerror
    mov eax,23
    lea rdi,[rsp+640]
    int 0x80
    cmp rax,1
    jne .Lerror
    cmp dword ptr [rsp+640],1
    jne .Lchange
    cmp dword ptr [rsp+644],1
    je .Lexit
.Lchange:
    xor r12d,0x00a08020
    mov eax,8
    mov edi,5
    int 0x80
    jmp .Lredraw
.Lexit:
    xor edi,edi
    jmp .Lfinish
.Lerror:
    mov edi,1
.Lfinish:
    mov eax,2
    int 0x80
    ud2
"#);
#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>)->! {
    unsafe{asm!("int 0x80","ud2",in("rax")2u64,in("rdi")1u64,options(noreturn));}
}
