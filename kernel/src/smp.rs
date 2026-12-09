//! SMP foundation only: report CPU topology and provide an IRQ-safe spinlock.
//! Topology discovery precedes the isolated AP runtime. General scheduling
//! remains BSP-only until page-table and scheduler synchronization are ready.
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
pub(crate) fn initialize(info:&crate::boot::protocol::AetherBootInfo,mapper:&mut crate::memory::vmm::Mapper){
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
    match discover(info,mapper,apic_id){
        Ok(())=>debug::write(b"AETHER APIC TOPOLOGY FOUNDATION ONLINE\n"),
        Err(e)=>{debug::write(b"AETHER ACPI APIC UNAVAILABLE: ");debug::write(e.as_bytes());debug::write(b"\n");}
    }
    debug::write(b"AETHER SMP TOPOLOGY DISCOVERY COMPLETE\n");
}


#[derive(Clone,Copy)]
pub(crate) struct Topology{pub enabled:u32,pub capable:u32,pub bsp:u32,pub ids:[u32;64],pub count:usize,pub ioapics:u32}
struct Snapshot(core::cell::UnsafeCell<Topology>);unsafe impl Sync for Snapshot{}
static TOPOLOGY:Snapshot=Snapshot(core::cell::UnsafeCell::new(Topology{enabled:0,capable:0,bsp:0,ids:[0;64],count:0,ioapics:0}));
pub(crate) fn topology()->Topology{let _g=IrqGuard::new();unsafe{*TOPOLOGY.0.get()}}
const LAPIC_WINDOW:u64=0x5300_0000;
fn rdmsr(index:u32)->u64{
    let lo:u32;let hi:u32;
    unsafe{asm!("rdmsr",in("ecx")index,out("eax")lo,out("edx")hi,options(nostack,nomem,preserves_flags));}
    u64::from(lo)|(u64::from(hi)<<32)
}
fn discover(info:&crate::boot::protocol::AetherBootInfo,mapper:&mut crate::memory::vmm::Mapper,bsp:u32)->Result<(),&'static str>{
    use crate::boot::protocol::{VALID_ACPI_TOPOLOGY,VALID_AP_BOOTSTRAP};
    if info.validity&VALID_ACPI_TOPOLOGY==0{return Err("no validated MADT");}
    let cpus=&info.acpi_cpus[..info.acpi_cpu_count as usize];
    let io=&info.acpi_ioapics[..info.acpi_ioapic_count as usize];
    let isos=&info.acpi_isos[..info.acpi_iso_count as usize];
    if !cpus.iter().any(|r|r[0]==bsp&&r[2]&1!=0){return Err("BSP absent from enabled MADT CPUs");}
    for (i,r) in cpus.iter().enumerate(){
        if r[2]&3==0||cpus[..i].iter().any(|other|other[0]==r[0]){return Err("invalid CPU snapshot");}
    }
    for (i,r) in io.iter().enumerate(){
        if r[1]==0||r[1]&4095!=0||io[..i].iter().any(|other|other[0]==r[0]||other[1]==r[1]||other[2]==r[2]){return Err("invalid IOAPIC snapshot");}
    }
    for (i,r) in isos.iter().enumerate(){
        if r[0]>=16||r[2]&!15!=0||r[2]&3==2||(r[2]>>2)&3==2||isos[..i].iter().any(|other|other[0]==r[0]){
            return Err("invalid interrupt override snapshot");
        }
    }
    debug::write(b"AETHER ACPI RSDP ROOT MADT VALIDATED\n");
    let enabled=cpus.iter().filter(|r|r[2]&1!=0).count();
    number(b"AETHER MADT ENABLED CPUS: ",enabled as u64);
    number(b"AETHER MADT ONLINE CAPABLE ONLY CPUS: ",cpus.iter().filter(|r|r[2]&3==2).count()as u64);
    number(b"AETHER MADT IOAPICS: ",io.len()as u64);
    number(b"AETHER MADT ISA OVERRIDES: ",isos.len()as u64);
    for r in cpus{number(b"AETHER MADT CPU APIC ID: ",u64::from(r[0]));}
    for r in io{number(b"AETHER MADT IOAPIC GSI BASE: ",u64::from(r[2]));}
    // Preserve the PIC/PIT path: this stage neither switches routing nor
    // enables a local APIC timer or sends an IPI.
    let mut isa=[0u32;16];
    for (i,gsi) in isa.iter_mut().enumerate(){*gsi=i as u32;}
    for r in isos{isa[r[0]as usize]=r[1];}
    number(b"AETHER MADT IRQ0 GSI: ",u64::from(isa[0]));
    number(b"AETHER MADT IRQ1 GSI: ",u64::from(isa[1]));
    if cpuid(1,0).edx&((1<<9)|(1<<5))!=((1<<9)|(1<<5)){return Err("APIC/MSR absent");}
    let base=rdmsr(0x1b);
    if base&(1<<11)==0{return Err("local APIC disabled");}
    let (id,version)=if base&(1<<10)!=0{
        if cpuid(1,0).ecx&(1<<21)==0{return Err("x2APIC inconsistent");}
        (rdmsr(0x802)as u32,rdmsr(0x803)as u32)
    }else{
        let physical=base&0x000f_ffff_ffff_f000;
        if physical!=info.acpi_lapic{return Err("MADT/MSR LAPIC mismatch");}
        mapper.map_mmio(LAPIC_WINDOW,physical)?;
        let read=|offset:u64|unsafe{core::ptr::read_volatile((LAPIC_WINDOW+offset)as *const u32)};
        (read(0x20)>>24,read(0x30))
    };
    if id!=bsp||version&255==0||version&255==255{return Err("local APIC identity/version");}
    number(b"AETHER LAPIC VERSION: ",u64::from(version&255));
    number(b"AETHER LAPIC MAX LVT INDEX: ",u64::from((version>>16)&255));
    debug::write(b"AETHER BSP LAPIC READ PASS\n");
    if info.validity&VALID_AP_BOOTSTRAP!=0{
        let p=info.ap_bootstrap_base;
        if mapper.physical(p)!=Some(p)||mapper.physical(p+4096)!=Some(p+4096){return Err("AP bootstrap mapping");}
        number(b"AETHER AP BOOTSTRAP SIPI VECTOR RESERVED: ",p>>12);
        debug::write(b"AETHER AP BOOTSTRAP PAGES RESERVED NX\n");
    }else if enabled>1{
        debug::write(b"AETHER AP BOOTSTRAP RESERVATION UNAVAILABLE\n");
    }
    // Snapshot the validated firmware topology, not a fabricated count of
    // running schedulers. Only the BSP and at most one compute AP are online.
    let mut t=Topology{enabled:enabled as u32,capable:cpus.iter().filter(|r|r[2]&3==2).count()as u32,bsp,ids:[0;64],count:0,ioapics:io.len()as u32};
    for r in cpus{if r[2]&1!=0{t.ids[t.count]=r[0];t.count+=1;}}
    unsafe{*TOPOLOGY.0.get()=t;}
    debug::write(b"AETHER CPU TOPOLOGY SNAPSHOT ONLINE\n");
    debug::write(b"AETHER IRQ ROUTING PIC PIT UNCHANGED\n");
    Ok(())
}
