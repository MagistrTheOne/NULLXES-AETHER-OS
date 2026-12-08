//! First AP runtime: one enabled xAPIC peer, private descriptor tables,
//! stacks and local interrupt handlers. Never enters the BSP scheduler.
use core::{arch::{asm,global_asm},ptr,sync::atomic::{AtomicU32,AtomicU64,Ordering,fence}};
use crate::{boot::protocol::{AetherBootInfo,VALID_ACPI_TOPOLOGY,VALID_AP_BOOTSTRAP},cpu::instructions::{cpuid,read_cr0,read_cr3,read_cr4},debug,drivers::{inb,outb},memory::vmm::Mapper};

const LAPIC:u64=0x5300_0000;
const PAGE:usize=4096;
const STACK:usize=64*1024;
const IST:usize=16*1024;
const IPI:u32=0xf0;
const TIMER:u32=0xf1;
const TLB:u32=0xf2;
const SPURIOUS:u32=0xff;
const MASK:u32=1<<16;
const CODE32:u64=0x00cf_9b00_0000_ffff;
const DATA:u64=0x00cf_9300_0000_ffff;
const CODE64:u64=0x00af_9b00_0000_ffff;
#[repr(C,packed)]
struct Dtr{limit:u16,base:u64}
#[repr(C)]
#[derive(Clone,Copy)]
struct Gate{lo:u64,hi:u64}
impl Gate{
    const EMPTY:Self=Self{lo:0,hi:0};
    fn new(address:u64,ist:u8)->Self{
        Self{lo:(address&0xffff)|(0x18<<16)|((u64::from(ist)&7)<<32)|(0x8e<<40)|((address&0xffff_0000)<<32),hi:address>>32}
    }
}
#[repr(C,align(4096))]
struct ApStorage{
    stack:[u8;STACK],
    ist1:[u8;IST],
    ist2:[u8;IST],
    gdt:[u64;6],
    tss:[u8;104],
    idt:[Gate;256],
}
static mut AP:ApStorage=ApStorage{stack:[0;STACK],ist1:[0;IST],ist2:[0;IST],gdt:[0;6],tss:[0;104],idt:[Gate::EMPTY;256]};
#[unsafe(no_mangle)]
static AETHER_AP_STATE:AtomicU32=AtomicU32::new(0);
#[unsafe(no_mangle)]
static AETHER_AP_IPI_COUNT:AtomicU64=AtomicU64::new(0);
#[unsafe(no_mangle)]
static AETHER_AP_TIMER_COUNT:AtomicU64=AtomicU64::new(0);
#[unsafe(no_mangle)]
static AETHER_AP_TLB_ACK:AtomicU64=AtomicU64::new(0);
static APIC_ID:AtomicU32=AtomicU32::new(u32::MAX);
static WORK_READY:core::sync::atomic::AtomicBool=core::sync::atomic::AtomicBool::new(false);
static APIC_BASE:AtomicU64=AtomicU64::new(0);
static BSP_PAT:AtomicU64=AtomicU64::new(0);

unsafe extern "sysv64"{
    static aether_ap_start:u8;
    static aether_ap_end:u8;
    static aether_ap_pm:u8;
    static aether_ap_lm:u8;
    static aether_ap_pm_patch:u8;
    static aether_ap_lm_patch:u8;
    fn aether_ap_fatal()->!;
    fn aether_ap_ipi();
    fn aether_ap_timer();
    fn aether_ap_tlb();
    fn aether_ap_spurious();
}
global_asm!(r#"
.section .text.ap_boot,"ax"
.code16
.globl aether_ap_start
aether_ap_start:
    cli
    cld
    mov ax, cs
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov sp, 0x1ff0
    movzx ebx, ax
    shl ebx, 4
    # LGDT with 32-bit base, DS:0x1000 (six-byte pseudo descriptor).
    .byte 0x66,0x0f,0x01,0x16
    .word 0x1000
    mov eax, cr0
    or eax, 1
    mov cr0, eax
    # Far jump to flat 32-bit CS. BSP patches the absolute offset.
    .byte 0x66,0xea
.globl aether_ap_pm_patch
aether_ap_pm_patch:
    .long 0
    .word 0x08
.code32
.globl aether_ap_pm
aether_ap_pm:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov fs, ax
    mov gs, ax
    lea esp, [ebx+0x1ff0]
    mov eax, 0x20
    mov cr4, eax
    mov eax, [ebx+0x1008]
    mov cr3, eax
    mov ecx, 0xc0000080
    rdmsr
    or eax, 0x900
    wrmsr
    mov eax, cr0
    and eax, 0x9fffffff
    or eax, 0x80010001
    mov cr0, eax
    .byte 0xea
.globl aether_ap_lm_patch
aether_ap_lm_patch:
    .long 0
    .word 0x18
.code64
.globl aether_ap_lm
aether_ap_lm:
    mov ebx, ebx
    mov rsp, [rbx+0x1010]
    and rsp, -16
    xor ebp, ebp
    mov edi, [rbx+0x1020]
    mov rax, [rbx+0x1018]
    call rax
    ud2
.globl aether_ap_end
aether_ap_end:
.text
.globl aether_ap_fatal
aether_ap_fatal:
    cli
    mov dword ptr [rip+AETHER_AP_STATE], 2
.Lap_fatal_halt:
    hlt
    jmp .Lap_fatal_halt
.globl aether_ap_ipi
aether_ap_ipi:
    push rax
    lock inc qword ptr [rip+AETHER_AP_IPI_COUNT]
    mov eax, 0x530000b0
    mov dword ptr [rax], 0
    pop rax
    iretq
.globl aether_ap_timer
aether_ap_timer:
    push rax
    lock inc qword ptr [rip+AETHER_AP_TIMER_COUNT]
    mov eax, 0x530000b0
    mov dword ptr [rax], 0
    pop rax
    iretq
.globl aether_ap_tlb
aether_ap_tlb:
    push rax
    mov rax, cr3
    mov cr3, rax
    lock inc qword ptr [rip+AETHER_AP_TLB_ACK]
    mov eax, 0x530000b0
    mov dword ptr [rax], 0
    pop rax
    iretq
.globl aether_ap_spurious
aether_ap_spurious:
    iretq
"#);

fn rdmsr(index:u32)->u64{
    let lo:u32;let hi:u32;
    unsafe{asm!("rdmsr",in("ecx")index,out("eax")lo,out("edx")hi,options(nostack,nomem,preserves_flags));}
    u64::from(lo)|(u64::from(hi)<<32)
}
fn read(offset:u64)->u32{unsafe{ptr::read_volatile((LAPIC+offset)as *const u32)}}
fn write(offset:u64,value:u32){unsafe{ptr::write_volatile((LAPIC+offset)as *mut u32,value);}}
fn wait_icr()->bool{
    for _ in 0..1_000_000{if read(0x300)&(1<<12)==0{return true;}core::hint::spin_loop();}
    false
}
fn send(id:u32,value:u32)->Result<(),&'static str>{
    if id>255||!wait_icr(){return Err("APIC ICR busy");}
    write(0x310,id<<24);write(0x300,value);
    if !wait_icr(){return Err("APIC delivery timeout");}Ok(())
}
/// PIT channel 2 one-shot, independent of the later channel 0 scheduler.
/// Called before drivers own PIT. Restore speaker/gate control afterwards.
fn delay_us(us:u32)->Result<(),&'static str>{
    if us==0||us>50_000{return Err("AP delay range");}
    let count=(u64::from(us)*1_193_182).div_ceil(1_000_000)as u16;
    let old=inb(0x61);
    outb(0x61,old&!3);outb(0x43,0xb0);
    outb(0x42,count as u8);outb(0x42,(count>>8)as u8);
    outb(0x61,(old&!2)|1);
    let mut done=false;
    for _ in 0..4_000_000{if inb(0x61)&0x20!=0{done=true;break;}core::hint::spin_loop();}
    outb(0x61,old);
    if done{Ok(())}else{Err("PIT2 startup delay timeout")}
}
fn offset(label:*const u8)->usize{label as usize-ptr::addr_of!(aether_ap_start)as usize}
fn put32(p:*mut u8,o:usize,v:u32){unsafe{ptr::write_unaligned(p.add(o).cast::<u32>(),v);}}
fn put64(p:*mut u8,o:usize,v:u64){unsafe{ptr::write_unaligned(p.add(o).cast::<u64>(),v);}}
fn put16(p:*mut u8,o:usize,v:u16){unsafe{ptr::write_unaligned(p.add(o).cast::<u16>(),v);}}
fn prepare(mapper:&mut Mapper,base:u64,id:u32)->Result<(),&'static str>{
    let root=unsafe{read_cr3()}&0x000f_ffff_ffff_f000;
    if root==0||root>u32::MAX as u64||base<PAGE as u64||base>0xfe000||
        mapper.physical(base)!=Some(base)||mapper.physical(base+PAGE as u64)!=Some(base+PAGE as u64){
        return Err("AP trampoline address contract");
    }
    let bytes=offset(ptr::addr_of!(aether_ap_end));
    let pm=offset(ptr::addr_of!(aether_ap_pm));
    let lm=offset(ptr::addr_of!(aether_ap_lm));
    let pm_patch=offset(ptr::addr_of!(aether_ap_pm_patch));
    let lm_patch=offset(ptr::addr_of!(aether_ap_lm_patch));
    if bytes==0||bytes>PAGE||pm>=bytes||lm>=bytes||pm_patch+4>bytes||lm_patch+4>bytes{return Err("AP trampoline size");}
    let ap=ptr::addr_of_mut!(AP);
    let (stack,ist1,ist2)=unsafe{(ptr::addr_of_mut!((*ap).stack).cast::<u8>(),ptr::addr_of_mut!((*ap).ist1).cast::<u8>(),ptr::addr_of_mut!((*ap).ist2).cast::<u8>())};
    for p in [stack,ist1,ist2]{mapper.protect_stack_guard(p as u64)?;}
    let p=base as *mut u8;
    let param=(base+PAGE as u64)as *mut u8;
    unsafe{
        ptr::write_bytes(p,0,PAGE);ptr::write_bytes(param,0,PAGE);
        ptr::copy_nonoverlapping(ptr::addr_of!(aether_ap_start),p,bytes);
    }
    put32(p,pm_patch,(base+pm as u64)as u32);put32(p,lm_patch,(base+lm as u64)as u32);
    put16(param,0,31);put32(param,2,(base+PAGE as u64+64)as u32);
    put32(param,8,root as u32);
    put64(param,16,stack as u64+STACK as u64);
    put64(param,24,aether_ap_entry as *const () as u64);
    put32(param,32,id);
    for (i,v) in [0,CODE32,DATA,CODE64].into_iter().enumerate(){put64(param,64+i*8,v);}
    mapper.seal_ap_code(base)?;
    fence(Ordering::SeqCst);
    Ok(())
}
/// No references to BSP scheduler, allocator, user tables, or device state.
fn descriptors()->bool{
    let ap=ptr::addr_of_mut!(AP);
    unsafe{
        let gdt=ptr::addr_of_mut!((*ap).gdt).cast::<u64>();
        let tss=ptr::addr_of_mut!((*ap).tss).cast::<u8>();
        let idt=ptr::addr_of_mut!((*ap).idt).cast::<Gate>();
        let stack=ptr::addr_of_mut!((*ap).stack).cast::<u8>().add(STACK)as u64;
        let ist1=ptr::addr_of_mut!((*ap).ist1).cast::<u8>().add(IST)as u64;
        let ist2=ptr::addr_of_mut!((*ap).ist2).cast::<u8>().add(IST)as u64;
        let address=tss as u64;
        ptr::write_bytes(tss,0,104);
        put64(tss,4,stack);put64(tss,36,ist1);put64(tss,44,ist2);put16(tss,102,104);
        let low=103|((address&0xff_ffff)<<16)|(0x89<<40)|((address&0xff00_0000)<<32);
        for (i,v) in [0,CODE32,DATA,CODE64,low,address>>32].into_iter().enumerate(){gdt.add(i).write(v);}
        for i in 0..256{
            let gate=match i{
                0xf0=>Gate::new(aether_ap_ipi as *const ()as u64,0),
                0xf1=>Gate::new(aether_ap_timer as *const ()as u64,0),
                0xf2=>Gate::new(aether_ap_tlb as *const ()as u64,0),
                0xff=>Gate::new(aether_ap_spurious as *const ()as u64,0),
                2|8=>Gate::new(aether_ap_fatal as *const ()as u64,2),
                _=>Gate::new(aether_ap_fatal as *const ()as u64,1),
            };
            idt.add(i).write(gate);
        }
        let gdtr=Dtr{limit:47,base:gdt as u64};
        let idtr=Dtr{limit:4095,base:idt as u64};
        asm!("lgdt [{}]",in(reg)&gdtr,options(readonly,nostack,preserves_flags));
        asm!("ltr ax",in("ax")0x20u16,options(nostack,preserves_flags));
        asm!("lidt [{}]",in(reg)&idtr,options(readonly,nostack,preserves_flags));
        let mut actual_gdt=Dtr{limit:0,base:0};
        let mut actual_idt=Dtr{limit:0,base:0};
        let tr:u16;let cs:u16;
        asm!("sgdt [{}]",in(reg)&mut actual_gdt,options(nostack,preserves_flags));
        asm!("sidt [{}]",in(reg)&mut actual_idt,options(nostack,preserves_flags));
        asm!("str ax",out("ax")tr,options(nomem,nostack,preserves_flags));
        asm!("mov ax, cs",out("ax")cs,options(nomem,nostack,preserves_flags));
        tr==0x20&&cs==0x18&&actual_gdt.limit==47&&actual_gdt.base==gdt as u64&&
            actual_idt.limit==4095&&actual_idt.base==idt as u64
    }
}
fn local_cpu(){
    let basic=cpuid(1,0);
    let cr0=(unsafe{read_cr0()}&!((1<<2)|(1<<3)))|(1<<1)|(1<<5);
    let mut cr4=unsafe{read_cr4()}|(1<<9)|(1<<10);
    if cpuid(0,0).eax>=7{
        let f=cpuid(7,0).ebx;
        if f&(1<<7)!=0{cr4|=1<<20;}
        if f&(1<<20)!=0{cr4|=1<<21;}
    }
    let xsave=basic.ecx&(1<<26)!=0&&cpuid(0,0).eax>=0x0d&&cpuid(0x0d,0).eax&3==3;
    if xsave{cr4|=1<<18;}
    unsafe{
        asm!("mov cr0, {}",in(reg)cr0,options(nostack,preserves_flags));
        asm!("mov cr4, {}",in(reg)cr4,options(nostack,preserves_flags));
        if xsave{
            let mask=if basic.ecx&(1<<28)!=0&&cpuid(0x0d,0).eax&4!=0{7u32}else{3u32};
            asm!("xsetbv",in("ecx")0u32,in("eax")mask,in("edx")0u32,options(nostack));
        }
        asm!("fninit",options(nostack));
        let mxcsr=0x1f80u32;asm!("ldmxcsr [{}]",in(reg)&mxcsr,options(readonly,nostack));
    }
}
fn stop()->!{
    AETHER_AP_STATE.store(2,Ordering::Release);
    loop{unsafe{asm!("cli","hlt",options(nostack));}}
}
#[unsafe(no_mangle)]
extern "sysv64" fn aether_ap_entry(expected:u32)->!{
    if !descriptors(){stop();}
    local_cpu();
    if rdmsr(0x277)!=BSP_PAT.load(Ordering::Acquire){stop();}
    let base=rdmsr(0x1b);
    if base&(1<<11)==0||base&(1<<10)!=0||base&0x000f_ffff_ffff_f000!=APIC_BASE.load(Ordering::Acquire)||read(0x20)>>24!=expected{stop();}
    APIC_ID.store(expected,Ordering::Release);
    let max=(read(0x30)>>16)&255;
    if max<3{stop();}
    write(0x320,MASK|TIMER);write(0x350,MASK);write(0x360,MASK);write(0x370,MASK);
    if max>=4{write(0x340,MASK);}
    if max>=5{write(0x330,MASK);}
    if max>=6{write(0x2f0,MASK);}
    write(0x80,0);write(0xf0,0x100|SPURIOUS);
    // One-shot local timer. No frequency or scheduler-tick claim.
    write(0x3e0,3);write(0x320,TIMER);write(0x380,1_000_000);
    AETHER_AP_STATE.store(1,Ordering::Release);
    loop{
        // CLI/check/STI-HLT closes the lost-wakeup window. A queued
        // IPI wakes this CPU even if it arrived before the HLT.
        unsafe{asm!("cli",options(nostack));}
        if crate::work::run_one(1){continue;}
        unsafe{asm!("sti","hlt",options(nostack));}
    }
}
fn wait_for(mut condition:impl FnMut()->bool)->Result<bool,&'static str>{
    for _ in 0..100{
        if AETHER_AP_STATE.load(Ordering::Acquire)==2{return Err("AP reported fatal exception");}
        if condition(){return Ok(true);}
        delay_us(10_000)?;
    }
    if AETHER_AP_STATE.load(Ordering::Acquire)==2{return Err("AP reported fatal exception");}
    Ok(condition())
}
fn launch(info:&AetherBootInfo,mapper:&mut Mapper)->Result<(),&'static str>{
    if info.validity&(VALID_ACPI_TOPOLOGY|VALID_AP_BOOTSTRAP)!=(VALID_ACPI_TOPOLOGY|VALID_AP_BOOTSTRAP){return Err("no AP bootstrap reservation");}
    if cpuid(1,0).edx&((1<<9)|(1<<5))!=((1<<9)|(1<<5)){return Err("APIC/MSR absent");}
    let base=rdmsr(0x1b);
    let physical=base&0x000f_ffff_ffff_f000;
    if base&(1<<11)==0||base&(1<<10)!=0||physical!=info.acpi_lapic||mapper.physical(LAPIC)!=Some(physical){return Err("xAPIC startup required");}
    let bsp=read(0x20)>>24;
    let id=info.acpi_cpus[..info.acpi_cpu_count as usize].iter().find(|r|r[2]&1!=0&&r[0]!=bsp&&r[0]<=255).ok_or("no enabled xAPIC peer")?[0];
    APIC_BASE.store(physical,Ordering::Release);
    BSP_PAT.store(rdmsr(0x277),Ordering::Release);
    let vector=(info.ap_bootstrap_base>>12)as u32;
    prepare(mapper,info.ap_bootstrap_base,id)?;
    debug::write(b"AETHER AP TRAMPOLINE RX READY\n");
    send(id,0xc500)?;
    delay_us(10_000)?;
    send(id,0x4600|vector)?;
    delay_us(200)?;
    if AETHER_AP_STATE.load(Ordering::Acquire)==0{send(id,0x4600|vector)?;}
    if !wait_for(||AETHER_AP_STATE.load(Ordering::Acquire)==1)?||APIC_ID.load(Ordering::Acquire)!=id{return Err("AP long mode handshake timeout");}
    debug::write(b"AETHER AP LONG MODE RUST ENTRY PASS\n");
    debug::write(b"AETHER AP PRIVATE GDT TSS IDT STACKS PASS\n");
    send(id,0x4000|IPI)?;
    if !wait_for(||AETHER_AP_IPI_COUNT.load(Ordering::Acquire)!=0)?{return Err("AP IPI timeout");}
    debug::write(b"AETHER BSP TO AP IPI PASS\n");
    if !wait_for(||AETHER_AP_TIMER_COUNT.load(Ordering::Acquire)!=0)?{return Err("AP local timer timeout");}
    debug::write(b"AETHER AP LOCAL TIMER INTERRUPT PASS\n");
    // Real permission revocation in the shared kernel root. AP never
    // returns to its trampoline; do not free or reuse the reserved pages.
    mapper.retire_ap_code(info.ap_bootstrap_base)?;
    let before=AETHER_AP_TLB_ACK.load(Ordering::Acquire);
    fence(Ordering::SeqCst);
    send(id,0x4000|TLB)?;
    if !wait_for(||AETHER_AP_TLB_ACK.load(Ordering::Acquire)!=before)?{return Err("AP TLB acknowledgement timeout");}
    debug::write(b"AETHER CROSS CORE KERNEL TLB SHOOTDOWN PASS\n");
    debug::write(b"AETHER AP TRAMPOLINE RETIRED RO NX\n");
    if AETHER_AP_STATE.load(Ordering::Acquire)!=1{return Err("AP left ready state");}
    debug::write(b"AETHER SMP TWO CPU RUNTIME ONLINE\n");
    Ok(())
}
pub(crate) fn initialize(info:&AetherBootInfo,mapper:&mut Mapper){
    match launch(info,mapper){
        Ok(())=>{
            WORK_READY.store(true,Ordering::Release);
            debug::write(b"AETHER AP COMPUTE WORKER READY BSP PROCESS SCHEDULER ONLY\n");
        }
        Err(e)=>{debug::write(b"AETHER AP STARTUP INCOMPLETE: ");debug::write(e.as_bytes());debug::write(b"\n");}
    }
}


pub(crate) fn worker_available()->bool{
    WORK_READY.load(Ordering::Acquire)&&AETHER_AP_STATE.load(Ordering::Acquire)==1
}
/// BSP only. ICR writes serialized against local timer preemption.
pub(crate) fn kick_worker()->Result<(),&'static str>{
    let _g=crate::scheduler::IrqGuard::new();
    if !worker_available(){return Err("AP worker offline");}
    send(APIC_ID.load(Ordering::Acquire),0x4000|IPI)
}
