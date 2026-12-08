#![no_std]
#![no_main]

use core::fmt::Write;
use uefi::{Status, entry, helpers, system};

#[entry]
fn main() -> Status {
    if let Err(error) = helpers::init() {
        return error.status();
    }

    let output = system::with_stdout(|console| {
        writeln!(
            console,
            "NULLXES AETHER BOOTLOADER v{}\nUEFI INITIALIZED\nBOOT ENVIRONMENT READY",
            env!("CARGO_PKG_VERSION")
        )
    });

    match output {
        Ok(()) => Status::SUCCESS,
        Err(_) => Status::DEVICE_ERROR,
    }
}
