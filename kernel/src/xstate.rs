//! Eager x87/SSE/optional AVX ownership per scheduler slot.
//! Kernel target x86_64-unknown-none stays soft-float, no red zone.
//! No XSAVEOPT/compacted layout, AVX512, AMX, or lazy switching.
use core::{arch::asm,ptr,sync::atomic::{AtomicU64,Ordering}};
use crate::{cpu::instructions::{cpuid,read_cr0,read_cr4,read_rflags},debug,scheduler};
const BYTES:usize=4096;
#[repr(C,align(64))]
struct Area([u8;BYTES]);
static mut SLOTS:[Area;scheduler::MAX]=[const{Area([0;BYTES])};scheduler::MAX];
static FEATURES:AtomicU64=AtomicU64::new(0);
static MASK:AtomicU64=AtomicU64::new(0);
fn area(id:usize)->*mut u8{
    assert!(id<scheduler::MAX);
    unsafe{ptr::addr_of_mut!(SLOTS[id].0).cast::<u8>()}
}
pub(crate) fn features()->u64{FEATURES.load(Ordering::Relaxed)}
pub(crate) fn initialize()->Result<(),&'static str>{
    if read_rflags()&0x200!=0{return Err("xstate IF set");}
    let c=cpuid(1,0);
    if c.edx&((1<<0)|(1<<24)|(1<<25)|(1<<26))!=((1<<0)|(1<<24)|(1<<25)|(1<<26)){
        return Err("x87 FXSR SSE2 required");
    }
    let mut cr0=unsafe{read_cr0()};cr0=(cr0&!((1<<2)|(1<<3)))|(1<<1)|(1<<5);
    let mut cr4=unsafe{read_cr4()};cr4|=(1<<9)|(1<<10);
    let xsave=cpuid(0,0).eax>=0x0d&&c.ecx&(1<<26)!=0;
    if xsave{cr4|=1<<18;}else{cr4&=!(1<<18);}
    unsafe{
        asm!("mov cr0, {}",in(reg)cr0,options(nostack,preserves_flags));
        asm!("mov cr4, {}",in(reg)cr4,options(nostack,preserves_flags));
    }
    let mut flags=3;
    if xsave{
        let available=cpuid(0x0d,0);
        if available.eax&3!=3{return Err("XSAVE legacy components unavailable");}
        let mut mask=3u32;
        if c.ecx&(1<<28)!=0&&available.eax&4!=0{mask|=4;flags|=4;}
        unsafe{asm!("xsetbv",in("ecx")0u32,in("eax")mask,in("edx")0u32,options(nostack));}
        let size=cpuid(0x0d,0).ebx as usize;
        if !(576..=BYTES).contains(&size){return Err("XSAVE area too large");}
        MASK.store(u64::from(mask),Ordering::Relaxed);
        debug::write(b"AETHER XSAVE CONTEXT ENGINE ONLINE\n");
    }else{
        debug::write(b"AETHER FXSAVE CONTEXT ENGINE ONLINE\n");
    }
    FEATURES.store(flags,Ordering::Relaxed);
    for id in 0..scheduler::MAX{reset(id);}
    enter(0);
    debug::write(b"AETHER X87 SSE2 ENABLED\n");
    if flags&4!=0{debug::write(b"AETHER AVX ENABLED\n");}
    else{debug::write(b"AETHER AVX NOT SUPPORTED\n");}
    Ok(())
}
/// Only inactive slots, or initial boot before scheduler start. Zeroing
/// includes the entire XSAVE header, and produces architectural init state.
pub(crate) fn reset(id:usize){
    assert!(read_rflags()&0x200==0);
    let p=area(id);
    unsafe{
        ptr::write_bytes(p,0,BYTES);
        p.cast::<u16>().write(0x037f); // x87 control word
        p.add(24).cast::<u32>().write(0x1f80); // MXCSR
    }
}
fn save(id:usize){
    let p=area(id);let mask=MASK.load(Ordering::Relaxed);
    unsafe{
        if mask==0{asm!("fxsave64 [{}]",in(reg)p,options(nostack));}
        else{asm!("xsave64 [{}]",in(reg)p,in("eax")mask as u32,in("edx")(mask>>32)as u32,options(nostack));}
    }
}
pub(crate) fn enter(id:usize){
    assert!(read_rflags()&0x200==0);
    let p=area(id);let mask=MASK.load(Ordering::Relaxed);
    unsafe{
        if mask==0{asm!("fxrstor64 [{}]",in(reg)p,options(nostack));}
        else{asm!("xrstor64 [{}]",in(reg)p,in("eax")mask as u32,in("edx")(mask>>32)as u32,options(nostack));}
    }
}
pub(crate) fn switch(old:usize,next:usize){
    assert!(features()!=0&&read_rflags()&0x200==0);
    save(old);enter(next);
}
