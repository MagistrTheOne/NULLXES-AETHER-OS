# NULLXES ÆTHER OS — STAGE 03.2

Независимое ядро x86_64. Точка входа проверяет ABI загрузчика, отключает
маскируемые прерывания, сохраняет снимок CPU и останавливается в цикле
`hlt`. Ошибка ABI и panic переходят в тот же невозвращающийся цикл.
После успешной инициализации снимок доступен отладчику по символу
`AETHER_EARLY_CPU`.

Ядро выводит независимые маркеры входа, проверки BootInfo и инициализации
CPU через порт `0xE9`. Ручные команды staging и QEMU приведены
в [документации загрузчика](../bootloader/README.md).

## Ручная сборка в Windows PowerShell 5.1

Требуется rustup. Используется Rust 1.91.0 с предсобранным bare-metal
target `x86_64-unknown-none`. Cargo и `rust-lld` входят в toolchain.
Запускайте Cargo из `kernel`, чтобы он прочитал локальный конфиг и
нашёл `linker.ld`.

```powershell
Set-Location -LiteralPath 'D:\NULLXES\NULLXES AETHER-OS\kernel'
rustup toolchain install 1.91.0 --profile minimal --target x86_64-unknown-none
if ($LASTEXITCODE -ne 0) { throw 'Failed to install the kernel toolchain.' }

cargo +1.91.0 build --release --target x86_64-unknown-none --target-dir target
if ($LASTEXITCODE -ne 0) { throw 'Kernel build failed.' }

Get-Item -LiteralPath '.\target\x86_64-unknown-none\release\aether-kernel'
```

Ожидаемый результат — статический little-endian ELF64 `ET_EXEC` с
машиной `EM_X86_64` и точкой входа `aether_kernel_entry`. Файл без
расширения предназначен для ELF-загрузчика ÆTHER. UEFI Boot Manager
по-прежнему использует отдельный `BOOTX64.EFI`.

## Контракт входа

- Загрузчик выполняет `call` по System V AMD64. Перед вызовом `RSP`
  кратен 16, на входе `(RSP + 8) % 16 = 0`. Стек выделен и отображён
  загрузчиком в доступную для записи память. Ядро собрано без red zone.
- Один bootstrap CPU находится в 64-битном long mode, CPL 0, с `IF=0`
  и `DF=0`. Переходный код предоставляет GDT, IDT, TSS и отдельный
  IST для double fault. Аварийные обработчики выводят сообщение и
  останавливают CPU. Ядро этого этапа их не заменяет.
- Активные таблицы страниц отображают сегменты ядра, стек и BootInfo.
  В `RDI` передаётся виртуальный адрес читаемого, инициализированного
  блока BootInfo в начале отдельной страницы. Перед чтением проверяются
  ненулевой адрес, выравнивание и граница нижней канонической половины.
  Наличие отображения, доступность и неизменность памяти гарантирует
  построитель таблиц загрузчика.
- `AetherBootInfo` повторяет ABI v1, 104 байта с выравниванием 8.
  Проверяются magic `AETHERBI`, версия, точный размер и флаги.
  Бит 0 финальной карты обязателен, бит 3 предварительного снимка
  должен быть сброшен. GOP и framebuffer опциональны (биты 1 и 2).
- Поля карты и framebuffer содержат физические адреса. Ядро этого
  этапа их не разыменовывает и не предполагает тождественного отображения
  физической памяти. `CR0`, `CR2`, `CR3` и `CR4` только читаются.
  Ядро не возвращается в загрузчик.

## Загрузка ELF

Виртуальная база — `0x00200000`, выравнивание страниц — 4 KiB.
Код, константы и изменяемые данные размещаются в отдельных `PT_LOAD`
с правами R-X, R-- и RW-. Пустой сегмент может отсутствовать.
`.bss` находится в RW-сегменте и обнуляется при загрузке.

Загрузчик проверяет класс, порядок байтов, машину, тип `ET_EXEC` и
границы заголовков и сегментов с проверкой переполнений. Для каждого
`PT_LOAD` он выделяет физические страницы и отображает их по `p_vaddr`
с правами `p_flags`. Затем копирует `p_filesz` байт из `p_offset` и
обнуляет хвост `p_memsz - p_filesz`. Перед копированием проверяются
`p_filesz <= p_memsz`, согласованность `p_align` и попадание `e_entry`
в исполняемый сегмент. Физическое размещение может отличаться от
виртуальной базы при сохранении отображений по адресам линковки.

Контракт исключает `PT_INTERP`, `PT_DYNAMIC` и обработку релокаций
при загрузке. `ET_DYN` и перенос виртуальной базы не поддерживаются.
Символы и отладочные секции для запуска не нужны.


## STAGE 03.3 — Early Physical Memory Manager

The kernel initializes a conservative single-BSP frame allocator from the **final** UEFI memory map after the successful ExitBootServices handoff.

- Physical frames are 4096 bytes; only addresses below 4 GiB are managed.
- Only UEFI type 7 (ConventionalMemory) is allocatable.
- LoaderData (kernel, stack, BootInfo, page tables and final map), ACPI, runtime, MMIO, reserved and unknown memory are never reclaimed.
- Page zero and the active framebuffer are excluded.
- The frame allocator uses static bitmaps in kernel BSS, without a heap.
- allocate_frame returns a physical address, NOT a dereferenceable pointer; a future VMM must map it first.
- free_frame rejects unowned addresses and double frees.
- RESERVED counts unavailable frame slots in the 4 GiB aperture, including memory holes; it does not equal the number of UEFI reserved descriptors.
- BootServicesData is conservatively excluded until a documented ownership protocol is available.
- No SMP, interrupt-safe allocation, virtual memory management or high memory (>4 GiB) support yet.
- The current 104-byte AetherBootInfo ABI v1 is unchanged.

### Manual PowerShell 5.1 build

Stop QEMU before copying a new kernel ELF onto the virtual EFI disk.

~~~powershell
Set-Location -LiteralPath 'D:\NULLXES\NULLXES AETHER-OS\kernel'
cargo +1.91.0 build --release --target x86_64-unknown-none
if ($LASTEXITCODE -ne 0) { throw 'Kernel build failed' }

$src = '.\target\x86_64-unknown-none\release\aether-kernel'
$dest = 'D:\NULLXES\NULLXES AETHER-OS\bootloader\target\esp\EFI\NULLXES\AETHER\KERNEL.ELF'
Copy-Item -LiteralPath $src -Destination $dest -Force
if ((Get-FileHash $src).Hash -ne (Get-FileHash $dest).Hash) {
    throw 'Kernel EFI copy mismatch'
}
~~~

Then run the existing STAGE 03.2 QEMU/OVMF command with debugcon port 0xE9, press Enter on KAIRA, and inspect the log.

Expected markers on success:

~~~text
AETHER KERNEL ONLINE
AETHER PMM INIT START
AETHER MEMORY MAP VALID
AETHER PROTECTED RANGES READY
AETHER PMM ONLINE
AETHER PHYSICAL FRAMES FREE: ...
AETHER PHYSICAL FRAMES RESERVED: ...
AETHER PHYSICAL FRAMES MANAGED: ...
~~~

On failure, the kernel emits AETHER PMM INIT FAILED followed by a reason and halts. No build or runtime verification was performed by the assistant.

## STAGE 03.4 / 03.5 / 03.6 (combined bootstrap implementation)

- 03.4: kernel-side four-level VMM reuses the 384-page loader paging arena, which is already identity-mapped; no paging frame reclamation. A supervisor-only RW/NX mapping API and TLB invalidation are provided. Only heap mappings may be unmapped.
- 03.5: 256 physical 4 KiB frames from PMM are mapped at virtual address 0x40000000. A 1 MiB bump GlobalAlloc provides allocation but does **not** reclaim memory on dealloc. No concurrent CPUs or interrupts.
- 03.6: a kernel-owned IDT is installed, with fatal exception stubs and separate double-fault IST2. Maskable interrupts remain **disabled**. No PIC/APIC, IRQ acknowledgement, timer or resumable exception handling is claimed.
- The boot protocol ABI v1 and bootloader sources are unchanged.
- This is an early bootstrap implementation, **not** a complete production VMM, general-purpose heap or IRQ subsystem.
- Manual verification is required; no assistant-side compilation or execution was performed.

Expected additional debugcon lines after PMM ONLINE:
AETHER VMM ONLINE
AETHER KERNEL HEAP ONLINE
AETHER EXCEPTION IDT ONLINE

Run the existing manual Rust 1.91 kernel build, stage KERNEL.ELF onto the ESP and launch QEMU/OVMF as described above.


## STAGE 03.7: runtime validation

After the IDT is installed, the kernel performs a bounded bootstrap diagnostic:
- PMM: allocate, alignment, free, double-free and invalid-address rejection.
- VMM: reject duplicate heap mapping, unmap/remap the final unused heap page,
  reject double unmap, and perform a volatile read/write check.
- Heap: allocate a 128-byte 64-byte-aligned block through GlobalAlloc and
  verify its contents. The bump allocation is intentionally not reclaimed.
- The exception IDT is already installed but exceptions are **not intentionally
  triggered**: this stage does not prove exception-handler correctness.
- No IRQ enabling, timer, scheduling, new boot protocol, or bootloader changes.

Expected debugcon output:
AETHER RUNTIME VALIDATION START
AETHER PMM ALLOC/FREE PASS
AETHER VMM MAP/UNMAP PASS
AETHER HEAP ALLOC/READBACK PASS
AETHER RUNTIME VALIDATION PASS

This code has not been compiled or executed by the assistant; build and boot
manually as before.


## STAGE 03.8: legacy PIC/PIT bootstrap timer

After runtime validation, the kernel remaps both 8259 PICs (IRQ0 at IDT
vector 0x20), masks all IRQs except IRQ0, programs PIT channel 0 to
approximately 100 Hz, enables IF, and idles with HLT. IRQ0 saves/restores
all GPRs, invokes the Rust tick counter, acknowledges the master PIC, and
returns using IRETQ. Debugcon reports the first and 100th tick.

Expected additional debugcon lines:
AETHER PIC REMAPPED
AETHER PIT 100HZ ARMED
AETHER IRQ0 FIRST TICK
AETHER PIT 100 TICKS PASS

Only tested by the user's subsequent local build/QEMU run. This does not
implement APIC, SMP, scheduler, user processes, or device drivers.


## STAGE 03.9: cooperative task dispatcher

Two nonblocking BSP kernel callbacks (heartbeat, housekeeping) run after
each newly observed PIT tick. The dispatcher coalesces missed ticks, performs
no heap allocations, and never runs inside the IRQ0 handler. This is a
cooperative **task dispatcher**, not stackful context switching, user-space
processes, preemptive scheduling, or SMP.

Expected additional markers:
AETHER COOPERATIVE SCHEDULER ONLINE
AETHER TASK HEARTBEAT FIRST RUN
AETHER TASK HOUSEKEEPING FIRST RUN
AETHER TASK HEARTBEAT 100 RUNS PASS
AETHER TASK HOUSEKEEPING 100 RUNS PASS

Build and QEMU runtime verification must be performed locally.

## STAGE 04.0: stackful cooperative kernel threads

Eight reusable static 32 KiB stack slots, round-robin dispatcher, explicit yield and exit, SysV nonvolatile integer register and RSP switching. All switches occur with IF clear; thread bodies run with IRQ0 enabled. Stack canaries and saved RSP bounds are checked. Two threads validate stack addresses, stack locals, six nonvolatile registers and IF restoration over 100 yields each; exit and slot reuse are checked. No SIMD/FPU context, guard pages, preemption, SMP, user address spaces or blocking primitives. The integer-only x86_64-unknown-none target is required. Local compilation and QEMU verification pending.

## STAGE 04.1: preemptive kernel scheduling

IRQ0 and internal DPL0 vector 0x30 share a 160-byte long-mode interrupt frame (15 GPRs, RIP, CS, RFLAGS, RSP, SS). The IRQ handler returns the selected task frame to assembly for IRETQ. Five PIT ticks per quantum (~50 ms), round robin, dedicated idle stack, reusable static slots, canaries and frame bounds. IF-masking serializes scheduler mutations on BSP; no SMP lock. Two tasks exchange progress through atomics and busy-wait in assembly without yield, checking live register sentinels and stack locals. Both must have been timer-preempted and exited before idle reports success. Software interrupt 0x30 is internal exit scheduling, not a user syscall. No SIMD/FPU, user mode, guard pages, blocking/wakeup or SMP. Local build and QEMU validation required.

Expected: AETHER PREEMPTIVE SCHEDULER ONLINE; AETHER QUANTUM 5 TICKS; AETHER IDLE TASK READY; AETHER CPU TASK 0 NO-YIELD PASS; AETHER CPU TASK 1 NO-YIELD PASS; AETHER PREEMPTIVE TASK EXIT PASS; AETHER PREEMPTIVE MULTITASKING PASS.

## STAGE 04.2: blocking kernel synchronization

Sleeping and blocked task states; wrap-safe tick deadlines; static-address wait queues scanned in round-robin order; atomic predicate-check/park with IF clear and software interrupt 0x30; wake-one; bounded semaphore and owner-checked blocking mutex with RAII guard. BSP heap mutation now masks interrupts. The existing no-yield test runs first, then reused slots test timer sleep, semaphore wake, mutex contention while its owner sleeps, protected value and semaphore overflow. No FIFO fairness guarantee, priority inheritance, timeout waits, cancellation, SMP or dynamic stack allocation. Local build and runtime verification pending.

## STAGE 04.3: Ring 3 bootstrap

Copies the loader GDT to kernel storage, appends DPL3 code/data descriptors, keeps the existing busy TSS and ISTs and installs a dedicated RSP0 stack. A dedicated user PML4 branch maps one RX code page, a guard gap, and one RW/NX stack page. Code is initialized RW/NX then sealed RX. A relocation-free payload enters CPL3 via IRETQ with IF=0, verifies a DPL3 INT 0x80 round trip, verifies supervisor-page read denial (#PF) and CLI denial (#GP), and returns to the original kernel stack. Expected faults are narrowly matched by vector, phase, RIP and error code; unexpected faults halt. This is a bounded bootstrap before PIT initialization, not a general syscall ABI, user scheduler, process isolation or fault recovery mechanism. User pages remain mapped; no reclamation. Existing kernel scheduler validation runs afterward. Local compile/QEMU pending.

## STAGE 04.4: ÆTHER INT 0x80 syscall ABI v1

After the existing Ring 3 gate and privilege checks, the same synchronous user context exercises a numbered syscall dispatcher. RAX number/result; RDI RSI RDX R10 R8 R9 arguments. Calls: 0 ABI version, 1 bounded debug write (max 256 bytes), 2 exit(u32), 3 user base, 4 copy ABI version to writable user memory. Errors: -ENOSYS, -EFAULT, -EINVAL. Copyin/copyout check overflow, range, every page, effective U/S and RW flags; code pages cannot be written. No blocking, general process lifecycle, user scheduling, SMAP support or separate CR3 yet. Local compilation and QEMU pending.

## STAGE 04.5: private process address spaces

Each AddressSpace owns four arena pages (PML4, PDPT, PD, PT) and up to 512 PMM leaf frames in the dedicated 2 MiB user window. Kernel PML4 entries are copied with supervisor-only access; lower kernel tables are shared. Kernel root never maps user pages. Private mappings are zeroed under temporary CR3, code staged RW/NX then sealed RX. CR3 reload flushes non-global translations (loader disables PGE/PCID); active-root destruction is rejected. Two synchronous Ring 3 contexts run the existing syscall payload at identical VAs with different physical stack values, then their owned leaves and arena tables are reclaimed and accounting checked. PMM accesses now mask IRQs. No scheduler-driven user contexts, dynamic kernel mapping propagation, SMP shootdown, PCID, general ELF loader, or arbitrary user regions yet. Kernel root mappings must remain stable while spaces exist. Local build/QEMU pending.

## STAGE 04.6 / 04.7 / 05.0: scheduled ELF processes and device framework

Runtime IDT replaces bootstrap traps after 04.5 validation. PCB tracks PID, CR3, supervisor stack (64 KiB per task), exit code and fault vector; task switches update TSS RSP0 and reload CR3. Scheduled syscall IDs 5 getpid, 6 ticks, 7 yield, 8 sleep(ticks) extend ABI v1. Supported user exception vectors terminate the affected process; kernel and catastrophic faults remain fatal. CR0.TS traps FPU/SIMD use pending extended-state support. Idle retains mapper and reaps inactive address spaces. ELF loader accepts static little-endian x86_64 ET_EXEC, page-aligned PT_LOAD, bounded program headers, RX/R/RW-NX, BSS zeroing, executable file-backed entry, four-page stack plus guard, allocation rollback. Embedded boot bundle provides two worker instances and a faulting application. Device registry binds PIT8254 and optional polled COM1 16550; PIC stubs, masks, EOI and spurious IRQ7/15 handling. No VFS, dynamic linker, TLS, PIE, arbitrary ELF alignment, FPU/SIMD context, general process creation API for users, APIC, PCI, DMA, SMP or driver unload. Local compile and boot pending.

Expected runtime markers: AETHER DEVICE DRIVER FRAMEWORK ONLINE; AETHER ELF64 APPLICATION LOADER ONLINE; AETHER USER PROCESS SCHEDULER ONLINE; AETHER USER EXCEPTION ISOLATED PASS; two AETHER USER ELF WORKER EXIT PASS; AETHER ELF BSS AND PRIVATE DATA PASS; AETHER USER PREEMPTION SYSCALL SLEEP PASS; AETHER USER PROCESS REAP PASS; AETHER USER PROCESS SCHEDULING PASS.

## STAGE 05.1 / 05.2 / 05.3: VFS, IPC, PCI and AHCI storage

BSP-only VFS: four fixed mounts (/, /bin, /tmp, /ipc), 16 inodes, eight descriptors per task, immutable ROM images, RAMFS files up to 4096 bytes, create/truncate/open/read/write/close, independent descriptor offsets and automatic close on process exit. Flat file names within each mount, no directories beyond mount roots, no unlink, permissions, persistent filesystem or disk filesystem driver. Boot ELF images are registered as ROM inodes and loaded by path through the existing ELF64 parser; no external VFS exec syscall yet.

IPC: per-PID mailbox (four messages, 128 bytes each, sender PID), one named pipe /ipc/stream (512-byte ring), blocking send/recv/read/write, wake on data/space/close, EOF and broken pipe errors, descriptor/mailbox cleanup on exit. Syscalls preserve arguments and retry their two-byte INT 0x80 instruction after wake, checking the instruction and user mappings before any copy. BSP/IF=0 prevents lost wake between checking and parking. No queue permissions, named mailbox lifecycle, timeout/cancellation, anonymous pipe creation or deadlock detection. The boot workers use inherited pipe FD 0, exchange a message, write/read RAMFS and close descriptors before continuing the previous preemption workload.

Scheduled user ABI additions (negative errno on failure):
- 9 OPEN(path_ptr, path_len, flags): low 2 bits access 0 read / 1 write / 2 read-write, bit 2 create (RAMFS only), bit 3 truncate.
- 10 READ(fd, dst, len), 11 WRITE(fd, src, len), 12 CLOSE(fd): max 256 bytes per read/write.
- 13 SEND(pid, src, len): 1..128 bytes; blocks if mailbox full except self-send.
- 14 RECV(dst, capacity, optional_sender_pid_ptr): capacity 1..128 bytes, blocks if empty, returns message length, optional 8-byte sender PID; undersized buffer leaves message queued.

PCI configuration mechanism #1 scans 256 buses, 32 devices, multifunction headers; logs vendor/device/class and assigned I/O / 32-bit / 64-bit memory BARs without destructive sizing. AHCI driver binds class 01:06:01, enables PCI memory/bus master, maps BAR5 uncached before user roots are cloned, requests BIOS ownership if supported, selects an active SATA ATA port, stops firmware engine, installs a reserved aligned DMA32 page (command list, received FIS, command table, one-sector buffer). Polls bounded ATA IDENTIFY and READ DMA EXT with capacity checks and no write commands. Kernel block API reads one 512-byte logical sector. Timeout/error disables further commands; DMA storage is never freed. No AHCI write, hotplug, NCQ, multiport, IOMMU, PCI resource allocation, PCI BAR size probing, partition/filesystem mounting, APIC/MSI or SMP. The driver is optional at boot, and a missing disk or failed read does not constitute a storage PASS.

New runtime markers:
AETHER VFS RAMFS MOUNTS ONLINE
AETHER IPC MAILBOX PIPE ONLINE
AETHER PCI ENUMERATION PASS
AETHER AHCI ATA IDENTIFY PASS
AETHER AHCI BLOCK READ PASS
AETHER ELF VFS EXEC PASS
AETHER VFS RAMFS FILE IO PASS
AETHER IPC MESSAGE BLOCK WAKE PASS
AETHER IPC PIPE TRANSFER EOF PASS
AETHER IPC PIPE BLOCK WAKE PASS (only if pipe blocked during the boot exchange)
AETHER PROCESS FD IPC CLEANUP PASS

Prior scheduler/ELF/driver markers must still pass. Local compilation and QEMU pending.

## STAGE 06.0 / 06.1 / 06.2a-d: display, input, graphics/network drivers, security and compositor

Graphics reuses the loader's supervisor-only UC GOP mapping, validates geometry and RGB/BGR format, uses a bounded software backbuffer up to 2560x1440, clipping, bitmap text and dirty-region scanout. No bootloader changes. Kernel-owned compositor provides two overlapping windows, focus/z-order, pointer dragging and Tab focus switching. No application-owned surfaces or GPU command execution yet.

PS/2 i8042 bounded initialization, IRQ1 keyboard translated set-1 make codes, IRQ12 three-byte mouse, bounded event queue, cursor clamping and input dispatch to the idle compositor. Mouse optional; no USB HID, keyboard layout engine or extended-key support.

Intel 82574L (PCI 8086:10d3 / QEMU e1000e) driver maps BAR0 UC before persistent CR3 cloning, uses eight legacy RX/TX DMA descriptors per ring and permanently reserved DMA32 buffers. Polled RX/TX, bounded reset/completion, MAC validation and one fixed local ARP request (10.0.2.15 -> 10.0.2.2). Only a matching ARP reply is accepted; other inbound frames dropped. No IP, TCP, UDP, DHCP, DNS, sockets, VPN, authenticated ARP, Internet routing or user-controlled raw Ethernet. Run QEMU with explicit -nic user,model=e1000e,restrict=on for the isolated demo. NIC failure is nonfatal and does not count as TX/RX acceptance.

Security: existing Ring3/CR3, W^X/NX, CR0.WP, checked copyin/out, guard pages and fault isolation remain. Enable SMEP when CPUID supports it; no SMAP because the existing copyin/out ABI requires adaptation. Per-slot default-deny capability masks granted by trusted process manager (boot workers get scoped filesystem/IPC/log rights, fault image no such capabilities), explicit path policy, IPC peer policy, revoke on exit/fault, bounded in-memory audit ring. Unknown or prohibited calls return -EACCES in scheduled contexts. Audit output is rate bounded; compact PID/operation digits are modulo 10, full numeric fields retained in memory. Network IP/raw access denied by design. The fault image exercises capability denial before its existing isolated exception. No claim of complete security: no secure boot/signing, user authentication, ASLR, stack guard pages for kernel task stacks, IOMMU, cryptography, persistent audit, firewall for a future IP stack or independent security review. No privileged exception for security researchers.

GPU compute/accelerated 3D remain separate work: GPU memory/command submission, DMA isolation, interrupt/fence handling, shader/compute runtimes, graphics/compute APIs, SIMD context support, and larger address spaces. GOP scanout is not a native NVIDIA/AMD GPU driver and does not run CUDA, games or neural models.

Expected boot markers: AETHER GOP SCANOUT DRIVER ONLINE; AETHER FRAMEBUFFER GRAPHICS ENGINE ONLINE; AETHER SECURITY DEFAULT DENY ONLINE; AETHER NETWORK POLICY DENY IP RAW USER ACCESS; AETHER E1000E DRIVER ONLINE; AETHER WINDOW COMPOSITOR ONLINE; AETHER COMPOSITOR FIRST FRAME PRESENTED; AETHER PS2 KEYBOARD ONLINE; AETHER PS2 MOUSE ONLINE. Hardware-dependent: AETHER E1000E TX DMA PASS; AETHER E1000E RX DMA ARP PASS. After keyboard/mouse interaction: AETHER COMPOSITOR INPUT EVENT PASS. Existing VFS/IPC/ELF/AHCI/scheduler markers must still pass. Local compile/QEMU pending.

## STAGE 06.3 / 06.4 / 06.5: bounded IPv4, stateful network policy and CPU extended context

The Intel 82574L driver retains its existing DMA rings and ARP startup, and forwards bounded Ethernet frames to a kernel-owned IPv4 stack. Network stack implements IP header/length/checksum validation, UDP with pseudo-header checksum, DHCP DISCOVER/OFFER/REQUEST/ACK and lease expiration, ICMP echo request/reply to the local gateway, ARP resolution for the local DNS endpoint and a DNS query/response parser for reserved aether.invalid. It does not perform arbitrary name resolution or routing. DHCP accepts only the expected QEMU 10.0.2.15 address and 10.0.2.2 server. DHCP has bounded startup retries and fails closed on lease expiration; renewal/rebinding are not implemented.

A single bounded TCP responder on guest port 8080 accepts only traffic from the learned QEMU gateway address/MAC. SYN/SYN-ACK/ACK, sequence and acknowledgement validation, bounded 512-byte HTTP request accumulation, a fixed response to GET /, FIN/ACK, retransmission and timeout cleanup. This is deliberately not a general TCP implementation: no user sockets, outgoing TCP connections, congestion control, out-of-order buffering, arbitrary HTTP, TLS, or Internet access. QEMU can expose the local service explicitly with -nic user,model=e1000e,restrict=on,hostfwd=tcp:127.0.0.1:18080-:8080. A host request to http://127.0.0.1:18080/ is optional manual acceptance; without host forwarding TCP is not exposed on a host port.

Stateful network policy is default-deny: drop malformed frames, unsupported IP options/fragmentation, unsolicited traffic, unexpected endpoints and transport checksums, mismatched DHCP transaction IDs, ICMP payload/ID and DNS transaction/question; cap ingress processing at 64 frames per 100 PIT ticks; one TCP flow and bounded retransmissions. No raw user access. ARP, DHCP, DNS and TCP are not cryptographically authenticated. Transaction IDs/ISN use TSC-derived values suitable only for the isolated lab; not cryptographic randomness. No Internet-grade firewall, authentication, IDS, IOMMU, VPN, persistent logging or production security claims. DNS/ICMP may be unavailable under restricted QEMU networking.

CPU extended state: initialize x87/FXSR/SSE2, set CR0.MP/NE, clear EM/TS, enable CR4.OSFXSR/OSXMMEXCPT, enable OSXSAVE and XCR0 bits 0/1 plus 2 when AVX and XSAVE are supported. Per-task 64-byte-aligned 4096-byte supervisor area; eager FXSAVE64/FXRSTOR64 fallback or XSAVE64/XRSTOR64 with explicit mask. All slots reset on creation/reap, no state inherited. Compiler remains integer-only soft-float, so IRQ and syscall handlers do not use SIMD outside explicit save/restore. Syscall 15 reports feature mask (1=x87, 2=SSE2, 4=AVX). Existing ELF workers keep different PID values in XMM7, x87 and optional upper YMM6 across their existing IPC block, timer preemption and sleep. Successful worker exits plus previous resource cleanup produce context PASS logs. No AVX512, AMX, arbitrary XSAVE component support, SMP or accelerated GPU compute.

Expected boot markers:
AETHER NETWORK FIREWALL DEFAULT DENY ONLINE
AETHER E1000E TX DMA PASS
AETHER E1000E RX DMA ARP PASS
AETHER DHCP OFFER ACCEPTED
AETHER DHCP LEASE PASS 10.0.2.15
AETHER IPV4 ICMP ECHO PASS (network-dependent)
AETHER DNS RESPONSE PASS (network-dependent)
AETHER TCP HANDSHAKE PASS (manual local HTTP request)
AETHER TCP RESPONSE ACK PASS (manual local HTTP request)
AETHER FXSAVE CONTEXT ENGINE ONLINE or AETHER XSAVE CONTEXT ENGINE ONLINE
AETHER X87 SSE2 ENABLED
AETHER X87 SSE PROCESS CONTEXT PASS
AETHER AVX ENABLED / AETHER AVX PROCESS CONTEXT PASS (only on an AVX-capable CPU model)
AETHER USER PROCESS SCHEDULING PASS
Local compile and QEMU acceptance pending.

## STAGE 06.6 / 06.7 / 06.8a: VirtIO GPU 2D backend

Optional secondary VirtIO-GPU PCI device (1af4:1050), modern common and notify configuration capabilities, UC MMIO, VERSION_1 negotiation, eight-descriptor split control queue with one command in flight and polled fenced completions. Permanently reserved contiguous DMA32 command and pixel backing areas, physical translation verified page by page. One kernel-owned resource up to 800x600, B8G8R8X8 format, display-info query, resource creation, attach backing, set scanout, transfer and flush. The existing GOP compositor remains active; dirty rectangles are scaled into the optional GPU resource. Timeouts quarantine the device and its reserved DMA areas. No user command submission or raw DMA access.

Manual QEMU configuration: retain the known working -vga std and add -device virtio-gpu-pci as a secondary display device. Expected GPU markers: AETHER VIRTIO GPU DISPLAY INFO PASS; AETHER GPU RESOURCE DMA BACKING PASS; AETHER GPU FENCED COMMAND QUEUE PASS; AETHER VIRTIO GPU 2D DRIVER ONLINE; AETHER GPU COMPOSITOR SCANOUT PASS. If absent or unavailable, GOP continues independently. Compilation and runtime validation pending.

This is a bounded 2D transport foundation, not a general-purpose GPU memory allocator, VRAM manager, IOMMU, native NVIDIA/AMD driver, accelerated 3D renderer or compute runtime. No VirGL/Venus, Vulkan, CUDA, shaders or GPU ML execution yet. Previous stage logs confirm XSAVE, AVX, SMEP, DHCP and ICMP; DNS timed out and TCP/HTTP was not exercised.

## STAGE 06.3 network repair / 07.0a Composer 2.0 shell preview

Previous QEMU boot at c599bde confirmed VirtIO GPU 2D, DMA backing, fenced control queue and compositor scanout, AVX and existing process scheduling. DNS timed out. QEMU user networking with restrict=on intentionally isolates external IP routing; for a controlled external DNS diagnostic use restrict=off, retain loopback-only host forwarding, and keep the kernel's fixed-protocol endpoint firewall. DNS now queries example.com, uses bounded retries with new transaction IDs, validates the response and requires a matching positive A record for the external DNS indicator. A positive DNS answer is not proof of general HTTP/TLS connectivity. No arbitrary outgoing sockets or Internet client yet. DHCP expiry resets state and restarts acquisition. Link transitions reset stale stack state and trigger ARP discovery with bounded periodic retries. Physical host Wi-Fi is not exposed by a virtual Ethernet adapter.

Composer 2.0 first shell preview: gold/dark theme, beveled dock icons, existing movable windows and keyboard focus, live network status (OFFLINE/LINK/ARP/DHCP/LAN/DNS OK), and a diagnostic popup via network icon or N. State changes repaint without input. The popup shows guest IPv4, gateway probe, DNS result and optional host Wi-Fi label captured at launch, not RSSI or real-time radio state. Host label is read from optional QEMU fw_cfg file opt/nullxes/host-wifi (maximum 32 ASCII bytes, sanitized); no credentials, no host radio commands in guest. Label is a boot snapshot. No wallpaper, final 3D icon assets, terminal, file explorer, physical Wi-Fi driver, accelerated 3D or compute backend in this change. Existing GPU/GOP rendering remains.

Expected new markers: AETHER NETWORK LINK UP; AETHER DNS QUERY EXAMPLE.COM; AETHER DNS RESPONSE PASS; AETHER EXTERNAL DNS A ANSWER PASS (requires host DNS access); AETHER HOST WIFI BOOT LABEL READY (only if provided); AETHER NETWORK STATUS UI UPDATED; AETHER NETWORK DEBUG PANEL OPEN (click); AETHER COMPOSER 2 SHELL PREVIEW ONLINE. Manual build and QEMU validation pending.

## STAGE 07.0b / 07.1a / 07.2a — Composer 2.5 native desktop

Previous boot at 8f8cffb confirmed DHCP, gateway ICMP, host Wi-Fi boot metadata, live network UI, GPU scanout and scheduler. DNS still timed out; no Internet access claim. The guest uses virtual Ethernet (NAT), not the host Wi-Fi radio. This change retains that network backend and policy.

Composer 2.5 uses an allocation-free native Rust integer rasterizer, rounded gradient panels, shadows, shaded pseudo-3D icons, left launcher, centered dock, larger diagnostics and three movable, focusable kernel-owned windows. Close/minimize hide a widget; launcher reopens it. Maximize/restore preserves its geometry. Tab cycles visible windows, F1/F2/F3/F4 open System/Files/Terminal/Network, Escape dismisses the network panel. Mouse events are coalesced into a single dirty-region repaint per idle poll. Actual PMM free memory and PIT-derived uptime refresh once per second. No fabricated CPU/GPU load, temperature or VPN state.

Explorer reads real bounded VFS snapshots of /bin, /tmp and /ipc; folder buttons select mounts, ROM images are labeled executable/read-only, RAMFS previews read up to 96 bytes, pipes are never consumed. The trusted shell provides help, version, uptime, mem, net, ls [mount], cat [RAMFS path], clear; 64-byte command input, 12 history lines, Enter/Backspace and basic US set-1 keyboard mapping. Commands run in the trusted kernel UI, not separate user-space processes. No shell execution, writes, disk filesystem browsing, scrolling for arbitrary directory sizes, full keyboard layout, clipboard or user-owned surfaces yet. The network panel preserves the ASCII host SSID case and underscore.

No external frontend crates: the existing no_std runtime and both GOP/VirtIO scanouts are retained. The wallpaper is intentionally not bundled; final icon assets, true transparency, accelerated 3D, GPU compute, full desktop app isolation, DNS/Internet repair and persistent filesystem are still open. Manual acceptance: boot to AETHER COMPOSER 2.5 ONLINE; open Files via F2, select /tmp/shared after workers complete and see AETHER05; open Terminal via F3, run help, ls /tmp, cat /tmp/shared, mem and net; open network via F4; drag, maximize, restore and hide/reopen windows. Expected action markers AETHER DESKTOP RAMFS PREVIEW READ and AETHER TERMINAL COMMAND EXECUTED. Compilation/QEMU pending.


## STAGE 07.6 / 07.7 / 07.8 / 07.9 — disk filesystem, VFS hierarchy, external applications and GUI IPC

07.6: read-only block filesystem, first valid primary MBR FAT partition or primary GPT ESP/basic-data FAT partition (CRC32 header and partition array, max 128 entries of 128 bytes), or superfloppy. FAT16/FAT32 512-byte sectors, short 8.3 names, case-insensitive path lookup, directory traversal, FAT chain bounds/cycle checks and file offsets. No FAT12, LFN, extended MBR partitions, GPT backup recovery or disk writes. The volume is mounted at /disk. A missing/invalid volume is nonfatal. Disk directory walks are bounded to 1024 sectors and 1024 clusters; the directory snapshot is limited to the first 16 entries; path depth is eight components. QEMU vvfat may expose FAT16 rather than FAT32.

07.7: original RAMFS now supports nested directories and path validation, file create/write, directory creation, empty-directory removal, file removal (reject open files), subtree rename without overwrite, owner PID and owner/other permission bits; permission checks on directory traversal and open. /tmp/shared remains protected from mutation by external apps. Root/trusted shell bypasses permissions; no accounts/groups, persistent ACLs, stable user identity or symlinks. 16 inodes, 4096 bytes per RAM file, eight FDs per process, 48-byte RAM relative paths. Existing /bin and /ipc continue to work. Disk-backed file descriptors are read-only. RAMFS changes disappear on reboot.

07.8: trusted idle shell exec /disk/... reads a static x86_64 ELF64 ET_EXEC file (maximum 128 KiB) into supervisor staging memory, validates existing ELF rules, creates private CR3 and publishes monotonically allocated PID. Reap continues after boot workers finish. ps lists state/ticks; kill PID terminates managed disk applications (not boot workers or kernel tasks) and releases FDs, mailboxes, GUI surfaces, frames, page tables and xstate. App capabilities restrict file access to /disk/apps read-only and /tmp with inode permissions. No user-level exec/kill syscall, dynamic linking, process arguments or signing yet. BSP only; seven non-idle slots and 2 MiB address space.

07.9: one kernel-owned staging and committed RGBX pixel surface per process, maximum 160x96, upload up to 1024 pixels per call, present no faster than once per five PIT ticks. No user pointers retained, no user mapping of framebuffer or GPU DMA. Compositor draws clipped committed pixels in fixed tiles, routes only focused keyboard make codes and local left-click events, blocks WAIT_EVENT through the existing scheduler, bounded 16-event queue drops oldest on overflow. On exit/fault/kill surfaces and input state are cleared. No arbitrary app-window placement, resize, shared-memory compositor protocol, GPU acceleration or full user-space compositor process. Existing desktop remains a trusted kernel UI.

Scheduled syscall additions:
- 16 MKDIR(path_ptr,path_len), 17 UNLINK(path_ptr,path_len), 18 RENAME(old_ptr,old_len,new_ptr,new_len), 19 CHMOD(path_ptr,path_len,octal_mode).
- 20 GUI_CREATE(width,height), 21 GUI_UPLOAD(pixel_offset,src_ptr,pixel_count), 22 GUI_PRESENT(), 23 GUI_WAIT_EVENT(dst_ptr), 24 GUI_CLOSE().
- GUI event wire layout four little-endian u32: kind (1 key / 2 click), code (set-1 make code / 1 left button), local x, local y. GUI_WAIT_EVENT returns 1 on delivery.
- 25 READDIR(path_ptr,path_len,index,dst_ptr): returns 1 entry, 0 end, negative errno. 64-byte wire entry: kind u32, name length u32, size u64, ASCII name[48]. Kind 2 RAM file, 4 directory, 5 disk file. Permission-checked /tmp and /disk/apps only.
- 9 OPEN and 10 READ also accept scoped disk paths, with flags=0. Other ABI entries unchanged.

Trusted desktop shell: ls PATH, cat PATH (first 96 bytes), mkdir PATH, touch PATH (create new), write PATH TEXT (replace RAM file), rm PATH, mv OLD NEW, chmod MODE PATH, exec /disk/apps/panel.elf, ps, kill PID. Files window adds /disk, nested navigation and Up. No visual redesign. Native app source apps/panel.rs (assembly payload in no_std Rust) and linker script apps/panel.ld are external to kernel, manually compiled to the ESP APPS/PANEL.ELF. PANEL changes its colors on focused click/key, Escape exits. PANEL.TXT is its user help file.

Expected startup markers: AETHER MBR PARTITION ONLINE or AETHER GPT PARTITION ONLINE (superfloppy neither); AETHER FAT16 READONLY MOUNT ONLINE or AETHER FAT32 READONLY MOUNT ONLINE; AETHER PERSISTENT STORAGE READ ONLINE; AETHER USER GUI IPC ONLINE. Actual operation markers: AETHER TERMINAL DISK FILE READ, AETHER VFS MUTATION COMPLETED, AETHER DISK ELF PROCESS LAUNCHED, AETHER USER GUI SURFACE CREATED, AETHER USER GUI PRESENT ACCEPTED, AETHER USER GUI EVENT DELIVERED, AETHER APPLICATION TERMINATED BY PID (kill only), AETHER USER GUI SURFACE RECLAIMED, AETHER DISK APP REAP PASS. Previous boot validation remains required. No builds or QEMU runs performed by the authoring agent. DNS remains an open issue from the prior stage.


## STAGE 08.0a / 08.1a / 08.2a / 08.3a — bounded network IPC, SMAP, CPU topology and memory ownership

This is a foundation increment, not completion of general TCP/IP, SMP, ASLR or large-address-space support. Composer 2.5 visuals unchanged. The earlier 07.6–07.9 boot confirmed MBR/FAT16, disk file read and terminal command execution; external ELF/GUI input and FAT32/GPT remain unverified.

Network: DNS adds bounded rejection diagnostics, accepts case-insensitive question names, handles ARP from the previously learned DNS endpoint and permits the learned gateway MAC as an alternative link-layer source for the exact DNS endpoint/transaction. DNS success remains dependent on the host resolver and runtime validation. One nonblocking UDP socket per external application, a fixed allowed peer 10.0.2.2:18081, unique ephemeral port among live sockets, one outstanding datagram, 256-byte payload and five-second reply deadline. No arbitrary remote destinations, general socket API, outgoing TCP client, VPN or TLS. Socket state and unsent owned datagrams are discarded on close, exit/fault/kill, link reset or lease expiry. Existing default-deny network policy remains.

Security: optional SMAP enabled after the early Ring3 bootstrap, with checked page permissions and tightly scoped STAC/CLAC around user copies, including ELF population, VFS, IPC, GUI and syscall restart. Runtime interrupt entry clears inherited AC before entering Rust. The BSP keeps IF=0 during copies. Eight scheduler task stacks each have one unmapped low guard page, leaving 60 KiB usable; loader-owned guard frames are reserved, not returned to PMM. This does not cover all firmware/bootstrap/IST stacks. External static ELF stack top may shift by 0–15 pages using RDRAND if available; fixed fallback if unavailable. ELF code addresses remain fixed, so this is not full ASLR. Existing W^X, SMEP, CR3 and capability checks retained. No signing, secure boot or cryptographic code provenance yet.

SMP foundation: CPUID topology leaves 0x1f/0xb or leaf 1 fallback, BSP APIC ID and APIC base-MSR status, IRQ-safe atomic spinlock applied to PMM allocation/free/snapshot. No ACPI/MADT handoff, AP startup, per-CPU TSS, IOAPIC routing, IPI, cross-core TLB shootdown or parallel scheduler. APs are intentionally not started while other globals are BSP-only. Reported logical count is per package, not an enumerated list of running CPUs.

Memory: existing 2 MiB process region retained. Anonymous mapping allocates contiguous virtual pages backed by individually owned physical frames, RW/NX only, in page indices 256..479; cap 128 pages (512 KiB) per external application. Zero on allocation, rollback if allocation fails, ownership-checked partial unmap, wipe and local INVLPG before reclaim; normal process reaping also releases remaining mappings. Cannot unmap ELF or stack. Kernel heap now reuses aligned 16-byte units in the existing fixed 1 MiB arena; deallocation clears contents and bitmap. It is not a dynamically expanding heap. No shared-memory objects, large pages, demand paging or >4 GiB PMM yet.

New scheduled syscalls (external-app capability only):
26 MMAP(length_bytes) -> user VA or negative errno.
27 MUNMAP(page_aligned_va,length_bytes) -> 0 or negative errno; all covered pages must be anonymous owned pages.
28 SOCKET_OPEN(protocol=17,peer_port=18081) -> 1 (single owned handle).
29 SOCKET_SEND(handle,src_ptr,len) -> queued byte count, negative errno.
30 SOCKET_RECV(handle,dst_ptr,capacity) -> datagram length; -11 pending, -110 timeout, -90 insufficient buffer.
31 SOCKET_CLOSE(handle) -> 0.
No user pointer retained by socket service. Payload delivery is not authenticated. A local host UDP echo application at port 18081 is required for replies; no echo infrastructure is bundled.

PANEL.ELF now allocates its actual 160x96 RGBX rendering buffer with MMAP and frees it on focused Escape before exit. Rebuild the external app and kernel manually. No author-side build, tests or QEMU run.

Expected boot markers: AETHER SMAP ENABLED (or NOT SUPPORTED); AETHER CPU LOGICAL PER PACKAGE; AETHER SMP FOUNDATION ONLINE BSP ONLY; AETHER KERNEL STACK GUARDS ONLINE. On external PANEL execution: AETHER USER MMAP ONLINE, AETHER DISK ELF PROCESS LAUNCHED, AETHER USER GUI SURFACE CREATED, AETHER USER GUI PRESENT ACCEPTED, AETHER USER MUNMAP ONLINE (normal Escape), AETHER USER GUI SURFACE RECLAIMED, AETHER DISK APP REAP PASS. UDP markers only on app socket calls: AETHER UDP SOCKET OPEN PASS, AETHER UDP SOCKET TX QUEUED, AETHER UDP SOCKET RX PASS. DNS may still time out; inspect AETHER DNS DROP reasons.


## STAGE 08.2b — ACPI/MADT and AP bootstrap reservation

BootInfo ABI v2 (1208 bytes, still in one loader-owned page): previous fields retain their offsets; append a bounded numeric ACPI topology snapshot and optional low physical AP bootstrap base. Both BOOTX64.EFI and KERNEL.ELF must be rebuilt and deployed together; ABI v1 is rejected by the new kernel. The loader's ACPI parser selects the UEFI ACPI 2 RSDP or ACPI 1 fallback, checks the RSDP and root SDT checksums, locates a unique MADT, checks its checksum and bounded record lengths, and captures enabled/online-capable Local APIC and x2APIC processors (up to 64), I/O APIC descriptions (up to eight), ISA interrupt source overrides (up to 16) and Local APIC address override. Reads are restricted to bounded ranges inside firmware ACPI or boot/runtime data descriptors; unsupported or invalid tables cause optional ACPI discovery failure, not a boot failure. Raw RSDP/MADT addresses are diagnostic only. The kernel consumes the copied numeric snapshot, not firmware pointers.

The BSP validates topology counts, duplicate identifiers and enabled BSP membership. It reads Local APIC ID/version using xAPIC UC MMIO at a dedicated supervisor virtual address or x2APIC MSRs if firmware already enabled that mode. It derives ISA IRQ-to-GSI mappings without programming interrupt controllers. When more than one enabled CPU is described, UEFI attempts to allocate two contiguous LOADER_DATA pages below 1 MiB for a future AP real-mode startup vector and parameter block. Both pages are identity-mapped RW/NX and retained across ExitBootServices; they are not yet populated with executable code. A failed low-memory allocation is optional. PIC/PIT, existing scheduler and Composer are unchanged. No I/O APIC redirection, INIT/SIPI delivery, AP execution, per-CPU GDT/TSS or multicore scheduling in this increment.

Expected markers: AETHER ACPI RSDP ROOT MADT VALIDATED; AETHER MADT ENABLED CPUS: 2 (QEMU -smp 2); AETHER MADT IOAPICS; AETHER BSP LAPIC READ PASS; AETHER AP BOOTSTRAP PAGES RESERVED NX (when available); AETHER IRQ ROUTING PIC PIT UNCHANGED; AETHER APIC TOPOLOGY FOUNDATION ONLINE; AETHER SMP FOUNDATION ONLINE BSP ONLY. Existing scheduler and DNS markers should remain. If discovery fails, inspect AETHER LOADER ACPI UNAVAILABLE or AETHER ACPI APIC UNAVAILABLE. Manual build and QEMU acceptance pending; external PANEL.ELF execution from the preceding stage is also not confirmed by the supplied log.


## STAGE 08.2c–08.2f — first AP long-mode runtime

Requires the already deployed BootInfo v2 loader from 08.2b; no bootloader changes in this increment. One enabled non-BSP xAPIC CPU (APIC ID <=255) is selected from MADT. The BSP verifies the reserved low identity mappings and a CR3 below 4 GiB, fills a single real-mode trampoline plus RW/NX parameter page, patches the two physical far-jump offsets and seals the trampoline supervisor read-only executable. It sends targeted INIT and one or two SIPIs through the previously mapped xAPIC ICR, with bounded delivery polls and PIT channel 2 delays (10 ms and 200 us). Channel 0/PIC/PIT scheduler setup is unchanged. x2APIC startup, multiple AP launches, and CR3 above 4 GiB are not supported in this increment.

The trampoline enters 32-bit protected mode with a temporary GDT, enables PAE, loads the BSP root, sets EFER.LME/NXE and CR0.PG/WP, enters 64-bit long mode, switches to the dedicated AP stack and invokes Rust with its expected APIC ID. The AP installs its own permanent GDT, TSS and 256-gate IDT and verifies GDTR/IDTR/TR/CS readback. Its 64 KiB stack and two 16 KiB IST allocations each lose one unmapped low 4 KiB guard page. It initializes its own FPU/SSE and optional XSAVE/AVX, SMEP/SMAP without touching global scheduler xstate slots. PAT must match the BSP; otherwise the AP stops before LAPIC access. The AP validates its own local APIC ID/base, masks unused LVT entries, enables its local APIC and arms a one-shot timer. Dedicated assembly interrupt handlers acknowledge a fixed BSP-to-AP IPI and the local timer, updating atomic counters and issuing LAPIC EOI. Spurious IRQ has a separate handler. Other AP exceptions park that AP with a fatal-state marker. No AP writes to serial/debugcon, VFS, allocator or BSP task state. BSP checks atomic ready/identity/interrupt counters with bounded waits.

Expected markers:
AETHER AP TRAMPOLINE RX READY
AETHER AP LONG MODE RUST ENTRY PASS
AETHER AP PRIVATE GDT TSS IDT STACKS PASS
AETHER BSP TO AP IPI PASS
AETHER AP LOCAL TIMER INTERRUPT PASS
AETHER SMP TWO CPU RUNTIME ONLINE
AETHER AP ISOLATED IDLE BSP SCHEDULER ONLY

The AP stays in an interrupt-enabled HLT loop after startup. User and kernel tasks still execute only on BSP; no task migration, general AP job queue, APIC timer calibration, periodic scheduling ticks, AP-to-BSP IPI, IOAPIC redirection, cross-core TLB shootdown, or shared-address-space scheduling. The AP only uses its permanent kernel mappings, and never enters a process root. The sealed trampoline and AP stacks are permanently reserved, including after a timeout; no retry or hotplug. If an AP handshake fails while BSP remains operational, startup logs AETHER AP STARTUP INCOMPLETE with a reason and proceeds on BSP. Exceptions before the AP IDT is established are not recoverable by this mechanism and may cause a VM reset/shutdown. Only the user's manual compile and QEMU run can confirm actual startup. Composer 2.5 and user ABI unchanged.


## STAGE 08.2g-a / 08.2h-a — multicore compute dispatcher and job affinity

The verified 08.2c–08.2f AP runtime is extended with a real bounded compute service. Both CPUs may claim a queued built-in job. The BSP processes at most one job per idle service iteration; the AP receives a targeted IPI and drains eligible jobs with an interrupt-safe CLI/check/STI-HLT sequence. CPU worker index 0 is BSP, index 1 is the selected AP (not necessarily its physical APIC ID). Affinity 0 pins a job to BSP, 1 pins to AP, 2 permits either CPU; AUTO jobs fall back to BSP when no AP is available. The process scheduler and all user CR3s remain BSP-only. No task migration, arbitrary function-pointer submission, AP user-mode execution or SMP time slicing.

One job per scheduler slot (including one trusted shell slot), monotonically allocated handle, owner PID, bounded copied input and output buffers, shared queue protected by an IRQ-safe spinlock, round-robin selection and arithmetic outside the lock. Jobs use the following built-in kernels: operation 1 signed i16 dot product, vector length 1–256, concatenated vectors; operation 2 signed i16 row-major square matrix multiplication, dimension 1–16, concatenated matrices A then B. Both use exact signed i64 accumulation, no saturation, floating point or SIMD yet. Input size is 4*n bytes for dot product or 4*n*n bytes for matrix multiplication. Output is one little-endian i64 or n*n row-major little-endian i64 values. Maximum 1024 input bytes, 2048 output bytes. These are supervisor-owned exchange buffers, not user-mapped shared memory.

New scheduled syscalls for external application capability:
- 32 COMPUTE_SUBMIT(op,affinity,n,src_ptr,src_bytes) -> positive job handle, or negative errno.
- 33 COMPUTE_COLLECT(handle,dst_ptr,capacity_bytes) -> copied output byte count; -11 pending, -90 buffer too small, -14 bad pointer, -5 failed AP job (consumes failure).
- 34 COMPUTE_CANCEL(handle) -> 0; a running bounded arithmetic kernel may finish but its result is discarded, never published into a reused slot.
- 35 COMPUTE_STATUS(handle) -> 1 queued, 2 running, 3 done, 4 failed; -9 invalid/foreign handle.
- SUBMIT returns -16 if the slot already owns a job, -19 for explicit AP affinity without available AP, -22 invalid shape/affinity/size. Result copyout is BSP-only, validated with the SMAP-aware usercopy service. No user pointer or CR3 is retained by the AP. Process exit/fault/kill cancels ownership. If the AP reports fatal state outside the queue lock, BSP marks its unfinished pinned/running jobs failed; no general AP fault recovery or lock-owner-death recovery.

Trusted shell commands (Composer appearance unchanged):
cpu
dot ap 1 2 3 4
jobs
matmul bsp 2 1 2 3 4 5 6 7 8
jobs
jobcancel

The dot example computes [1,2] dot [3,4] = 11 on worker 1. The matrix example computes [[1,2],[3,4]] * [[5,6],[7,8]] = [[19,22],[43,50]] on worker 0. Shell accepts up to 32 i16 values and matrix dimension at most 4, also limited by the existing command buffer. The application ABI supports the larger bounds above. Each completed shell result is collected once by jobs; wait or issue jobs again if pending. No new test infrastructure or boot-time synthetic workload added.

Expected boot markers: AETHER SMP TWO CPU RUNTIME ONLINE; AETHER AP COMPUTE WORKER READY BSP PROCESS SCHEDULER ONLY; AETHER MULTICORE COMPUTE DISPATCH ONLINE; existing AETHER USER PROCESS SCHEDULING PASS. Actual completed jobs produce AETHER AP COMPUTE JOB COMPLETED and AETHER BSP COMPUTE JOB COMPLETED from BSP idle reporting; the shell shows the executing worker and arithmetic result. Counters aggregate successfully published jobs. No author-side compilation or execution. Shared user memory, cross-core TLB shootdown, expanded user VA, full multi-CPU task scheduling, and AI tensor acceleration remain open. No bootloader or external PANEL ABI changes.


## STAGE 08.3b-a / 08.3c-a — shared user pages, kernel TLB shootdown, terminal clipboard

Terminal: Ctrl+C copies the complete current command (or last output line when the input is empty) into a private guest clipboard. Ctrl+V appends one printable ASCII line without executing it. Both Ctrl keys are tracked by PS/2 make/break codes; shortcuts operate only while the trusted terminal is focused. Input capacity is 96 bytes, horizontally scrolled to keep the cursor visible; oversized appends are refused. No arbitrary mouse selection, Unicode, multi-line paste, SIGINT, or clipboard history. No visual theme changes.

Optional Windows clipboard bridge: add QEMU argument `-serial tcp:127.0.0.1:18482,server=on,wait=off` after the existing `-serial stdio` (COM1 debug remains unchanged). In a second Windows PowerShell console run the repository script `powershell.exe -NoProfile -STA -File .\tools\clipboard.ps1` from the repository root. Start the bridge only for a trusted local guest; the loopback transport has no authentication or encryption. It reads or replaces the host clipboard on explicit guest shortcut requests; no continuous clipboard polling or automatic execution. Guest uses a bounded polled COM2 ASCII/hex protocol, per-request IDs, a one-second guest-tick deadline, focus/input cancellation, and local clipboard fallback if no response. First line only; non-printable/non-ASCII characters are filtered, oversized host lines rejected. Disconnect the bridge by closing its console. The local clipboard also works without this bridge, with a possible fallback delay if COM2 exists. Expected runtime markers: AETHER TERMINAL COM2 CLIPBOARD PORT READY (optional), AETHER TERMINAL CLIPBOARD COPY, AETHER TERMINAL CLIPBOARD PASTE. Copy/paste markers prove guest actions, not independently that Windows clipboard data crossed the bridge.

Shared memory: eight global objects, exactly one physical 4 KiB page each, allocated on demand and zeroed before first exposure. Creator receives a mapped RW/NX page and a monotonically allocated handle. An owner may grant a live PID the ability to attach; both CR3s map the same physical page, possibly at different VAs. One mapping per object per process; up to eight shared pages in the existing free user-page region (indices 256..479). Private anonymous mappings and shared mappings have distinct ownership tracking; MUNMAP cannot release a shared object. Existing mappings remain valid after grant replacement/revocation or owner close/exit; no forced revocation. Closed objects cannot be newly attached, and the frame is released only after the last mapping is detached/reaped. The owner can detach without closing and reattach while open. Object handles are not transferable capabilities by themselves: attach also requires ownership or the explicit PID grant. Process exit removes its grants and closes its owned objects. No named objects, multi-page SHM, user synchronization primitives, AP execution of user CR3s, or POSIX compatibility.

External application syscalls:
- 36 SHM_CREATE(handle_out_ptr) -> mapped VA; writes u64 handle to checked writable user pointer.
- 37 SHM_GRANT(handle,peer_pid) -> 0; owner only, PID 0 revokes future peer attachment.
- 38 SHM_ATTACH(handle) -> mapped VA; owner or granted PID; fails on closed object or duplicate mapping.
- 39 SHM_DETACH(handle) -> 0; only an existing local mapping can be detached.
- 40 SHM_CLOSE(handle) -> 0; owner only, blocks future attach, deferred release.
Negative errno on failure. `shm` shell command reports active objects and mapping counts. The registry runs exclusively on the BSP with IF=0. User PTE edits invalidate the local TLB, and inactive roots have no AP translations. No dedicated shared-memory sample/test application is bundled; runtime cross-process attach/reclamation is not yet verified.

Kernel TLB shootdown: after successful AP startup and local timer/IPI handshake, BSP retires the low bootstrap code mapping from RX to read-only NX and locally invalidates that VA. A dedicated vector 0xf2 on AP reloads CR3 (PCID and global pages disabled there) and atomically acknowledges before BSP enables the compute worker. The reserved bootstrap pages remain owned and are never reused; a timeout reports AP startup incomplete, with no compute dispatch on that AP. This is a real two-core kernel mapping permission update, not a general shootdown implementation for arbitrary user address spaces or multiple APs.

Expected new boot markers:
AETHER CROSS CORE KERNEL TLB SHOOTDOWN PASS
AETHER AP TRAMPOLINE RETIRED RO NX
AETHER SHARED MEMORY REGISTRY ONLINE
AETHER AP COMPUTE WORKER READY BSP PROCESS SCHEDULER ONLY

Manual build and runtime acceptance pending. Loader ABI v2, PANEL application ABI, desktop appearance and prior BSP process scheduler remain unchanged. The preceding 08.2g-a/h-a user screenshots confirmed BSP 1x1 and 2x2 matrix arithmetic and one completed AP job; the log showed a DNS timeout, so DNS remains intermittent.


## STAGE 08.3d–08.3f / 08.4a — expanded VA, large buffers, multi-page SHM and GPU resource foundation

Process VA window expands from 2 MiB to 16 MiB (4096 4 KiB pages). Eleven private table pages per process (PML4, PDPT, PD, eight PTs) are allocated from the existing 384-page arena, rolled back if creation fails, and reclaimed on destruction. The first 2 MiB retains the existing ELF/stack ABI including guard and optional stack randomization. The upper 14 MiB is a bounded buffer arena. PTE software bits 9 and 10 distinguish anonymous and registry-owned shared leaf mappings; no giant per-process leaf array is required. Usercopy walks the full 16 MiB window, still checks every page and every ancestor for user/present/write permissions. AP remains on the supervisor root.

MMAP/MUNMAP (26/27) retain their ABI, now up to 2048 anonymous pages (8 MiB) total per process and per call, eager individually owned frames, virtually contiguous ranges, zero-fill, allocation rollback, RW/NX, local invalidation, checked partial unmap. Shared and ELF pages cannot be unmapped through MUNMAP. The full window is not automatically backed by RAM. No demand paging, larger ELF segment window, 64-bit physical allocator above 4 GiB, dynamic arena growth, or general SMP user scheduler. Large eager mapping/unmapping runs with BSP interrupts disabled, so latency is bounded by the allocation limit but may be noticeable. Boot acceptance marker: AETHER USER VA 16 MIB BUFFER LIMIT 8 MIB. Actual large mapping requires application use.

SHM extends the existing 8-object registry: up to 256 pages (1 MiB) per object, 2048 physical pages globally, 1024 mapped shared pages (4 MiB) per process. Frames need not be physically contiguous. Attach reserves a contiguous VA run and maps the entire frame list; duplicate mappings are denied. Reference accounting counts mapped pages, not object mappings. Detach preflights the complete frame list, clears all mappings and decrements all refs. Reaping decrements each leaf independently; frames remain registry-owned until closed and all refs reach zero. Creation zeroes every page and rolls back all frames on allocation or mapping failure. Existing PID grant and close semantics unchanged; already attached peers are not forcibly revoked. ABI 36 remains the one-page create; new 41 SHM_CREATE_EXT(handle_out_ptr,bytes) rounds up to pages. ABI 37–40 operate on the whole object. Shell shm reports object count, physical page count and mapped page references. AETHER USER MULTIPAGE SHM MAPPED is emitted on creation of a multi-page object. Cross-process sharing and large allocation execution are pending manual application verification; registry online alone is not proof.

GPU 08.4a: preserve the verified VirtIO 2D compositor. Read offered device feature bits and optional device configuration capset count (unknown if absent/unstable), without enabling VIRGL or another 3D protocol. Introduce one offscreen 2D resource per managed app, max 128x128 B8G8R8X8 pixels, resource handles owned by PID, a permanently reserved 64 KiB DMA32 staging span proven contiguous by translation. Each upload checks user range/length, copies to supervisor staging, issues fenced ATTACH_BACKING, TRANSFER_TO_HOST_2D, DETACH_BACKING; only after successful detach is staging reused/cleared. Close/reaping issues fenced RESOURCE_UNREF. Any invalid response or timeout quarantines the existing GPU, including all DMA backing, instead of reusing it. No user-supplied physical addresses or arbitrary GPU command streams. GOP remains the fallback. No GPU shader execution, tensor acceleration, native RTX/CUDA, IOMMU, GPU virtual address space or VRAM allocator. Standard VirtIO 2D does not expose a compute backend; GPU compute remains unavailable until an accelerated protocol and verified host backend are implemented. CPU work dispatch remains CPU-only.

New external application syscalls:
- 42 GPU_INFO(dst_ptr,capacity) -> 32 bytes. Eight little-endian u32 values: version=1, online=1, offered low feature bits, negotiated low feature bits=0, capset count (0xffffffff unknown), compute backend=0, max width=128, max height=128. Offline returns -19.
- 43 GPU_RESOURCE_CREATE(width,height) -> positive owned handle.
- 44 GPU_RESOURCE_UPLOAD(handle,src_ptr,bytes) -> byte count after successful fenced transfer/detach. Exact width*height*4 bytes required.
- 45 GPU_RESOURCE_CLOSE(handle) -> 0.
GPU operations are capability-gated and serialized on BSP. No rendering of offscreen resources or readback API yet. Shell gpu reports current capability information. Boot markers: AETHER GPU OFFSCREEN RESOURCE SERVICE ONLINE and AETHER GPU COMPUTE BACKEND UNAVAILABLE 2D ONLY. Actual offscreen creation, upload and close emit AETHER GPU OFFSCREEN RESOURCE CREATED, AETHER GPU OFFSCREEN DMA TRANSFER PASS and AETHER GPU OFFSCREEN RESOURCE RELEASED. These require application calls, not just boot. No tests or sample test infrastructure added.

Bootloader ABI v2, existing PANEL binary and CPU compute ABI unchanged. Manual build/QEMU run pending. Keep the optional COM2 clipboard argument and bridge unchanged.


## STAGE 08.4b — optional accelerated VirtIO context transport

Preserve the 2D compositor and resource ABI. If a device offers VIRGL and reports a stable nonzero capset count <=16, negotiate VIRGL and optionally CONTEXT_INIT together with VERSION_1. No RESOURCE_BLOB, Venus, arbitrary renderer streams or ring-index fences. Plain virtio-gpu-pci remains a 2D device, and does not gain a shader backend by negotiating nothing. The driver uses its existing reserved control page, extending the response descriptor to the remaining 3072 bytes. Display-info minimum response remains 408 bytes. All commands validate response length, used descriptor identity, response type and fence ID. Failure quarantines the device; GOP remains fallback.

On a negotiated accelerated device enumerate GET_CAPSET_INFO entries with bounds and duplicate/zero-ID checks; retain ID, max version and max size. GET_CAPSET is restricted to advertised VirGL/VirGL2 IDs and their exact advertised maximum version; payload limit 3048 bytes and validated writable user range. Other capsets may be listed but are not usable protocols. The context API creates at most one context per process slot with a monotonic handle and PID ownership. A trusted shell context uses slot 0. CTX_CREATE uses a bounded fixed debug name and context ID; explicit capset selection requires CONTEXT_INIT and a supported VirGL family ID (1 or 2). Default context is allowed only for a pure VirGL family device to avoid guessing a mixed backend. CTX_DESTROY is fenced and also invoked on managed process reaping. No renderer command-stream submission or shader execution, no actual hardware compute claim. A host can implement VirGL in software, so a successful context does not independently establish physical GPU acceleration.

ABI extensions (external app capability):
- 42 GPU_INFO same 32-byte layout, negotiated low feature bits now reflect actual negotiated features; compute backend remains 0.
- 46 GPU_CAPSET_INFO(index,dst_ptr,capacity) -> 12 bytes: three LE u32 values ID, max version, max size; -2 absent.
- 47 GPU_CAPSET_DATA(id,version,dst_ptr,capacity) -> actual bytes copied; -22 unsupported version/ID family, -90 exceeds response buffer/capacity, -14 bad pointer.
- 48 GPU_CONTEXT_CREATE(capset_id) -> positive owned handle; -95 unsupported, -16 already owns a context.
- 49 GPU_CONTEXT_CLOSE(handle) -> 0; -9 foreign/invalid handle.
Shell: gpu (feature/context status), gpucaps (enumerated capsets), gpuctx (trusted shell context create), gpuclose (destroy). On normal 2D QEMU, gpucaps reports no negotiated renderer capsets; gpuctx returns -95. Expected 2D boot markers remain AETHER VIRTIO GPU 2D DRIVER ONLINE, AETHER GPU OFFSCREEN RESOURCE SERVICE ONLINE, AETHER GPU COMPUTE BACKEND UNAVAILABLE 2D ONLY, AETHER GPU COMPOSITOR SCANOUT PASS. On a supported accelerated host: AETHER GPU CAPSET ENUMERATION PASS and AETHER GPU VIRGL CONTEXT TRANSPORT ONLINE. Actual context create/destroy emit AETHER GPU VIRGL CONTEXT CREATED / DESTROYED. Both paths explicitly report AETHER GPU SHADER EXECUTION NOT IMPLEMENTED.

The current Windows QEMU command uses virtio-gpu-pci and SDL without GL; accelerated backend availability in the installed QEMU binary has not been established. Inspect qemu-system-x86_64.exe -device help and -display help before changing the device/display configuration. A compatible build with virglrenderer and GL host support is required for virtio-gpu-gl-pci; do not silently replace the working device. Venus needs separate blob and Vulkan protocol work. Reference: OASIS VIRTIO 1.2 section 5.7.6.7–9 (https://docs.oasis-open.org/virtio/virtio/v1.2/virtio-v1.2.html) and QEMU virtio-gpu documentation (https://www.qemu.org/docs/master/system/devices/virtio/virtio-gpu.html).

No bootloader, PANEL, CPU scheduler, shared-memory or desktop theme changes. No tests added or author-side build/run. Previous 08.4a runtime confirmed boot, expanded VA configuration, SHM registry, GPU service, GPU scanout, DNS, clipboard and AP matrix computation; actual large user allocations, shared mappings and offscreen transfers remain unverified. Next step is a bounded renderer command encoder, resource/readback path and a verified shader workload on a compatible backend, not a CPU fallback mislabeled GPU.


## STAGE 08.4c — bounded renderer encoder and first compute shader

The user confirmed 08.4b VirGL feature negotiation, enumeration of two capsets, compositor scanout and BSP/AP runtime using a single virtio-vga-gl device, -vga none and SDL gl=core. The earlier dual-adapter virtio-gpu-gl-pci configuration failed on the Windows host. Persistent context create/destroy was not confirmed by that log. The single-adapter configuration is now the recommended accelerated launch; ordinary virtio-gpu-pci remains a fallback.

The GPU driver now has a bounded little-endian VirGL command encoder (480 payload bytes), a separate scratch context and resource outside per-process IDs, and a synchronous fenced create/attach/submit/transfer/readback/destroy path. All work remains on BSP with interrupts disabled; user code cannot submit arbitrary TGSI or command streams. Only fixed kernel operations are allowed. A VirGL capset blob is fetched into the existing bounded response descriptor, length validated; BGRA8 renderability and VirGL2 compute/SSBO/barrier/workgroup limits checked before the corresponding operation. Unsupported returns -95. Fence/transport failure quarantines the device and permanently reserved DMA backing. A numerical/readback mismatch after successful teardown returns -5. No CPU fallback is returned as a renderer result.

- GPU_CLEAR: fixed 16x16 BGRA8 texture, mask 0..7 selects exact 0/1 red/green/blue channels, opaque alpha. Create surface and bind framebuffer, submit CLEAR, then TRANSFER_FROM_HOST_3D. Initial texture seeded with a different value and staging poisoned before readback; compare every returned pixel against the requested color. Scratch context and resource are destroyed after readback. This is renderer execution, not a programmable graphics shader.
- GPU_ADD4: fixed TGSI compute shader, one invocation, one 48-byte shader buffer: eight input u32 values followed by four result u32 values. Two four-lane loads, UADD and a four-lane STORE, followed by memory barrier, fenced transfer and readback. Modular u32 addition. Output buffer initialized to the bitwise complement of the expected result, and guest staging poisoned before readback. Verify unchanged inputs and all result words before returning the actual renderer-produced values. GPU_INFO backend field becomes 1 only after verified ADD4 readback, not simply feature discovery. A backend can execute in software; these markers do not identify a physical GPU or establish performance.

ABI:
50 GPU_CLEAR(rgb_mask,dst_ptr,capacity) -> 1024 bytes of BGRA8 pixels, checked copyout.
51 GPU_ADD4(src_ptr,src_capacity,dst_ptr,dst_capacity) -> 16 bytes (four little-endian u32 values), input at least 32 bytes (vectors A then B). Existing APP capability; buffers checked before submission. No retained user addresses.
Shell: gpufeatures, gpuclear (green tile), gpuadd 1 2 3 4 5 6 7 8 (expected 6 8 10 12). gpu reports whether ADD4 readback has been verified. gpuctx/gpuclose remain available for persistent context management; scratch operations have their own context.

Expected boot: AETHER GPU BOUNDED RENDERER SERVICE ONLINE on VirGL. Actual runtime success: AETHER GPU RENDER CLEAR READBACK PASS and AETHER GPU COMPUTE SHADER ADD4 READBACK PASS. Mismatch logs AETHER GPU RENDER READBACK MISMATCH or AETHER GPU COMPUTE READBACK MISMATCH. These are application-triggered operations, not synthetic boot tests. No general graphics shader pipeline, matrix compute, performance benchmark, native NVIDIA driver, GPU VM/IOMMU, multi-queue or asynchronous submission yet. No author-side build/run/test. The protocol is based on the VirtIO GPU wire structures in include/uapi/linux/virtio_gpu.h and VirGL layouts in virgl_protocol.h/virgl_hw.h; TGSI syntax per Mesa Gallium. Existing loader, PANEL, scheduler and visual theme unchanged.


## STAGE 08.4c.1 — VirGL2 capability layout correction

The 08.4c user run at 11102ac confirmed persistent context creation/destruction and two successful green render-target readbacks. ADD4 returned -95 before shader submission. Static review found that the five compute-related offsets were each four bytes early. The v1 prefix is 308 bytes, followed by 21 32-bit words before capability_bits. Correct offsets in the capset payload (excluding the 24-byte VirtIO reply header): capability_bits 392, max_shader_buffer_frag_compute 432, max_compute_work_group_invocations 452, max_compute_grid_size 460, max_compute_block_size 472. Optional 64-byte renderer string starts at 696. Each field read is bounded by the actual response length; missing v2 fields cannot authorize compute. The renderer string is reported only when its whole field is present and sanitized to printable ASCII. Older hosts may not report a name. The compute and memory-barrier flags, nonzero SSBO and workgroup limits remain mandatory; no bypass.

The gpufeatures command now reports capset ID/version/length, host-reported renderer, GLSL level, raw capability flags, SSBO count, workgroup invocations and grid/block dimensions. Full details also go to debugcon, including individual compute/barrier flags and eligibility. ADD4 capability rejection emits the same diagnostics followed by AETHER GPU COMPUTE CAPABILITIES REJECTED. This fixes a definite parser defect, but does not establish that the current host actually supports the shader. Use gpufeatures, gpuclear, gpuadd 1 2 3 4 5 6 7 8, gpu. Expected ADD4 output 6 8 10 12 and AETHER GPU COMPUTE SHADER ADD4 READBACK PASS only after verified renderer readback. The renderer name is host-reported, not independent evidence of physical GPU execution. No shader/ABI, bootloader, application, or CPU scheduler changes; no new tests or author-side build/run.


## STAGE 08.4d–08.4g — persistent tensor service and deferred GPU queue (first bounded implementation)

User runtime at 6248278 confirmed the corrected VirGL2 capset parser: host-reported NVIDIA GeForce RTX 2080 SUPER, GLSL 460, capset 2/version 2/1408 bytes, flags 0x5ef7fbff, 16 compute SSBOs, 1024 maximum workgroup invocations. Green texture clear and fixed ADD4 returned correct readbacks. DNS timed out in that run. Preserve working single virtio-vga-gl, -vga none, SDL gl=core configuration.

New gpu_tensor module uses eight independent permanently reserved DMA32 pages (32 KiB total), verified contiguous at driver initialization. One managed GPU buffer per process slot, including trusted terminal slot 0. Each buffer is 48..4096 bytes, 4-byte aligned size; one dedicated persistent VirGL context and R8 shader-buffer resource with separate ID ranges. Creation is capability gated, initializes backing to zero and performs a fenced upload. Context/resource/backing survive repeated operations; each fixed shader is created once and cached in that context. Destroy context, detach backing, unref resource and clear page on successful close or process reaping. On transport error device/backing are quarantined instead of reusing uncertain ownership. No raw user DMA, arbitrary shader text, physical addresses, or foreign handle access.

Four fixed operations (row-major for matrix):
1. UINT32 2x2 matrix multiplication, modulo 2^32.
2. FP32 2x2 matrix multiplication.
3. FP32 four-lane addition.
4. FP32 four-lane multiplication.
All use the first 48 bytes of the persistent buffer: A at 0..16, B at 16..32, output at 32..48. Two input vector loads, fixed TGSI arithmetic/swizzles, four-lane store, barrier, fenced transfer and readback. Shader creation and dispatch are separate bounded submissions. Integer result compared against exact modular CPU reference. FP32 accepts finite IEEE-754 binary32 input; exact integer-valued input in [-2048,2048] has an exact integer-computed FP32 reference. Other finite FP32 inputs receive a readback/finite-output check, not an independent numerical oracle. Nonfinite output outside the exact subset is rejected. Output is seeded and guest result lanes poisoned before readback; actual GPU-produced values returned, never CPU fallback. A mismatch fails the job and disables further operations on that buffer until closed. GPU_INFO backend bit now denotes successful verified readback of any supported compute operation. No model inference, arbitrary matrix dimensions, batching, FP16/quantized kernels, or VRAM allocator.

New APP-capability ABI:
52 TENSOR_BUFFER_CREATE(bytes) -> positive buffer handle.
53 TENSOR_BUFFER_WRITE(handle,offset,src_ptr,bytes) -> bytes written, fenced upload.
54 TENSOR_BUFFER_READ(handle,offset,dst_ptr,bytes) -> bytes copied from coherent backing after completed transfer.
55 TENSOR_SUBMIT(buffer_handle,op) -> positive job handle, queued (no shader dispatch in submit).
56 TENSOR_STATUS(job_handle) -> 1 queued, 2 running, 3 complete, 4 failed.
57 TENSOR_COLLECT(job_handle,dst_ptr,capacity) -> 16 output bytes; -11 pending, -90 insufficient output, -14 bad pointer; consumes result or failed-job errno.
58 TENSOR_CANCEL(job_handle) -> 0 for queued/completed/failed, -16 if running.
59 TENSOR_BUFFER_CLOSE(handle) -> 0, -16 if queued/running.
Owner PID and slot validated. One outstanding job per buffer; upload/read/re-submit blocked until collect/cancel. Handles monotonic, no retained user pointer. Queue is round-robin across slots, one job serviced per BSP idle iteration. At a scheduler boundary pending work can select idle even when user tasks remain runnable; actual device commands never issued in timer interrupt. The application submit/collect API is asynchronous; current backend still serializes and polls each fence with BSP IF=0. No multiple outstanding hardware command chains, preemptible GPU jobs, independent completion IRQ or GPU/CPU overlap guarantee. Process exit reaping discards queued jobs and closes the buffer. Failed device leaves permanently reserved backing untouched.

Shell commands (type separately):
gpubuf
gpumat 1 2 3 4 5 6 7 8
gpujobs
gpufmat 1 2 3 4 5 6 7 8
gpujobs
gpufadd 1 2 3 4 5 6 7 8
gpujobs
gpufmul 1 2 3 4 5 6 7 8
gpujobs
gputensor
gpubufclose

Expected matrices [19 22; 43 50], vectors [6 8 10 12] and [5 12 21 32], exact reference match for each. gputensor shows same shell buffer handle, 4 cached shaders, completed job count 4 for this sequence. Repeat a completed operation to exercise shader reuse; no second buffer allocation required. FP32 shell accepts decimal integers [-2048,2048] or raw finite hex bits prefixed 0x; integral results displayed decimal, nonintegral bits hexadecimal. gpucancel discards outstanding queued/result state. If gpujobs returns pending, retry after service. Boot marker AETHER GPU TENSOR QUEUE SERVICE ONLINE indicates available service, not execution. Actual job markers include AETHER GPU PERSISTENT TENSOR BUFFER CREATED, AETHER GPU TENSOR JOB QUEUED, AETHER GPU TENSOR SHADER CACHED, AETHER GPU UINT32 MATMUL2 READBACK PASS, AETHER GPU FP32 MATMUL2 READBACK PASS, AETHER GPU FP32 ADD4 READBACK PASS, AETHER GPU FP32 MUL4 READBACK PASS, AETHER GPU TENSOR EXACT REFERENCE PASS, AETHER GPU TENSOR JOB COMPLETED, AETHER GPU PERSISTENT TENSOR BUFFER RELEASED. Numerical/readback and queue runtime acceptance pending. Old scratch ADD4, compositor, loader and PANEL ABI preserved. No author-side compilation, execution or new test infrastructure.


## STAGE 08.5a–08.5h — bounded KLAREN native decoder and variable GPU batch service

The user confirmed FP32 MATMUL2 from the 08.4d-g engine: 19 22 / 43 50, exact reference match. The screenshot's gpuclose -9 is expected when no ordinary renderer context is open; use gpubufclose to close the separate tensor context.

08.5a/b: apps/klaren.rs is a standalone native Ring 3 ELF64 decoder using the existing INT 0x80 VFS, MMAP/MUNMAP and process ABI. No host inference, Python runtime, or third-party ML library in the guest. The app maps model weights and KV cache into its own address space and runs integer Q16.16 arithmetic. Dimensions are validated from the model header: embedding dim 4..64, hidden 4..128, layers 1..4, context 2..64, vocabulary 258. Each matrix is row-major and its exact shape is checked by the fixed format. No arbitrary graph interpreter. All mutable app memory is stack or anonymous MMAP; ELF is RX-only. Disk-backed VFS reads now accept up to 4096 bytes; other VFS reads/writes retain 256-byte limit.

08.5c: each existing persistent GPU compute slot grows from 4096 to 65536 bytes, 8 slots and 512 KiB of supervisor-owned DMA32 backing total. Syscalls 53/54 accept at most 4096 bytes per user copy, with offset and total allocation checks. New syscall 60 TENSOR_SUBMIT_BATCH(buffer_handle,records) queues variable-length FP32 addition over records, one workgroup per record using TGSI BLOCK_ID. Layout per record is unchanged: A[4] (16 B), B[4] (16 B), C[4] (16 B). Up to floor(buffer_size/48) records, at most 1365, further bounded by advertised grid limit. Shader cached in persistent context; all output lanes read back and checked for finiteness; exact integer-valued input subset has full exact reference checks, plus input hash comparison. COLLECT returns the first four values and consumes the job; READ after collect exposes the rest of the buffer. No general GPU matrix dimensions, multiple hardware queues, FP16 shader arithmetic, native CUDA, or GPU decoder integration yet. gpubuf now creates 65536 B; gpubatch 1024 generates deterministic operand vectors and submits 4096 additions, gpujobs returns the first result [1,3,5,7] plus the record count and exact reference status. This is a real shell operation, not a boot-time self-test. AETHER GPU FP32 BATCH ADD READBACK PASS is emitted on successful full readback. Larger backing and batch shader are pending runtime verification.

08.5d/e: NXW v1 is a custom little-endian model file, not GGUF/safetensors. Fixed 32-byte header: magic NXKLR001 (8 bytes), six u16 fields (dim, hidden, layers, context, vocab=258, dtype=1 FP16 / 2 signed INT8 / 3 signed INT4), u32 payload bytes, u32 CRC32 of payload, u32 reserved=0. Maximum file 512 KiB. Payload tensor order: embedding[vocab,dim], position[context,dim]; for each layer norm1[dim], q/k/v/o[dim,dim], norm2[dim], up[hidden,dim], down[dim,hidden]; final norm[dim], head[vocab,dim]. Each tensor starts with u32 scale (0 for FP16, positive Q16.16 for quantized); followed by FP16 words, signed INT8 bytes, or two signed two's-complement INT4 nibbles per byte (low nibble first). Decode into Q16.16 i32; finite weights bounded to [-16,16]; reject invalid sizes, scales, nonfinite halves, extra bytes and CRC mismatch. CRC32 detects corruption, not authenticity. Compressed formats are storage formats, not execution precision; they expand in RAM. The disk file must be /disk/apps/KLAREN.NXW. tools/pack_klaren.py accepts --json containing shape {dim,hidden,layers,context} and weights object with embedding, position, layer0.norm1, layer0.q/k/v/o/norm2/up/down, etc., norm, head. Optional --train-text trains a new small compatible model on user-supplied UTF-8 corpus using host PyTorch; all training is explicitly user-run. This is NOT a converter or loader for the existing KLAREN 20.9B MoE. No original weights included.

08.5f/g/h: single-head causal self-attention with incremental per-layer K/V cache, learned absolute positions, RMSNorm (epsilon approximately 1e-5), linear Q/K/V/O, residuals, ReLU feed-forward and final logits. Fixed-point softmax approximation (1+x/256)^256 on max-subtracted scores, clamped activations, greedy argmax. Byte tokenizer maps each UTF-8 byte to 0..255, BOS=256, EOS=257; no BPE, sampling, multihead/GQA, RoPE, MoE or production KLAREN identity. Load prompt /disk/apps/PROMPT.TXT as raw bytes; BOS plus prompt must fit context. Generate at most 16 new bytes, bounded by remaining context, stop on EOS. Nonprintable/non-ASCII output escaped in report. Shell klaren spawns /disk/apps/KLAREN.ELF and reports PID; klrlog PID reads /tmp/klr<PID>.txt. Successful app report ends INFERENCE COMPLETE. Error report contains ERROR; absence is not success. Each run creates a unique report; remove old reports from bounded RAMFS when no longer needed. No claim of useful conversational quality for a miniature model; training and fixed-point approximation affect output. Decoder is CPU-only in this version. GPU batch engine is separate.

Build native app using Rust 1.91.0, x86_64-unknown-none, edition 2024, panic abort, opt-level=s, static relocation, large code model, no-redzone, no PIE, max-page-size=4096, linker script apps/klaren.ld, strip symbols; output bootloader/target/esp/APPS/KLAREN.ELF. Copy a compatible packed NXW model and prompt into that same APPS folder before launching QEMU. Use the existing single virtio-vga-gl, -vga none, SDL gl=core configuration. The runtime and new GPU batch path have not been compiled or run by the author. Manual acceptance pending. No new test infrastructure, no changes to bootloader or PANEL source.


## STAGE 08.6a–h — KLAREN V2 native multihead decoder and tiled GPU linear operators

08.5 user runtime completed native INT8 decoding of the miniature model with 15 generated bytes and EOS. Preserve apps/klaren.rs, tools/pack_klaren.py, KLAREN.ELF and NXKLR001. GPU batch from 08.5, FP16/INT4 paths and full runtime resource reclamation were not independently confirmed by the supplied inference screenshot.

08.6a/b: apps/klaren2_math.rs supplies row-major bounded matrix multiply A[M,K] * B[K,N], M<=512, K<=256, N<=128. Decoder uses it for Q/K/V/O, SwiGLU gate/up/down and LM head, N=1. CPU path uses signed Q16.16 products with 64-bit accumulation. Explicit GPU path packs each four-term partial dot into a 48-byte record (four FP32 A, four FP32 B, replicated FP32 DP4 result). Zero-pad tails, tile across output positions, one TGSI workgroup per record, maximum 1365 records per persistent 64 KiB buffer. Use existing deferred queue, fences and readback. Runtime converts bounded Q16.16 inputs to binary32 bits without kernel FP, checks each returned partial dot against a fixed-point integer reference with conservative FP32 rounding tolerance, accumulates the GPU results on CPU and clips at activation bounds. No CPU fallback on GPU failure. This is a functional tiled dot backend, not optimized GEMM, full-GPU transformer, or performance claim. CPU reference verification and synchronous transport impose significant overhead. Attention score/reduction, normalization, RoPE, SwiGLU elementwise activation and token sampling remain CPU-side.

61 TENSOR_SUBMIT_DOT_BATCH(handle,records) -> job handle. Same 48-byte layout as batch ADD; result of TGSI DP4 replicated in all four output lanes. Kernel checks unchanged input hash, finite output, equal replicated lanes and exact reference where supported.
62 TENSOR_STAGE_WRITE(handle,offset,src_ptr,bytes) -> staged bytes, max 4096 per call. Writes checked supervisor backing without immediate device upload. Tensor execute uploads backing before shader dispatch. READ before submit reflects staged local data, not an independent device readback. Existing 53 immediate upload semantics unchanged. APP capability and PID/slot ownership required. Shell gpubatchdot N uses generated operands; first dot is 20 (replicated four times). For N=16 expect 16 records, 64 stored lanes, exact reference match. AETHER GPU FP32 BATCH DOT READBACK PASS is emitted on successful kernel readback. GPU ADD batch remains available.

08.6c: native user assembly klr_dot_avx2 handles eight signed i32 Q16.16 elements per iteration using VPMULDQ for even/odd lanes, 64-bit accumulation, scalar tail, VZEROUPPER. CPUID AVX/OSXSAVE/AVX2 and XGETBV XMM/YMM checks select this path, scalar fallback when unavailable. No new kernel xstate ABI; existing AVX context preservation required. CPU mode reports CPU AVX2 Q16.16 or CPU scalar Q16.16. GPU mode reports GPU DP4 / AVX2 attention or scalar attention. SIMD performance and numerical equivalence beyond static review are not yet runtime verified.

08.6d/e/f: apps/klaren2.rs loads a versioned NXKLR002 model from /disk/apps/KLAREN2.NXW. 32-byte header retains v1 six u16 fields and length/CRC32; final u32 stores head count instead of reserved zero. Limits: dim 4..128, hidden 4..256, 1..4 layers, 2..256 context, 1..8 heads, dim divisible by heads, even head dimension, vocab 258..512. Payload begins (vocab-258) pairs of little-endian u16 token IDs in merge order. Byte tokens 0..255, BOS 256, EOS 257, merges IDs 258+. Merge references strictly earlier non-special IDs, no duplicate pair, expansion length <=64 bytes. Greedy ordered pair merges at encode; bounded recursive expansion at decode. No production tokenizer compatibility. Then tensors embedding[vocab,dim], rope[context,head_dim] (interleaved cos/sin), each layer norm1, q/k/v/o, norm2, gate[hidden,dim], up[hidden,dim], down[dim,hidden], final norm and head[vocab,dim]. Per-tensor scale and FP16/INT8/INT4 packing unchanged. RoPE table must decode to [-1,1]. Fixed-point activations, single causal softmax per head, independent head-scaled score, per-layer full K/V cache, interleaved adjacent RoPE pairs, SwiGLU = SiLU(gate)*up; approximate fixed-point exp/silu, greedy argmax. Model format and trainer use matching head layouts, no absolute position embedding. tools/pack_klaren2.py learns deterministic bounded byte BPE from UTF-8 lines and trains matching multihead/rotary/SwiGLU architecture using existing Windows PyTorch or packs compatible JSON (shape, merges, named weights). No training inside guest. Host trainer uses real floating point, guest approximation can alter output. No GGUF, Safetensors, MoE, GQA, production KLAREN weights or conversational quality guarantee.

08.6g: ask TEXT or askgpu TEXT starts isolated KLAREN2.ELF process with a private /tmp/ai<PID> prompt file (mode 0400, 1-byte backend selection and <=88 printable terminal bytes). Spawn and prompt publication under BSP interrupt guard; failed staging terminates spawned process. Runtime closes/unlinks prompt on read; reaping cleans remaining owned prompt. No global mutable prompt. Output in /tmp/klr<PID>.txt; klrlog PID reads report. At most 16 new tokens / 160 decoded bytes, bounded context; escaped nonprintable output. Single-turn requests, no chat history. Report includes NXW2 CRC32 OK, BPE prompt tokens, backend, GPU dot jobs count and INFERENCE COMPLETE only on successful run. Error report contains ERROR; no silent CPU fallback for askgpu. GPU job count >0 plus DP4 readback marker needed to confirm offload. Existing klaren command still runs V1.

08.6h: private user VA expands to 32 MiB (16 PTs + three upper table pages), anonymous total/call limit 16 MiB. Low 2 MiB remains ELF/stack; disk applications now have a guarded 64 KiB stack with existing random top, boot worker stack unchanged. V2 mmap allocation max 8 MiB each, file max 2 MiB, decoded weights and KV cache checked by dimensions and actual allocator limits. FAT file read limit grows to 4096 clusters; exact cycle detection uses bounded supervisor-only 8192-entry hash scratch under IRQ guard, no increased kernel stack. Directory limits unchanged. Sequential VFS reads still traverse from first cluster and may be slow for large files. No demand paging, disk-backed weight mapping, >4 GiB PMM, larger GPU DMA buffers or full production model support. Boot marker AETHER USER VA 32 MIB BUFFER LIMIT 16 MIB.

Manual build: train or pack KLAREN2.NXW to ESP/APPS with existing Python executable (no Conda); compile apps/klaren2.rs using same Rust 1.91.0 rustc flags and apps/klaren.ld as V1, output KLAREN2.ELF. Preserve existing KLAREN.ELF/NXW and PANEL. Build kernel and use working single virtio-vga-gl, -vga none, SDL gl=core. First manually validate gpubuf; gpubatchdot 16; gpujobs; gpubufclose. Then ask My name is, klrlog PID; askgpu My name is, klrlog PID. Use separate report PIDs and do not assume generated text. No build, training, QEMU or test infrastructure run/created by author. All new code awaits manual compilation and runtime validation.


## STAGE 08.7 — first memory-efficient runtime / persistent session block

08.6 user reports confirmed CPU AVX2 and VirGL GPU inference on the 11600-parameter NXW2 model, both generating KLAREN. and EOS; GPU report showed 64 DP4 jobs. This is a functional acceptance on one prompt, not general numerical equivalence or a throughput benchmark.

08.7a first transport optimization: cache the advertised maximum compute grid X per persistent buffer at context creation. Existing capability checks and resource ownership remain mandatory. Batch jobs upload/read back only the active 48-byte records rather than the whole 64 KiB resource; staged unused tail data remains local until an operation uploads it. Immediate WRITE (53) retains its full-resource upload behavior. Shell batch no longer pre-uploads the entire buffer before the deferred job. The existing per-partial numerical verification remains. This is lower transfer overhead, not a fully optimized GEMM kernel. No measured speedup yet.

08.7c/f: apps/klaren3.rs reuses the same validated NXKLR002 model file (KLAREN2.NXW), no retraining and no change of format. Read in <=4096-byte chunks with incremental CRC32 and validate every packed weight before inference. Retain the compressed payload and per-tensor offsets/scales, not a fully expanded Q16.16 copy of all weights. CPU INT8 and INT4 linear operators accumulate signed packed weights times Q16.16 activations in i64 and apply the tensor scale once per row. FP16 CPU and GPU mode decode one matrix into reusable bounded scratch. GPU arithmetic still FP32 DP4; no native GPU INT8/INT4 math. This loader streams the file into compact RAM, not on-demand disk paging or multi-gigabyte sharded model support. NXW2 dimensions and 2 MiB file limit unchanged. CRC32 is a corruption check, not a signature.

08.7d: V3 GPU mode also submits Q*K transpose scores and softmax-weighted V reductions per attention head via scaled matrix/dot operations. CPU computes normalization, RoPE, max/exp/softmax denominator and scalar reductions of partial DP4 results. Scaled GEMM applies divisor before clipping; fixed-point/FP32 rounding can change predictions. Existing verified DP4 and queue path reused; no CPU fallback on GPU failure. V2 uses divisor 65536 and retains its previous arithmetic. No fused attention kernel or GPU KV cache.

08.7e: user VA 64 MiB with 32 MiB anonymous quota, 32 private PTs. Existing 384-page table arena may limit simultaneous processes; allocation failure is reported and partial tables rolled back. Existing low ELF region, guard pages, usercopy checks and ownership retained. This is a bounded expansion; not a production large-model address space. Boot marker AETHER USER VA 64 MIB BUFFER LIMIT 32 MIB.

08.7h/i: compile apps/klaren3.rs using existing apps/klaren.ld and V2 rustc flags as KLAREN3.ELF. Commands ask3 TEXT and askgpu3 TEXT spawn a persistent CPU or GPU session. chat3 PID TEXT stages at most one pending private prompt for that specific live session and its selected backend. Model, decoder, KV cache and GPU context remain alive across turns; request waits via syscall sleep, not busy polling. Each turn appends BOS/prompt/generated tokens/EOS; if insufficient context for next request, reset the KV cursor. Not full conversational quality, no disk persistence, no cross-session context. klrlog PID reads latest report (may be partial during inference). Includes turn, packed bytes, scratch bytes, KV bytes, context used, per-turn GPU job count, model load/prefill/decode ticks and INFERENCE COMPLETE. Load ticks on subsequent turns are zero because weights are not reloaded. These are guest PIT ticks (100 Hz), may undercount during IRQ-off GPU fence polling and are not wall-clock throughput. Use kill PID to terminate, normal process cleanup releases the session, pending request and GPU resource. Old ask/askgpu and V1 remain available. No original production model execution claim.

08.7b/g remaining: GPU resource/context persists, but matrix weights are still staged per operation; actual GPU weight residency, optimized/fused GEMM, GPU quantized execution, production address space and demand-paged/sharded loading are not implemented. Original KLAREN MoE routing requires real config and tensor layout. tools/audit_model.py --model PATH [--output audit.json] inventories selected config fields and local safetensors headers only, checks shard ranges and optional weight_map, reports serialized elements/bytes and expert-name hints. No tensor data read, no weights exported, no converter or expert router. Packed tensor element count is not necessarily logical parameter count. No model data is included in repo.

Manual acceptance: reuse KLAREN2.NXW, compile only new KLAREN3.ELF plus kernel; launch with known working VirGL config. Run gpubuf; gpubatchdot 16; gpujobs; gpubufclose. Start ask3 My name is; klrlog actual PID; chat3 same PID My name is; klrlog again; kill PID. Repeat with askgpu3 and check nonzero GPU dot jobs and INFERENCE COMPLETE for both turns. The model was trained on small independent lines, so second-turn text may differ; verify state, not a canned response. INT4 and FP16 branches need separately packed compatible NXW2 models to accept them. Verify old V2 still launches and all previous boot markers survive. No author-side build, training, QEMU or test infrastructure.


## STAGE 08.8 — resident quantized compute, fused attention and bounded sharded MoE

08.7 user reports confirmed persistent CPU session (context used 9 then 18, no reload on second turn) and GPU linear+attention inference (144 DP4 jobs, KLAREN. / EOS). 08.8 keeps V1–V3 and their commands, and adds a distinct V4 runtime. All new code awaits user compilation and runtime acceptance.

Resident GPU service: kernel/src/gpu_resident.rs adds a second SSBO per managed tensor context. Reserved DMA32 backing is 256 KiB per process slot (2 MiB over eight slots); the existing 64 KiB activation/result buffer stays separate. Verify contiguous backing at initialization. Resource creation needs at least two compute SSBOs and the previously validated compute capabilities. Fenced partial transfers use byte offsets both in resource box.x and backing offset; no user DMA addresses. The control queue backing grows to two pages, preserving the descriptor ring and isolating a request region from a full response page. Encoder capacity 2048 bytes, shader text bounded, fixed shader sources only. Existing queue, PID ownership, capability checks, checked usercopy and quarantine behavior retained. Weight resource detach/unref and context cleanup on buffer close or process exit; backing remains reserved on transport error.

63 RESIDENT_OPEN(tensor_handle) -> 262144 bytes. Requires live tensor context with >=16388 bytes.
64 RESIDENT_WRITE(tensor_handle,byte_offset,src_ptr,bytes) -> bytes uploaded. Aligned offset/count, <=4096 per call, within 256 KiB resource.
65 RESIDENT_GEMV(tensor_handle,weight_offset,rows,cols,dtype) -> queued job handle.
67 RESIDENT_GEMM(tensor_handle,weight_offset,rows,cols,dtype,rhs) -> queued job handle; rhs 1..8.
For 65/67: rows 1..512, cols 1..256, dtype 2 signed INT8 or 3 signed INT4. Row byte stride = ceil(cols/4)*4 for INT8, ceil(cols/8)*4 for INT4. INT4 low nibble first, two's complement. Weights already uploaded and owned by this context. Stage FP32 activation vectors via 62 at byte offset 16, column-major (each RHS is contiguous). Kernel writes header at offset 0. One workgroup per output row/RHS pair, unpack sign via TGSI IBFE and I2F, accumulate FP32; output row-major at offset 16384, read via 54 after 57 collect. Bounds include actual grid and resource capacity. No weight re-upload during dispatch; output poisoned before submission and finite readback checked in kernel. Kernel returns first four values through standard collect. User runtime verifies each GEMV result against bounded integer reference with FP32 rounding tolerance and applies per-tensor scale to actual GPU result. Multi-RHS GEMM is exposed via ABI but not used by current autoregressive decoder. No tensor-core instructions, native NVIDIA driver, GPU VM/IOMMU, performance or physical VRAM placement guarantee. The renderer owns the persistent GL resource; actual placement is controlled by host driver.

66 FUSED_ATTENTION(tensor_handle,head_dim,tokens,fp32_scale_bits) -> queued job. Stage q, contiguous keys and contiguous values at byte offset 16, each FP32, layout [q:head_dim, K:tokens*head_dim, V:tokens*head_dim]. 1..128 head_dim, 1..256 tokens, all bounded by actual 64 KiB buffer capacity and grid; finite inputs in [-64,64], positive scale <=1. Output offset 16+4*head_dim*(1+2*tokens). One workgroup per output component; loops over only supplied causal tokens, computes scaled clipped QK scores, stable online max/exponential rescaling, weighted sum and normalization in one dispatch. No intermediate score readback. This is a simple fused implementation that repeats score calculation for each output component, not a tiled FlashAttention kernel. Runtime verifies output against high-precision integer reference with conservative tolerance; CPU reference is not returned as GPU output. KV cache still in user RAM; activations/keys/values uploaded per head. Large head/context combinations exceeding 64 KiB return explicit error. No silent CPU fallback. Standard collect/read/close ABI unchanged.

apps/klaren4_math.rs implements 16 fixed 16 KiB LRU matrix slots in the 256 KiB resident resource. Matrix identity and row tile key immutable for a session, per-row packed padding, upload only on miss, reuse across tokens and turns. CPU packed arithmetic retained; FP16 GPU path uses existing DP4, not resident quantized shader. Report GPU weight upload bytes counts actual model tile bytes, excludes initial resource zeroing; GPU cache hits/evictions and fused attention jobs are per turn. Dense one-layer miniature model should fit all its linear matrices in cache; second turn should show zero weight upload bytes with nonzero GPU jobs, if no eviction. No throughput guarantee: CPU verification and synchronous fence polling remain.

apps/klaren4.rs is a persistent native decoder with same NXW2 base format and limits. ask4 TEXT / askgpu4 TEXT start KLAREN4.ELF with existing KLAREN2.NXW. chat4 PID TEXT sends follow-up prompt (chat3 alias works), klrlog PID reads latest report (up to 2048 B), kill PID releases session. Dense weights and tokenizer preserved, no retraining needed. In GPU INT8/INT4 mode all linear layers use resident GEMV and attention uses fused shader. CPU mode uses packed CPU linear/AVX2 or scalar attention. Numerical approximations differ from V3; compare generated text and reference validation, not assume identical logits. Report INFERENCE COMPLETE only after all invoked operations succeed. Guest PIT tick measurements retain prior limitations.

MoE: compile the same V4 source with --cfg klr_moe as KLRMOE.ELF. Commands askmoe TEXT / askmoegpu TEXT select the separate MoE runtime. Base /disk/apps/KLRMOE.NXW contains shared attention/norm/embedding/head and expert-0 compatibility FFN tensors; MoE decoder skips those base FFNs. /disk/apps/KLRMOE.NXM header 32 bytes: magic NXMOE001; six u16 dim, hidden, layers, experts, top-k, dtype; u32 payload bytes, CRC32, reserved zero. Payload each layer router[experts,dim] (scale + packed bytes), followed by u32 CRC for each layer/expert in order. Experts 2..8, top-k 1..2, INT8/INT4. Stable deterministic top-k selection (ties lower expert ID), fixed-point softmax over selected logits, weighted SwiGLU FFN sum. Router CPU packed math. Only chosen experts evaluated in guest. Each /disk/apps/E<layer:02><expert:02>.NXE header magic NXEX0001; six u16 dim, hidden, layer, expert, dtype, zero; u32 payload bytes, CRC32, reserved zero. Payload gate/up/down in order, each scale+packed data. Validate identity, expected size, manifest CRC, per-tensor scale and decoded bounds before caching. Independent 4 KiB chunk reads, exact EOF, two RAM cache slots with LRU eviction across layers; selected missing shard loaded on demand, cache hits do not reread file. GPU matrix LRU independent, immutable expert keys; an evicted RAM shard can still have resident GPU tiles. Report cumulative expert routes, hits, misses, evictions, disk bytes. Eviction occurs only when routing exceeds two resident experts; no artificial route sequence. CRC32 detects corruption, not authenticity. Directory entries and file sizes remain bounded by existing FAT/VFS. Shared NXW2 base still fully read into compact RAM and <=2 MiB. No multi-gigabyte original checkpoint streaming, GGUF, Safetensors converter, original KLAREN MoE layout or 20.9B execution yet.

tools/pack_klaren4.py trains a separate tiny MoE on user-provided UTF-8 corpus using installed host PyTorch, matching RoPE/MHA/SwiGLU architecture, learned top-k router and load-balance auxiliary; all experts evaluated during host training but only selected nonzero mixture weights. Exports NXW2 base, NXM manifest and individual NXE shards with INT8/INT4 per-tensor scales. No original weights included or converted. Recommended first model dim=16, hidden=32, layers=1, heads=4, context=32, vocab target=288, experts=4, top-k=2, dtype=int4. Preserve KLAREN2.NXW (previous INT8 dense model) for first V4 dense acceptance.

Manual acceptance: compile KLAREN4.ELF and KLRMOE.ELF using previous rustc flags and apps/klaren.ld, only MoE build adds --cfg klr_moe. Build kernel and use the working virtio-vga-gl, -vga none, SDL gl=core setup. Start askgpu4 My name is, klrlog actual PID, chat4 PID My name is, klrlog again; expect successful output, GPU jobs >0, fused attention jobs >0, first turn uploaded bytes >0, second turn uploaded bytes=0 if matrices fit, then kill PID. Repeat with askmoe and askmoegpu (new INT4 MoE model); require manifest CRC, expert route/miss/disk counters, GPU INT4 GEMV and fused attention for GPU session, INFERENCE COMPLETE. Actual generated response can differ; expert eviction depends on route diversity. Inspect AETHER GPU RESIDENT WEIGHT RESOURCE ONLINE, AETHER GPU RESIDENT WEIGHT UPLOAD, AETHER GPU RESIDENT INT8/INT4 GEMV READBACK, AETHER GPU FUSED ATTENTION READBACK, AETHER GPU RESIDENT WEIGHTS RELEASED. Kernel readback marker is not independent numeric acceptance; runtime must finish without mismatch. No author-side build, training, QEMU or test infrastructure.


## STAGE 08.9 — native-resolution compositor and terminal usability

The supplied 08.8 screenshots confirmed two dense V4 GPU turns with 108 jobs and 36 fused attention jobs each, no repeated weight uploads on the second turn and nonzero cache hits. CPU MoE reports also showed actual expert loading and evictions. GPU MoE completion is not yet demonstrated: the last screenshots show report/session PID 6 not found. Multi-RHS GEMM is still unverified. No AI runtime changes in this usability block.

Graphics: replace the old 800x600 scanout cap with 2560x1440 (matching the GOP software backbuffer maximum). When graphics::display is available the VirtIO 2D resource dimensions match the actual GOP dimensions, independent of the host's default scanout dimensions. Direct row copies for same-size dirty regions, previous nearest-neighbor path only for a size mismatch. Marker AETHER GPU NATIVE RESOLUTION SCANOUT indicates selected resource setup; successful AETHER GPU COMPOSITOR SCANOUT PASS still required. Backing remains a contiguous supervisor-owned DMA32 reservation, now up to 14,745,600 bytes (14.0625 MiB). No live GOP mode switch, vector font or host DPI control. Host SDL scaling can still soften pixels if the window is not shown at 1:1. Wider terminal and resolution-aware layout, integer terminal font sizes 1/2/3 (5x7 pixel glyphs with 6-pixel advance); defaults to 2, or 3 for height >=1200. Complete printable ASCII glyphs, including braces. Existing compositor and GPU compute backend preserved. Bootloader unchanged.

Terminal: 192-byte editable ASCII command, independent shell current directory, 32-entry history, 128 logical lines of scrollback, wrap to visible columns, click a displayed output row to select its logical line, PageUp/PageDown for wrapped output pages, Up/Down command recall (including draft restore), Left/Right/Home/End/Delete/Backspace, Escape clears input, Ctrl+A selects input, Ctrl+L clears output. Shift/Caps Lock and US printable punctuation supported, no Unicode input or alternate keyboard layouts. F1-F4 and Tab window controls unchanged. Right-click on focused terminal pastes; no automatic execution of pasted commands.

Clipboard protocol remains opt-in via localhost COM2 TCP bridge tools/clipboard.ps1, port 18482. C <hex> accepts 1..4096 bytes of printable ASCII or LF; host converts LF to CRLF and uses Set-Clipboard. Ctrl+C copies selected output line, otherwise current command, otherwise transcript. Ctrl+Shift+C and copyout copy newest whole retained lines fitting 4096 bytes; copylog PID copies the report directly from RAMFS (up to 4096 bytes; may be incomplete while running). Status says queued, not Windows acknowledgement. Reconnect updated bridge after updating kernel. Paste P <id> / V <id> <hex> supports first printable ASCII line up to 192 bytes; input length checked before insertion at caret; Ctrl+A selection replaced on paste. Local fallback remains single-line; timeout uses existing local clipboard. No shared filesystem, external network exposure, unattended clipboard access or multiline command execution. Host process is explicitly user-run. Existing clipboard PS1 and new kernel support both directions; old script's 96-byte cap won't handle new frames.

Commands: help, cls/clear, ver/version, echo TEXT, dir [PATH]/ls [PATH], cd [PATH], pwd, type PATH/cat PATH (read up to 4096 bytes, ASCII display), md/mkdir, del/rd/rm (existing VFS nonrecursive removal semantics; not exact Windows type-specific behavior), ren/mv, copy SOURCE DEST (new /tmp file only, max 4096 bytes, refuses overwrite; disk stays read-only), tasklist/ps, ipconfig/net, doskey /history/history, exit (hide terminal window, not shut down OS), resolution (GOP dimensions), font 1|2|3, copyout, copylog PID. Case-insensitive command verb; paths normalize slash/backslash and . / .., bounded at 64 bytes, preserve case in path components. No quoting, wildcards, drive letters, redirection, pipes, batch scripting, environment variables, Windows binaries or CMD compatibility claim. Existing AI and GPU commands unchanged.

Manual acceptance: reuse existing ESP apps/models; rebuild only kernel, keep working -vga none -device virtio-vga-gl -display sdl,gl=core configuration and -serial tcp:127.0.0.1:18482,server=on,wait=off. Reconnect clipboard.ps1 in a second Windows PowerShell -STA. Use resolution, font 2/3, maximize/restore, help and PageUp/PageDown, echo {AETHER}, command recall and cursor editing, dir /disk/apps, cd /tmp, echo, md, touch/write/copy/type/ren/del as desired. Copy a selected output line to Windows; Ctrl+Shift+C / copyout and Get-Clipboard -Raw; Windows Set-Clipboard then guest Ctrl+V, confirm insertion and Enter remains explicit. Check copylog after completed AI report; confirm previous GPU/CPU inference remains available and old boot markers survive. GPU MoE needs actual askmoegpu launch and assigned PID; do not assume PID 6. No build, training, QEMU or tests run by author. No new test infrastructure.


## STAGE 09.0.1 — Composer 3.0 GOLD frontend performance hotfix

Baseline 752694b (Composer 3.0 GOLD). No visual redesign. Static source review only; the founder performs the manual build and runtime acceptance.

Damage is now a fixed 32-region collection, clipped to the framebuffer. Overlapping rectangles merge transitively; disjoint and edge-touching rectangles remain separate. On capacity exhaustion, the frame is conservatively invalidated in full and the overflow counter increases. The old and final cursor bounds (10x17) of each input batch are invalidated only when the cursor moves. Window movement, visibility, focus and z-order changes invalidate old/new painted bounds or changed intersections, including panel shadows. Ordinary terminal execution no longer requests a full frame: changed content is invalidated within the terminal, while command-line-only edits invalidate the input strip. File, Chat, Notifications and other native windows invalidate content only on relevant visible-state changes. Boot and explicit wallpaper changes still permit a full-frame redraw.

GUI IPC exposes per-surface visible bounds and revision stamps, so commits, focus transitions and release damage only affected old/new tiles. No syscall numbers, surface ownership or scheduling semantics changed. Rendering skips disjoint windows, chrome, widgets, file rows, terminal rows and glyphs; user-surface painting is called only for intersecting visible tiles. The terminal caches wrap offsets by output revision and column count, and selects clipped rows through binary search. File entries are refreshed on explicit navigation/mutation, opening the Files window and once per second for visible mutable mounts; no directory traversal before an ordinary terminal command.

System/Task Manager telemetry is sampled once per 100 PIT ticks outside drawing; memory, GPU capabilities and process snapshots are cached. Network is sampled once per 10 ticks. Completed chat and static notifications no longer cause periodic redraws. Busy chat animation may still update once per second; chat session liveness remains checked. Report parsing is limited to active/error phases and existing file-based report semantics remain. GOLD theme, desktop layout, wallpaper format, CLI commands and clipboard protocol are preserved.

New terminal command: renderstats. Reports cumulative batches, dirty regions, dirty pixels, full-screen redraws and overflow fallbacks, plus last region count, pixel count, elapsed render+present TSC ticks, maximum elapsed TSC ticks and elapsed PIT ticks. Values describe the previous completed render batch, not the command's own subsequently rendered output. TSC readings are raw guest counter ticks, not calibrated host milliseconds or GPU time; PIT is coarse (nominal 10 ms) and may undercount while interrupts are masked. No per-frame serial logging. Boot marker: AETHER COMPOSER 09.0.1 DIRTY REGION ENGINE ONLINE.

Remaining backend bottleneck: graphics::Display::present and GPU command transport are deliberately unchanged. Each dirty rectangle still performs a GOP copy and a synchronous GPU transfer/flush; GPU present holds an interrupt guard. Multiple small regions reduce pixel work but may incur multiple fence waits. A later backend stage should provide bounded asynchronous/batched scanout, explicit buffer lifetime and fence ownership, completion/error reporting, and bounded timeouts without long interrupt-disabled waits. GUI surface paint still holds its existing guard for actual intersecting surfaces. File preview, wallpaper decoding/loading and AI launch remain synchronous existing operations. No performance number or freeze elimination claim until manual validation.

Manual acceptance: boot existing VirGL configuration; verify the new boot marker and existing subsystem markers. Use renderstats before/after cursor motion, ordinary echo commands, scrolling, moving/minimizing/maximizing windows, opening Tasks/Chat/Notifications, and a wallpaper change. The full-screen counter should not increase from ordinary input or periodic static window refresh, unless damage overflow or true full-display coverage occurs. Verify restored old cursor/window pixels, user-surface release and both clipboard directions. Confirm prior KLAREN CPU/GPU commands and results. No builds, compilation, tests or QEMU run by the author; no new test infrastructure.


## STAGES 09.0.2 / 09.1 / 09.2 — coordinated backend foundation

Baseline: 46ac475 (09.0.1 accepted by founder). Existing applications and ELF ABI retained; no dependency additions. Source changes are not a claim of manual runtime acceptance.

### 09.0.2 — deferred VirtIO scanout

A bounded 32-rectangle pending queue merges overlaps, falls back to full-display damage on overflow, and snapshots dirty rows from the authoritative software framebuffer only when the GPU backing is available. The compositor performs its existing clipped GOP write and enqueues metadata without waiting on the VirtIO fence. The BSP idle service advances transfer and flush, up to eight ready state transitions per poll without spinning for completion. One descriptor pair is still shared with synchronous compute/resource commands. The backing buffer is immutable during transfer and flush; a synchronous GPU command drains an in-flight display command before reusing the control DMA. Fence/type/length validation remains; 200 PIT-tick deferred-command timeout quarantines the device, retaining its DMA. No separate scanout hardware queue, multiple in-flight descriptor chains, interrupt-driven completion, or native hardware GPU driver. Large dirty copies still briefly mask interrupts; synchronous compute can still stall. Scheduler gives pending display work an idle opportunity at quantum boundaries.

Commands: renderstats (now software render/GOP copy/enqueue time, NOT completed GPU display latency); presentstats (pending regions, phase 0 idle/1 transfer/2 flush ready/3 flush, transfer submissions, flush completions, coalesces, synchronous queue drains). Boot marker AETHER GPU ASYNC PRESENT QUEUE ONLINE; AETHER GPU COMPOSITOR SCANOUT PASS appears on actual first flush completion.

### 09.1 — optional NVMe and isolated persistent FAT32

AHCI boot volume stays read-only, now has a 64-sector read-through cache. Existing FAT16/FAT32 boot reads and primary GPT parser remain; indexed file reads retain one validated FAT chain prefix (65,536 clusters maximum, at most 8,192 new links per request). This is not arbitrary 4 GiB file support: maximum file offset depends on cluster size, sequential indexing, and FAT's 32-bit file length. Host must not change mounted images while QEMU runs.

Optional PCI class 01/08/02 NVMe: first controller, namespace 1, 512-byte logical sectors, no metadata/protection, one polled admin and one polled I/O queue (depth four; one command in flight), static DMA32 pages, bounded completion validation, FUA writes and flush. No MSI-X, queue parallelism, raw user DMA, arbitrary controller/namespace support, or hotplug. Failure leaves controller offline. Initialization may reset the selected NVMe controller; use only the disposable QEMU data device for initial acceptance.

tools/make_data_disk.py creates a new, empty raw image using exclusive create (never overwrites). The writable /data volume requires a protective MBR, matching CRC-valid primary/backup GPT headers and entry tables, one Basic Data partition named NULLXES DATA, the exact dedicated AETHERDATA FAT32 geometry, matching boot-sector backup and root label. Only this distinct NVMe volume is writable. No write path to /disk or the ESP. Root-only ASCII 8.3 regular files, nonempty 1..4096 bytes, 127 root slots (listing currently returns at most 16), bounded free-cluster search. Create, read, copy-on-write replacement and delete verify root ownership, chain termination and no cross-links before mutation. Mark both FATs dirty and flush; write new data, mirror FAT metadata, publish directory, then reclaim old chain and mark clean. Interrupted or failed mutation disables writes; dirty/mismatched media require offline inspection/recovery, not automatic repair. Not a journaled filesystem or a guarantee of crash-atomic sectors. No nested directories, LFN, timestamps, arbitrary FAT32 write mount, user-process writable /data FDs, persistent Settings integration, or write-back cache. Files GUI still has its original five mount buttons; terminal accesses /data.

Commands: storage, dir /data, persist NAME.EXT TEXT (create only), persistset NAME.EXT TEXT (create or replace), persistdel NAME.EXT (delete), type /data/NAME.EXT, write /data/NAME.EXT TEXT (create only), copy SOURCE /data/NAME.EXT (create only, up to 4096 bytes). Existing /tmp operations unchanged. Use a fresh disposable image, no real physical disk, and do not open it in a host filesystem while mounted in QEMU.

### 09.2 — sparse address spaces, high PMM, model-range mapping and topology

1 GiB user virtual window with the original low 2 MiB ELF/stack ABI preserved. Create root, PDPT, PD and initial PT only; allocate further PTs on demand by mapping requests and reclaim empty ones on unmap/detach/rollback. This is lazy page-table allocation, not page-fault demand paging. Existing 384-page shared loader arena still limits total PTs; allocation can fail cleanly before nominal VA capacity. Aggregate 256 MiB private resident quota per process (anonymous and file mappings combined), 32 MiB max per anonymous mmap/munmap request, existing shared object limits. PMM tracks conventional frames up to 16 GiB physical address; private and shared user frames prefer high RAM, kernel allocations prefer DMA32. Bootloader permanently constrains its default allocations to below 4 GiB for DMA and AP trampoline compatibility. Rebuild BOOTX64.EFI for high-memory acceptance. High-memory count is not actual installed RAM; reserved/address holes remain excluded.

New syscall 68 (APP only): rax=68, rdi=path pointer, rsi=path byte length 1..128, rdx=file byte offset, r10=length 1..65536. The existing security scope only permits read-only /disk/apps/ paths. Returns private user virtual address or negative errno in rax. Copies file range eagerly into zero-padded private pages and seals RO/NX, no writable alias; offset+length must fit file. Syscall 27 unmaps with returned page-aligned VA and original length. No demand paging, shared file page cache, writable file mapping, mmap directly from NVMe, or original 20.9B runtime integration. Existing KLAREN binaries remain compatible but do not invoke syscall 68 yet.

cpuinfo reports validated MADT enabled IDs, online-capable-only count, BSP ID, IOAPIC descriptor count and actual compute CPUs/jobs. General user scheduler remains BSP-only; one isolated AP compute worker, PIC/PIT routing, per-core GDT/TSS/IDT for AP compute already present. Full SMP Ring 3, per-CPU scheduler/current-task/xstate/TSS, concurrent syscall ownership, process migration/reaping synchronization, IPI shootdowns for private roots, IOAPIC routing and additional AP startup are not delivered. Do not mark 09.2 full SMP complete.

Manual acceptance: first compile and boot kernel/loader at the established 2 GiB / 2 CPU QEMU configuration, with optional dedicated data image attached as NVMe. Verify prior boot/runtime markers, presentstats over cursor/window activity, GPU/AI regressions, storage, create/read/update/delete and persistence across clean QEMU stop/restart. Then use 6 GiB QEMU if host has sufficient free RAM, verify mem high-frame counters and existing Ring3/ELF isolation/reaping markers. Actual syscall 68 application adoption and full SMP are follow-up work. No builds, QEMU, compilation, tests or test infrastructure were executed/created by the author.
