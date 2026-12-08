#![no_std]
#![no_main]

use core::fmt::Write;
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
                "BOOT ENVIRONMENT READY\n",
                "PRESS ENTER TO RETURN TO UEFI"
            ),
            env!("CARGO_PKG_VERSION")
        )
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
        Ok(()) => Status::SUCCESS,
        Err(error) => error.status(),
    }
}
