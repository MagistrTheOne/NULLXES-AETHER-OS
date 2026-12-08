//! Scoped user memory access on the BSP. Never schedule with AC set.
use core::{arch::asm,ptr,sync::atomic::{AtomicBool,Ordering}};
static ENABLED:AtomicBool=AtomicBool::new(false);
pub(crate) fn enable(){
    let _irq=crate::scheduler::IrqGuard::new();
    if crate::cpu::instructions::cpuid(0,0).eax<7||crate::cpu::instructions::cpuid(7,0).ebx&(1<<20)==0{
        crate::debug::write(b"AETHER SMAP NOT SUPPORTED\n");return;
    }
    unsafe{
        asm!("clac",options(nostack));
        let cr4=crate::cpu::instructions::read_cr4()|(1<<21);
        asm!("mov cr4, {}",in(reg)cr4,options(nostack,preserves_flags));
    }
    ENABLED.store(true,Ordering::Relaxed);
    crate::debug::write(b"AETHER SMAP ENABLED\n");
}
struct Access(bool);
impl Access{
    fn new()->Self{
        assert!(crate::cpu::instructions::read_rflags()&0x40200==0);
        let enabled=ENABLED.load(Ordering::Relaxed);
        if enabled{unsafe{asm!("stac",options(nostack));}}
        Self(enabled)
    }
}
impl Drop for Access{
    fn drop(&mut self){if self.0{unsafe{asm!("clac",options(nostack));}}}
}
/// Caller guarantees disjoint mapped buffers, checks user range and keeps IF=0.
pub(crate) unsafe fn copy_raw(src:*const u8,dst:*mut u8,len:usize){
    let _access=Access::new();
    unsafe{ptr::copy_nonoverlapping(src,dst,len);}
}
/// Only a freshly installed writable private page; caller owns its mapping.
pub(crate) unsafe fn zero_raw(dst:*mut u8,len:usize){
    let _access=Access::new();
    unsafe{ptr::write_bytes(dst,0,len);}
}
pub(crate) fn read(address:u64,out:&mut[u8])->bool{
    if !crate::memory::vmm::user_access(address,out.len()as u64,false){return false;}
    if !out.is_empty(){unsafe{copy_raw(address as *const u8,out.as_mut_ptr(),out.len());}}true
}
pub(crate) fn write(address:u64,src:&[u8])->bool{
    if !crate::memory::vmm::user_access(address,src.len()as u64,true){return false;}
    if !src.is_empty(){unsafe{copy_raw(src.as_ptr(),address as *mut u8,src.len());}}true
}
