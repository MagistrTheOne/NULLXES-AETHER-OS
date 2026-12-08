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
    # New task must start with zero XMM state and default x87 stack.
    movq rax, xmm7
    test rax, rax
    jne .Lworker_fail
    movq xmm7, r12
    fild qword ptr [rbx + 8]
    mov eax, 15
    int 0x80
    mov [rbx + 40], rax
    test eax, 4
    jz .Lno_avx_start
    # Place the distinct PID in the high 128 bits of YMM6 as well.
    vpxor xmm6, xmm6, xmm6
    vinsertf128 ymm6, ymm6, xmm7, 1
.Lno_avx_start:
    cmp r12, 1
    jne .Lipc_reader
    # PID1: write RAMFS, block on peer mailbox, then publish bytes to pipe.
    mov eax, 9
    lea rdi, [rip + .Lram_path]
    mov esi, 11
    mov edx, 1
    int 0x80
    test rax, rax
    js .Lworker_fail
    mov r15, rax
    mov eax, 11
    mov rdi, r15
    lea rsi, [rip + .Lpayload]
    mov edx, 8
    int 0x80
    cmp rax, 8
    jne .Lworker_fail
    mov eax, 12
    mov rdi, r15
    int 0x80
    test rax, rax
    jne .Lworker_fail
    mov eax, 14
    lea rdi, [rbx + 16]
    mov esi, 8
    lea rdx, [rbx + 24]
    int 0x80
    cmp rax, 8
    jne .Lworker_fail
    cmp qword ptr [rbx + 24], 2
    jne .Lworker_fail
    mov rax, [rip + .Lpayload]
    cmp [rbx + 16], rax
    jne .Lworker_fail
    mov eax, 11
    xor edi, edi
    lea rsi, [rbx + 16]
    mov edx, 8
    int 0x80
    cmp rax, 8
    jne .Lworker_fail
    mov eax, 12
    xor edi, edi
    int 0x80
    test rax, rax
    jne .Lworker_fail
    jmp .Lipc_done
.Lipc_reader:
    # PID2: send a message, then read the inherited pipe (may block).
    mov eax, 8
    mov edi, 3
    int 0x80
    mov eax, 13
    mov edi, 1
    lea rsi, [rip + .Lpayload]
    mov edx, 8
    int 0x80
    cmp rax, 8
    jne .Lworker_fail
    mov eax, 10
    xor edi, edi
    lea rsi, [rbx + 16]
    mov edx, 8
    int 0x80
    cmp rax, 8
    jne .Lworker_fail
    mov rax, [rip + .Lpayload]
    cmp [rbx + 16], rax
    jne .Lworker_fail
    # Last writer closed; subsequent empty read returns EOF.
    mov eax, 10
    xor edi, edi
    lea rsi, [rbx + 16]
    mov edx, 8
    int 0x80
    test rax, rax
    jne .Lworker_fail
    mov eax, 12
    xor edi, edi
    int 0x80
    test rax, rax
    jne .Lworker_fail
    # Read the shared RAMFS inode using an independent descriptor.
    mov eax, 9
    lea rdi, [rip + .Lram_path]
    mov esi, 11
    xor edx, edx
    int 0x80
    test rax, rax
    js .Lworker_fail
    mov r15, rax
    mov eax, 10
    mov rdi, r15
    lea rsi, [rbx + 32]
    mov edx, 8
    int 0x80
    cmp rax, 8
    jne .Lworker_fail
    mov rax, [rip + .Lpayload]
    cmp [rbx + 32], rax
    jne .Lworker_fail
    mov eax, 12
    mov rdi, r15
    int 0x80
    test rax, rax
    jne .Lworker_fail
.Lipc_done:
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
    movq rax, xmm7
    cmp rax, r12
    jne .Lworker_fail
    fistp qword ptr [rbx + 48]
    cmp [rbx + 48], r12
    jne .Lworker_fail
    test qword ptr [rbx + 40], 4
    jz .Lno_avx_end
    vextractf128 xmm5, ymm6, 1
    movq rax, xmm5
    cmp rax, r12
    jne .Lworker_fail
    vzeroupper
.Lno_avx_end:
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
 .Lram_path:
    .ascii "/tmp/shared"
.Lpayload:
    .ascii "AETHER05"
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
    # This unprivileged image has no filesystem capability.
    mov eax, 9
    xor edi, edi
    xor esi, esi
    xor edx, edx
    int 0x80
    cmp rax, -13
    jne .Lfault_policy_failed
    ud2
.Lfault_policy_failed:
    mov eax, 2
    mov edi, 1
    int 0x80
    ud2
aether_fault_code_end:
.globl aether_fault_end
aether_fault_end:
.text
