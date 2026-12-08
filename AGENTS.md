# NULLXES AETHER OS — CODEX INSTRUCTIONS

Developer: NULLXES GROUP
Edition: GOLD
Founder-controlled development policy.

## ABSOLUTE RULES

1. Work exclusively on branch main.
2. NEVER create additional branches.
3. NEVER create pull requests.
4. NEVER switch branches.
5. NEVER run cargo build, cargo run, cargo check,
   cargo test, rustc, or other compilation commands.
6. NEVER launch QEMU or virtual machines.
7. NEVER create unit tests, integration tests,
   test cases, test suites or test infrastructure.
8. NEVER automatically execute build scripts.
9. NEVER configure automatic CI builds or tests.
10. All compilation, execution and runtime
    verification is performed manually by the founder.
11. Do not claim code is compiled or verified.
12. Do not force-push or rewrite Git history.
13. Do not commit or push unless explicitly requested.
14. Do not modify unrelated files.
15. Explain significant architectural decisions.

## PROJECT

Name: NULLXES AETHER OS
Developer: NULLXES GROUP
Primary language: Rust
Architecture: x86_64
Firmware: UEFI
Environment: Windows 11, QEMU, OVMF

## DESIGN

Independent operating system.
Not a Linux distribution.
Not a Windows customization.
No Electron-based operating system.

Rust-first kernel and bootloader.
Modular hardware drivers.
Native memory management.
Native networking stack.
Future WireGuard-compatible VPN.
Future GPU-accelerated compositor.

UI: black, graphite and restrained gold.
Visual identity: KAIRA X-SERIES.
Wallpaper assets supplied by the founder.

## DEVELOPMENT WORKFLOW

1. Inspect relevant existing source files.
2. Explain the intended implementation.
3. Write the requested source code.
4. Do not compile or execute it.
5. Report changed files and potential issues.
6. Provide manual build instructions.
7. Wait for founder feedback.

## CURRENT OBJECTIVE

STAGE 02 — UEFI BOOTLOADER

Create a minimal Rust UEFI boot application.

Target: x86_64-unknown-uefi

Expected output:
NULLXES AETHER BOOTLOADER v0.1.0
UEFI INITIALIZED
BOOT ENVIRONMENT READY

Do not implement the kernel yet.
Do not create test cases.
Do not run builds.
