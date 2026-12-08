//! ÆTHER syscall ABI v1, INT 0x80, base calls shared by bootstrap and runtime.
//! RAX = number/result; RDI, RSI, RDX, R10, R8, R9 = arguments.
//! Negative results are errno. Scheduled calls 5..14 are routed by scheduler.
use crate::{debug, user, memory::vmm};
pub(crate) const ABI_VERSION: u64 = 1;
const ENOSYS: i64 = -38;
const EFAULT: i64 = -14;
const EINVAL: i64 = -22;
const MAX_WRITE: u64 = 256;

pub(crate) enum Outcome { Return(u64), Exit(u32) }
fn result(n: i64) -> Outcome { Outcome::Return(n as u64) }

pub(crate) fn dispatch(number: u64, args: [u64; 6]) -> Outcome {
    match number {
        0 => Outcome::Return(ABI_VERSION),
        1 => {
            // Copy into a kernel-owned bounded buffer before using the bytes.
            let (address, length) = (args[0], args[1]);
            if length > MAX_WRITE { return result(EINVAL); }
            if length == 0 { return result(0); }
            if !vmm::user_access(address, length, false) { return result(EFAULT); }
            let mut bytes = [0u8; MAX_WRITE as usize];
            unsafe { core::ptr::copy_nonoverlapping(address as *const u8, bytes.as_mut_ptr(), length as usize); }
            debug::write(&bytes[..length as usize]);
            Outcome::Return(length)
        }
        2 => {
            if args[0] > u32::MAX as u64 { return result(EINVAL); }
            Outcome::Exit(args[0] as u32)
        }
        3 => {
            // Return the fixed ABI user virtual region base.
            Outcome::Return(user::USER_BASE)
        }
        4 => {
            // Write the little-endian ABI version into a user-owned RW page.
            if !vmm::user_access(args[0], 8, true) { return result(EFAULT); }
            unsafe { core::ptr::copy_nonoverlapping(ABI_VERSION.to_le_bytes().as_ptr(), args[0] as *mut u8, 8); }
            Outcome::Return(0)
        }
        _ => result(ENOSYS),
    }
}
