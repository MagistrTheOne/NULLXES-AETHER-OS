//! Optional single NVMe controller, namespace 1, 512-byte logical blocks.
//! BSP-only polled admin/I/O queues. Static DMA pages are never reclaimed.
//! The boot AHCI disk is independent; no raw user-space write interface.
use core::{cell::UnsafeCell,ptr,sync::atomic::{fence,Ordering}};
use crate::{debug,memory::vmm::Mapper,pci::{self,Bar},scheduler::IrqGuard};
const BASE:u64=0x5400_0000;
const PAGE:usize=4096;
const DEPTH:u16=4;
const LIMIT:usize=2_000_000;
#[repr(C,align(4096))]
struct Dma([u8;PAGE*5]);
static mut DMA:Dma=Dma([0;PAGE*5]);
fn dma()->*mut u8{unsafe{ptr::addr_of_mut!(DMA.0).cast::<u8>()}}
fn r32(b:u64,o:u64)->u32{unsafe{ptr::read_volatile((b+o)as *const u32)}}
fn w32(b:u64,o:u64,v:u32){unsafe{ptr::write_volatile((b+o)as *mut u32,v);}}
fn w64(b:u64,o:u64,v:u64){w32(b,o,v as u32);w32(b,o+4,(v>>32)as u32);}
fn until(mut f:impl FnMut()->bool)->bool{for _ in 0..LIMIT{if f(){return true;}core::hint::spin_loop();}false}
#[derive(Clone,Copy)]
struct Queue{tail:u16,head:u16,phase:bool}
impl Queue{const NEW:Self=Self{tail:0,head:0,phase:true};}
struct Controller{base:u64,stride:u64,pa:[u64;5],q:[Queue;2],cid:u16,sectors:u64,online:bool}
struct Global(UnsafeCell<Option<Controller>>);
unsafe impl Sync for Global{}
static CTRL:Global=Global(UnsafeCell::new(None));
impl Controller{
    fn submit(&mut self,qid:usize,mut cmd:[u32;16])->Result<u32,&'static str>{
        if !self.online{return Err("NVMe offline");}
        if r32(self.base,0x1c)&3!=1{self.online=false;return Err("NVMe controller not ready");}
        let mut q=self.q[qid];
        self.cid=self.cid.wrapping_add(1);let cid=self.cid;
        cmd[0]|=u32::from(cid)<<16;
        let sq=unsafe{dma().add(qid*2*PAGE+q.tail as usize*64).cast::<u32>()};
        let cq=unsafe{dma().add((qid*2+1)*PAGE+q.head as usize*16).cast::<u32>()};
        for (i,&v) in cmd.iter().enumerate(){unsafe{ptr::write_volatile(sq.add(i),v);}}
        fence(Ordering::SeqCst);
        q.tail=(q.tail+1)%DEPTH;
        w32(self.base,0x1000+qid as u64*2*self.stride,u32::from(q.tail));
        if !until(||{
            let status=unsafe{ptr::read_volatile(cq.add(3))};
            ((status>>16)&1!=0)==q.phase||r32(self.base,0x1c)&2!=0
        }){self.online=false;return Err("NVMe completion timeout");}
        fence(Ordering::SeqCst);
        let (result,sqinfo,status)=unsafe{(ptr::read_volatile(cq),ptr::read_volatile(cq.add(2)),ptr::read_volatile(cq.add(3)))};
        if r32(self.base,0x1c)&2!=0||((status>>16)&1!=0)!=q.phase||
            status as u16!=cid||sqinfo>>16!=qid as u32||sqinfo as u16!=q.tail{
            self.online=false;return Err("NVMe invalid completion");
        }
        q.head+=1;if q.head==DEPTH{q.head=0;q.phase=!q.phase;}
        w32(self.base,0x1000+(qid as u64*2+1)*self.stride,u32::from(q.head));
        self.q[qid]=q;
        if status>>17!=0{self.online=false;return Err("NVMe command status error");}
        Ok(result)
    }
    fn prp(&self,c:&mut[u32;16],page:usize){let p=self.pa[page];c[6]=p as u32;c[7]=(p>>32)as u32;}
    fn identify(&mut self,nsid:u32,cns:u32)->Result<(),&'static str>{
        unsafe{ptr::write_bytes(dma().add(4*PAGE),0,PAGE);}
        let mut c=[0;16];c[0]=6;c[1]=nsid;c[10]=cns;self.prp(&mut c,4);self.submit(0,c)?;Ok(())
    }
    fn io_queue(&mut self)->Result<(),&'static str>{
        let mut features=[0;16];features[0]=9;features[10]=7;features[11]=0;
        self.submit(0,features)?; // Set Features: one I/O SQ and CQ
        let mut c=[0;16];c[0]=5;self.prp(&mut c,3);c[10]=1|(u32::from(DEPTH-1)<<16);c[11]=1;
        self.submit(0,c)?;
        let mut c=[0;16];c[0]=1;self.prp(&mut c,2);c[10]=1|(u32::from(DEPTH-1)<<16);c[11]=1|(1<<16);
        self.submit(0,c)?;Ok(())
    }
    fn sector(&mut self,lba:u64,buf:&mut[u8;512],write:bool)->Result<(),&'static str>{
        if lba>=self.sectors{return Err("NVMe LBA bounds");}
        let p=unsafe{dma().add(4*PAGE)};
        if !self.online{return Err("NVMe offline");}
        if write{unsafe{ptr::copy_nonoverlapping(buf.as_ptr(),p,512);}}
        let mut c=[0;16];c[0]=if write{1}else{2};c[1]=1;self.prp(&mut c,4);
        c[10]=lba as u32;c[11]=(lba>>32)as u32;c[12]=if write{1<<30}else{0}; // one block, FUA on writes
        self.submit(1,c)?;
        if !write{for (i,b) in buf.iter_mut().enumerate(){*b=unsafe{ptr::read_volatile(p.add(i))};}}
        Ok(())
    }
    fn flush(&mut self)->Result<(),&'static str>{let mut c=[0;16];c[1]=1;self.submit(1,c)?;Ok(())}
}
fn attach(mapper:&mut Mapper,dev:pci::Device)->Result<Controller,&'static str>{
    let Some(Bar::Memory(bar))=dev.bars()[0]else{return Err("NVMe BAR0 absent");};
    if bar&4095!=0{return Err("NVMe BAR alignment");}
    mapper.map_mmio(BASE,bar)?;
    dev.enable_memory_busmaster();dev.disable_intx();
    let cap=u64::from(r32(BASE,0))|(u64::from(r32(BASE,4))<<32);
    let stride=4u64<<((cap>>32)&15);
    if cap&0xffff<u64::from(DEPTH-1)||cap&(1<<37)==0||(cap>>48)&15!=0||stride>64{
        return Err("NVMe queue/page/command-set capabilities");
    }
    mapper.map_mmio(BASE+4096,bar.checked_add(4096).ok_or("NVMe BAR overflow")?)?;
    w32(BASE,0x0c,u32::MAX); // mask interrupts, polling only
    // A controller left enabled by firmware must stop before any DMA addresses
    // are replaced. On timeout, no new queues are published.
    w32(BASE,0x14,r32(BASE,0x14)&!1);
    if !until(||r32(BASE,0x1c)&1==0){return Err("NVMe disable timeout");}
    let mut pa=[0;5];
    for (i,p) in pa.iter_mut().enumerate(){
        *p=mapper.physical(unsafe{dma().add(i*PAGE)}as u64).ok_or("NVMe DMA translation")?;
        if *p==0||*p&4095!=0||*p>=1u64<<32{return Err("NVMe DMA32 bounds");}
    }
    unsafe{ptr::write_bytes(dma(),0,PAGE*5);}
    w32(BASE,0x24,u32::from(DEPTH-1)|(u32::from(DEPTH-1)<<16));
    w64(BASE,0x28,pa[0]);w64(BASE,0x30,pa[1]);
    fence(Ordering::SeqCst);w32(BASE,0x14,1|(6<<16)|(4<<20));
    if !until(||r32(BASE,0x1c)&3!=0)||r32(BASE,0x1c)&3!=1{return Err("NVMe enable timeout/fatal");}
    let mut c=Controller{base:BASE,stride,pa,q:[Queue::NEW;2],cid:0,sectors:0,online:true};
    c.identify(0,1)?;
    let data=unsafe{dma().add(4*PAGE)};
    let nn=unsafe{ptr::read_volatile(data.add(516).cast::<u32>())};
    if nn==0{return Err("NVMe no namespaces");}
    c.identify(1,0)?;
    let ns=unsafe{core::slice::from_raw_parts(data,PAGE)};
    let size=u64::from_le_bytes(ns[..8].try_into().unwrap());
    let capacity=u64::from_le_bytes(ns[8..16].try_into().unwrap());
    let index=usize::from(ns[26]&15);
    if size==0||capacity==0||capacity>size||ns[26]&0x60!=0||index>usize::from(ns[25])||
        ns[128+index*4..130+index*4]!=[0,0]||ns[130+index*4]!=9||ns[29]&7!=0{
        return Err("NVMe namespace requires 512B LBAs without metadata/protection");
    }
    c.sectors=size;c.io_queue()?;Ok(c)
}
pub(crate) fn initialize(mapper:&mut Mapper){
    let _g=IrqGuard::new();
    let Some(dev)=pci::find_class(1,8,2)else{debug::write(b"AETHER NVME OPTIONAL DEVICE ABSENT\n");return;};
    match attach(mapper,dev){
        Ok(c)=>{unsafe{*CTRL.0.get()=Some(c);}debug::write(b"AETHER NVME ADMIN IO QUEUES ONLINE\n");}
        Err(e)=>{debug::write(b"AETHER NVME UNAVAILABLE: ");debug::write(e.as_bytes());debug::write(b"\n");}
    }
}
pub(crate) fn capacity()->Option<u64>{let _g=IrqGuard::new();unsafe{(&*CTRL.0.get()).as_ref()}.filter(|c|c.online).map(|c|c.sectors)}
pub(crate) fn read_sector(lba:u64,out:&mut[u8;512])->Result<(),&'static str>{
    let _g=IrqGuard::new();unsafe{(&mut *CTRL.0.get()).as_mut()}.ok_or("NVMe absent")?.sector(lba,out,false)
}
/// Only the dedicated data filesystem calls this after its volume validation.
pub(crate) fn write_sector(lba:u64,data:&[u8;512])->Result<(),&'static str>{
    let _g=IrqGuard::new();let mut b=*data;
    unsafe{(&mut *CTRL.0.get()).as_mut()}.ok_or("NVMe absent")?.sector(lba,&mut b,true)
}
pub(crate) fn flush()->Result<(),&'static str>{
    let _g=IrqGuard::new();unsafe{(&mut *CTRL.0.get()).as_mut()}.ok_or("NVMe absent")?.flush()
}
