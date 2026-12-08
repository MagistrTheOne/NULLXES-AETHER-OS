//! SMP foundation only: report CPU topology and provide an IRQ-safe spinlock.
//! Do not start APs until firmware topology, per-CPU interrupt stacks,
//! scheduler, page-table synchronization and TLB shootdown are ready.
use core::{arch::asm,sync::atomic::{AtomicBool,Ordering}};
use crate::{cpu::instructions::cpuid,debug,scheduler::IrqGuard};

pub(crate) struct Lock(AtomicBool);
pub(crate) struct Guard<'a>{lock:&'a Lock,_irq:IrqGuard}
impl Lock{
    pub(crate) const fn new()->Self{Self(AtomicBool::new(false))}
    pub(crate) fn lock(&self)->Guard<'_>{
        let irq=IrqGuard::new();
        loop{
            if self.0.compare_exchange_weak(false,true,Ordering::Acquire,Ordering::Relaxed).is_ok(){return Guard{lock:self,_irq:irq};}
            while self.0.load(Ordering::Relaxed){core::hint::spin_loop();}
        }
    }
}
impl Drop for Guard<'_>{fn drop(&mut self){self.lock.0.store(false,Ordering::Release);}}
fn number(prefix:&[u8],mut n:u64){
    let mut b=[0u8;20];let mut i=b.len();loop{i-=1;b[i]=b'0'+(n%10)as u8;n/=10;if n==0{break;}}
    debug::write(prefix);debug::write(&b[i..]);debug::write(b"\n");
}
pub(crate) fn initialize(){
    let max=cpuid(0,0).eax;let basic=cpuid(1,0);
    let mut logical=if basic.edx&(1<<28)!=0{((basic.ebx>>16)&255).max(1)}else{1};
    let mut apic_id=basic.ebx>>24;
    let mut smt=1;
    let leaf=if max>=0x1f&&cpuid(0x1f,0).ebx&0xffff!=0{0x1f}
        else if max>=0xb&&cpuid(0xb,0).ebx&0xffff!=0{0xb}else{0};
    if leaf!=0{
        for sub in 0..8{
            let t=cpuid(leaf,sub);let count=t.ebx&0xffff;let kind=(t.ecx>>8)&255;
            if count==0||kind==0{break;}
            apic_id=t.edx;logical=count;
            if kind==1{smt=count;}
        }
    }
    number(b"AETHER CPU LOGICAL PER PACKAGE: ",u64::from(logical));
    number(b"AETHER CPU SMT WIDTH: ",u64::from(smt));
    number(b"AETHER BSP APIC ID: ",u64::from(apic_id));
    if basic.edx&(1<<9)!=0&&basic.edx&(1<<5)!=0{
        let lo:u32;let hi:u32;
        unsafe{asm!("rdmsr",in("ecx")0x1bu32,out("eax")lo,out("edx")hi,options(nostack,nomem,preserves_flags));}
        let value=u64::from(lo)|(u64::from(hi)<<32);
        debug::write(if value&(1<<11)!=0{b"AETHER LOCAL APIC PRESENT ENABLED\n"}else{b"AETHER LOCAL APIC PRESENT DISABLED\n"});
    }else{debug::write(b"AETHER LOCAL APIC UNAVAILABLE\n");}
    debug::write(b"AETHER SMP FOUNDATION ONLINE BSP ONLY\n");
}
