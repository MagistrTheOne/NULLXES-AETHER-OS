# ELF64 boot application bundle, independent user images.
.section .rodata.aether_apps,"a",@progbits
.balign 4096
.globl aether_worker_start
aether_worker_start:
    .byte 0x7f, 0x45, 0x4c, 0x46, 2, 1, 1, 0
    .zero 8
    .short 2, 62
    .long 1
    .quad 0x400000000000
    .quad 64
    .quad 0
    .long 0
    .short 64, 56, 2, 0, 0, 0
    .long 1, 5
    .quad aether_worker_code - aether_worker_start
    .quad 0x400000000000, 0
    .quad aether_worker_code_end - aether_worker_code
    .quad aether_worker_code_end - aether_worker_code
    .quad 4096
    .long 1, 6
    .quad aether_worker_data - aether_worker_start
    .quad 0x400000010000, 0
    .quad 8, 4096
    .quad 4096
    .balign 4096
aether_worker_code:

    mov eax, 5
    int 0x80
    test rax, rax
    jz .Lworker_fail
    mov r12, rax
    movabs rbx, 0x400000010000
    cmp qword ptr [rbx], 0x11223344
    jne .Lworker_fail
    cmp qword ptr [rbx + 8], 0
    jne .Lworker_fail
    mov [rbx + 8], r12
    mov eax, 6
    int 0x80
    mov r13, rax
.Lworker_loop:
    mov ecx, 10000
.Lworker_compute:
    imul r14, r14, 1664525
    add r14, 1013904223
    dec ecx
    jnz .Lworker_compute
    cmp [rbx + 8], r12
    jne .Lworker_fail
    mov eax, 6
    int 0x80
    sub rax, r13
    cmp rax, 30
    jb .Lworker_loop
    mov eax, 6
    int 0x80
    mov r13, rax
    mov eax, 8
    mov edi, 8
    int 0x80
    test rax, rax
    jne .Lworker_fail
    mov eax, 6
    int 0x80
    sub rax, r13
    cmp rax, 8
    jb .Lworker_fail
    cmp [rbx + 8], r12
    jne .Lworker_fail
    mov eax, 7
    int 0x80
    test rax, rax
    jne .Lworker_fail
    mov eax, 2
    xor edi, edi
    int 0x80
.Lworker_fail:
    mov eax, 2
    mov edi, 1
    int 0x80
    ud2
aether_worker_code_end:
    .balign 4096
aether_worker_data:
    .quad 0x11223344
.globl aether_worker_end
aether_worker_end:
.balign 4096
.globl aether_fault_start
aether_fault_start:
    .byte 0x7f, 0x45, 0x4c, 0x46, 2, 1, 1, 0
    .zero 8
    .short 2, 62
    .long 1
    .quad 0x400000000000
    .quad 64
    .quad 0
    .long 0
    .short 64, 56, 1, 0, 0, 0
    .long 1, 5
    .quad aether_fault_code - aether_fault_start
    .quad 0x400000000000, 0
    .quad aether_fault_code_end - aether_fault_code
    .quad aether_fault_code_end - aether_fault_code
    .quad 4096
    .balign 4096
aether_fault_code:

    ud2
aether_fault_code_end:
.globl aether_fault_end
aether_fault_end:
.text
