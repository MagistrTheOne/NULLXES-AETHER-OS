# Composer 3.0 GOLD — backend integration handoff

For the founder and backend developer. Source baseline: main at e9f8e9f plus the accompanying Composer changes. All seven requests remain tracked. The following signatures describe proposed trusted Rust interfaces. They reserve no syscall numbers and make no changes to BootInfo. For any future Ring 3 client, use process-scoped handles, bounded usercopy and an explicit fixed-width wire layout.

## BE-01 · System memory · HIGH

`fn frame_usage() -> Result<FrameUsage, QueryError>`. Input is empty. Output is a copied snapshot taken under the PMM lock. The current frontend adapter reads managed, free and excluded frames under that lock. Used managed frames equal managed minus free. Excluded frames cover the allocator's bounded physical address window including holes. Installed RAM remains unknown. Reject inconsistent counters before calculating a percentage. Permission is read-only aggregate telemetry. Affected files: kernel/src/memory/mod.rs and kernel/src/compositor/desktop.rs.

## BE-02 · System capabilities · HIGH

`fn system_state() -> Result<SystemState, QueryError>`. Input is empty. Return independent copied states for default-deny policy, Ring 3, VFS and GUI IPC. Each owner publishes its state after initialization and on degradation. Kernel startup currently initializes policy, I/O and GUI IPC before Composer. Desktop may report those established startup facts. Ring 3 process rows come from the scheduler. No general live health feed exists. Allow aggregate status reads; exclude policy internals and process rights. Return Unknown for unpublished state. Affected files: kernel/src/security.rs, main.rs, io.rs, gui.rs, scheduler.rs and compositor/desktop.rs.

## BE-03 · System graphics · NORMAL

`fn graphics_status() -> Result<GraphicsStatus, QueryError>`. Input is empty. Copy primary and optional secondary scanout plus verified compute backend. GOP presents the base surface, VirtIO GPU 2D may mirror it and compute_verified records verified VirGL compute. Device owners invalidate their data on device loss. A read grants no GPU context or command submission right. Return Unavailable for missing devices. Future Vulkan or native hardware implementation may add identifiers after negotiation. Neither is required by Composer. Affected files: kernel/src/graphics.rs, gpu.rs and compositor/desktop.rs.

## BE-04 · Files metadata · NORMAL

`fn modified_at(caller: Principal, path: &[u8]) -> Result<Option<UtcSeconds>, QueryError>`. Borrow a bounded VFS path for one call. Copy the signed UTC seconds value; bind it to the same entry generation as the directory listing when adding timestamps. Apply traversal and metadata permissions. Return Denied, Missing or Io separately; Ok(None) displays an em dash. Existing desktop entries supply name, type and size. No timestamp provider or on-disk format migration is assumed. Affected files: kernel/src/io.rs, diskfs.rs and compositor.rs.

## BE-05 · Network popup · NORMAL

`fn network_status() -> Result<NetworkStatus, QueryError>`. No input and no network traffic initiated by reads. Copy cached Ethernet link, current DHCP lease/address, gateway ARP evidence, DNS probe result and optional measured RTT with endpoint and observation tick. On link loss invalidate observations; distinguish unknown, pending, failure and stale data. Permit aggregate reads. Probes need separate authorization, endpoint policy and rate limits. Current lease admits one validated IPv4 configuration. DNS refers to the diagnostic A query. RTT is N/A until a matching request/reply is timed. KLAREN runs locally. Affected files: kernel/src/net.rs, netstack.rs and compositor.rs.

## BE-06 · KLAREN graphical chat · NORMAL

`fn session_state(caller: Principal, session: SessionId, turn: u64) -> Result<SessionSnapshot, QueryError>`. Borrow no process memory. Copy the state of a caller-owned local session and requested turn. Offline, Ready, Loading model, Processing, Generating, Completed and Error select decorative animation. States carry no throughput or utilization estimate. Owner must retire handles on exit and reject stale turns, wrong owners and missing sessions. The trusted desktop currently launches through spawn_ai_session_v4, submits through send_ai_session, checks the live PID and reads the bounded per-PID report, matching its turn before accepting output. A typed phase feed would distinguish actual model-load start from first-request startup and avoid report truncation. No microphone or network permission needed. Affected files: apps/klaren4.rs, kernel/src/process.rs, io.rs and compositor/desktop.rs.

## BE-07 · System release · NORMAL

`fn kernel_release() -> &'static str`. No input. Return public, immutable kernel package version with image lifetime. Composer uses the compile-time Cargo package version. If marketing names or build identifiers become necessary they require an assigned release value. No runtime I/O or failure path. Do not expose build-machine paths. Affected files: kernel/Cargo.toml and kernel/src/compositor/desktop.rs.

## Proposed Rust value types

```rust
pub struct Principal(u64); // constructed by the trusted caller context
pub struct SessionId(u64); // opaque, generation-checked by the session owner
pub struct UtcSeconds(pub i64);
pub enum QueryError { Unavailable, Denied, Missing, Io, Stale, Inconsistent }
pub struct FrameUsage {
    pub frame_bytes: u64, pub managed: u64, pub free: u64,
    pub excluded_in_allocator_window: Option<u64>,
}
pub enum State { Unknown, Starting, Ready, Degraded, Offline }
pub struct SystemState { pub policy: State, pub ring3: State, pub vfs: State, pub gui_ipc: State }
#[non_exhaustive]
pub enum Scanout { Gop, Virtio2d }
#[non_exhaustive]
pub enum Compute { Virgl }
pub struct GraphicsStatus { pub primary: Scanout, pub secondary: Option<Scanout>, pub compute: Option<Compute> }
pub enum Probe { Unknown, Pending, Confirmed, Failed, Stale }
pub struct Rtt { pub endpoint: [u8; 4], pub micros: u64, pub observed_tick: u64 }
pub struct NetworkStatus {
    pub link: State, pub dhcp: State, pub ipv4: Option<[u8;4]>,
    pub gateway: Probe, pub dns: Probe, pub rtt: Option<Rtt>,
}
pub enum Phase { Offline, Ready, LoadingModel, Processing, Generating, Completed, Error }
pub struct SessionSnapshot { pub id: SessionId, pub turn: u64, pub phase: Phase }
```

## Founder integration notes

F1–F4 open System, Files, Terminal and Network. F5–F8 open Settings, Task Manager, KLAREN and Notifications. Settings apply to this desktop session. KLAREN accepts up to 88 input bytes per turn; Enter submits to the local V4 runtime. Ready indicates that the executable is present. Loading covers startup of the first accepted request. Activity bars are decorative. Process rows show scheduler ticks. Wallpaper defaults to a selectable solid fill. Settings can load a founder-supplied /disk/DESKTOP.RGB, exactly 320 × 180 pixels of top-down, tightly packed RGB24 without a header. Sampling uses centered cover and dirty rectangles. No image is bundled. Load errors appear in Notifications. The current bitmap renderer has limited glyph coverage and uses integer scaling.

The existing dirty-rectangle renderer already integrates GOP and VirtIO. embedded-graphics 0.8 is a viable no_std, allocation-free candidate for a future DrawTarget adapter. This revision reuses the native widgets and adds no crate. [Library documentation](https://docs.rs/embedded-graphics/0.8.2/embedded_graphics/)

Manual kernel build from PowerShell 5.1 using the repository's kernel target configuration:

```powershell
Set-Location -LiteralPath 'D:\NULLXES\NULLXES AETHER-OS\kernel'
cargo build --release
```

Use the existing project staging procedure and retain the runtime data disk containing the KLAREN executable and model. Founder approval and manual runtime verification are pending.
