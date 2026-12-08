#![no_std]
#![no_main]

mod acpi;
mod boot_protocol;
mod elf;
mod graphics;
mod handoff;
mod kernel_loader;
mod memory;
mod paging;
mod screen;
mod transition;

use boot_protocol::{
    AetherBootInfo, CAP_GOP, PIXEL_BGR, PIXEL_BITMASK, PIXEL_BLT_ONLY, PIXEL_RGB, VALID_DISPLAY_MODE,
    VALID_FRAMEBUFFER, VALID_PRELIMINARY_MEMORY_MAP,
};
use core::fmt::Write;
use memory::DiscoveryError;
use uefi::proto::console::text::Key;
use uefi::{ResultExt, Status, boot, char16, entry, helpers, system};

#[entry]
fn main() -> Status {
    if let Err(error) = helpers::init() {
        return error.status();
    }

    // Declare the buffer owner before BootInfo so the numeric address remains
    // valid throughout BootInfo's lifetime, including early returns.
    let snapshot;
    let mut boot_info = AetherBootInfo::new();
    let mut preparation = kernel_loader::Preparation::run();
    let graphics = graphics::discover(&mut boot_info, screen::render);
    snapshot = handoff::MemoryMap::capture();
    let discovery = match &snapshot {
        Ok(map) => {
            map.publish_preliminary(&mut boot_info);
            if let Err(reason)=acpi::discover(map,&mut boot_info){
                for &byte in b"AETHER LOADER ACPI UNAVAILABLE: ".iter().chain(reason.as_bytes()).chain(b"\n"){
                    unsafe{core::arch::asm!("out 0xe9, al",in("al")byte,options(nomem,nostack,preserves_flags));}
                }
            }
            memory::summarize(map)
        }
        Err(error) => Err(DiscoveryError::Firmware(error.status())),
    };
    if matches!(&graphics, Ok(true)) {
        preparation.report_to_serial();
    } else if text_fallback(&discovery, &boot_info, &graphics, &preparation).is_err() {
        return Status::DEVICE_ERROR;
    }

    let input = system::with_stdin(|console| -> uefi::Result {
        let events = [console.wait_for_key_event()?];
        let enter = Some(Key::Printable(char16!('\r')));

        loop {
            boot::wait_for_event(&events).discard_errdata()?;
            if console.read_key()? == enter {
                return Ok(());
            }
        }
    });

    if input.is_ok() {
        if let Some(kernel) = preparation.kernel.take() {
            // Free the obsolete preliminary map before preparing the final
            // snapshot. The final BootInfo replaces its address and flag.
            drop(snapshot);
            return match handoff::start(kernel, boot_info) {
                Err(error) => {
                    handoff::report_pre_exit_failure(error.status());
                    error.status()
                }
                Ok(never) => match never {},
            };
        }
    }

    match input {
        Ok(()) => match discovery {
            Ok(_) => Status::SUCCESS,
            Err(DiscoveryError::Firmware(status)) => status,
            Err(DiscoveryError::EmptyRegion | DiscoveryError::Overflow) => Status::COMPROMISED_DATA,
        },
        Err(error) => error.status(),
    }
}

fn text_fallback(
    discovery: &Result<memory::BootInfo, DiscoveryError>,
    boot_info: &AetherBootInfo,
    graphics: &uefi::Result<bool>,
    preparation: &kernel_loader::Preparation,
) -> core::fmt::Result {
    system::with_stdout(|console| {
        writeln!(
            console,
            concat!(
                "NULLXES AETHER BOOTLOADER v{}\n",
                "UEFI INITIALIZED\n",
                "BOOT ENVIRONMENT READY"
            ),
            env!("CARGO_PKG_VERSION")
        )?;
        writeln!(console, "\nAETHER MEMORY DISCOVERY")?;
        if boot_info.validity & VALID_PRELIMINARY_MEMORY_MAP != 0 {
            writeln!(console, "MEMORY MAP: PRELIMINARY")?;
            writeln!(
                console,
                "DESCRIPTOR STRIDE: {} BYTES / VERSION: {}",
                boot_info.memory_descriptor_stride, boot_info.memory_descriptor_version
            )?;
        }
        match discovery {
            Ok(info) => {
                writeln!(console, "MEMORY DESCRIPTORS: {}", info.descriptor_count)?;
                writeln!(
                    console,
                    "CONVENTIONAL RAM: {} MiB",
                    info.conventional_bytes / (1024 * 1024)
                )?;
                writeln!(console, "RESERVED REGIONS: {}", info.reserved_regions)?;
                writeln!(console, "RUNTIME REGIONS: {}", info.runtime_regions)?;
                writeln!(
                    console,
                    "BOOT SERVICES REGIONS: {}",
                    info.boot_services_regions
                )?;
                writeln!(console, "\nMEMORY DISCOVERY COMPLETE")?;
            }
            Err(DiscoveryError::Firmware(status)) => {
                writeln!(console, "MEMORY DISCOVERY FAILED: {status:?}")?;
            }
            Err(DiscoveryError::EmptyRegion) => {
                writeln!(console, "MEMORY DISCOVERY FAILED: ZERO-PAGE DESCRIPTOR")?;
            }
            Err(DiscoveryError::Overflow) => {
                writeln!(console, "MEMORY DISCOVERY FAILED: ARITHMETIC OVERFLOW")?;
            }
        }
        writeln!(console, "\nAETHER GRAPHICS DISCOVERY")?;
        let gop_status = if boot_info.capabilities & CAP_GOP != 0 {
            "AVAILABLE"
        } else {
            "UNAVAILABLE"
        };
        writeln!(console, "GOP STATUS: {gop_status}")?;
        if boot_info.validity & VALID_DISPLAY_MODE != 0 {
            let pixel_format = match boot_info.framebuffer_pixel_format {
                PIXEL_RGB => "RGB",
                PIXEL_BGR => "BGR",
                PIXEL_BITMASK => "BITMASK",
                PIXEL_BLT_ONLY => "PIXEL BLT ONLY",
                _ => "UNKNOWN",
            };
            writeln!(
                console,
                "RESOLUTION: {} x {}",
                boot_info.framebuffer_width, boot_info.framebuffer_height
            )?;
            writeln!(console, "PIXEL FORMAT: {pixel_format}")?;
        } else {
            writeln!(console, "RESOLUTION: UNAVAILABLE")?;
            writeln!(console, "PIXEL FORMAT: UNAVAILABLE")?;
        }
        if boot_info.validity & VALID_FRAMEBUFFER != 0 {
            let size = boot_info.framebuffer_size;
            if size >= 1024 {
                let fraction = (size % 1024) * 100 / 1024;
                writeln!(
                    console,
                    "FRAMEBUFFER SIZE: {}.{fraction:02} KiB",
                    size / 1024
                )?;
            } else {
                writeln!(console, "FRAMEBUFFER SIZE: {size} bytes")?;
            }
        } else {
            writeln!(console, "FRAMEBUFFER SIZE: UNAVAILABLE")?;
        }
        if let Err(error) = graphics {
            writeln!(console, "GOP DETAIL: {:?}", error.status())?;
        } else {
            writeln!(console, "GOP DETAIL: SPLASH RENDERING UNAVAILABLE")?;
        }
        preparation.report(console)?;
        writeln!(console, "\nBOOT PROTOCOL VERSION: {}", boot_info.protocol_version)?;
        writeln!(console, "BOOT PROTOCOL FOUNDATION READY")?;
        if preparation.kernel.is_some() {
            writeln!(console, "PRESS ENTER TO START AETHER KERNEL")
        } else {
            writeln!(console, "PRESS ENTER TO RETURN TO UEFI")
        }
    })
}
