#![no_std]
#![no_main]

mod memory;

use core::fmt::Write;
use memory::DiscoveryError;
use uefi::proto::console::text::Key;
use uefi::{ResultExt, Status, boot, char16, entry, helpers, system};

#[entry]
fn main() -> Status {
    if let Err(error) = helpers::init() {
        return error.status();
    }

    let output = system::with_stdout(|console| {
        writeln!(
            console,
            concat!(
                "NULLXES AETHER BOOTLOADER v{}\n",
                "UEFI INITIALIZED\n",
                "BOOT ENVIRONMENT READY"
            ),
            env!("CARGO_PKG_VERSION")
        )
    });

    if output.is_err() {
        return Status::DEVICE_ERROR;
    }

    let discovery = memory::discover();
    let output = system::with_stdout(|console| {
        writeln!(console, "\nAETHER MEMORY DISCOVERY")?;
        match &discovery {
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
        writeln!(console, "PRESS ENTER TO RETURN TO UEFI")
    });

    if output.is_err() {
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

    match input {
        Ok(()) => match discovery {
            Ok(_) => Status::SUCCESS,
            Err(DiscoveryError::Firmware(status)) => status,
            Err(DiscoveryError::EmptyRegion | DiscoveryError::Overflow) => Status::COMPROMISED_DATA,
        },
        Err(error) => error.status(),
    }
}
