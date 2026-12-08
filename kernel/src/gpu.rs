//! VirtIO 1.x GPU, modern PCI transport, kernel-owned 2D resource.
//! One fixed, permanently reserved DMA backing store and synchronous controlq.
//! Optional VIRGL capability/context transport. No raw user submissions,
//! shader execution, IOMMU, or native physical GPU support.
use core::{cell::UnsafeCell,ptr,sync::atomic::{fence,Ordering}};
use crate::{debug,graphics::Rect,memory::vmm::Mapper,pci::{self,Bar,Device},scheduler::IrqGuard};

const PAGE:usize=4096;
const WIDTH:usize=800;
const HEIGHT:usize=600;
const PIXEL_BYTES:usize=WIDTH*HEIGHT*4;
const ALLOC_BYTES:usize=PIXEL_BYTES.div_ceil(PAGE)*PAGE;
const QUEUE:usize=8;
const AVAIL:usize=128;
const USED:usize=256;
const REQ:usize=512;
const RESP:usize=1024;
const RESP_CAP:usize=PAGE-RESP;
const DISPLAY_BYTES:usize=408;
const CAPSET_LIMIT:usize=16;
const VIRGL:u32=1;
const CONTEXT_INIT:u32=1<<4;
const OK_CAPSET_INFO:u32=0x1102;
const OK_CAPSET:u32=0x1103;
const LIMIT:usize=2_000_000;
const COMMON_WINDOW:u64=0x5200_0000;
const NOTIFY_WINDOW:u64=0x5201_0000;
const DEVICE_WINDOW:u64=0x5202_0000;
const STAGING_BYTES:usize=64*1024;
const VERSION_1:u32=1;
const ACK:u8=1;
const DRIVER:u8=2;
const DRIVER_OK:u8=4;
const FEATURES_OK:u8=8;
const FAILED:u8=128;
const FENCE:u32=1;
const OK_NODATA:u32=0x1100;
const OK_DISPLAY:u32=0x1101;
const RESOURCE:u32=1;

#[repr(C,align(4096))]
struct Control([u8;PAGE]);
#[repr(C,align(4096))]
struct Backing([u8;ALLOC_BYTES]);
static mut CONTROL:Control=Control([0;PAGE]);
static mut BACKING:Backing=Backing([0;ALLOC_BYTES]);
#[repr(C,align(4096))]
struct Staging([u8;STAGING_BYTES]);
static mut STAGING:Staging=Staging([0;STAGING_BYTES]);
fn staging()->*mut u8{unsafe{ptr::addr_of_mut!(STAGING.0).cast::<u8>()}}
struct Global(UnsafeCell<Option<Gpu>>);
unsafe impl Sync for Global {}
static GPU:Global=Global(UnsafeCell::new(None));
fn ctrl()->*mut u8{unsafe{ptr::addr_of_mut!(CONTROL.0).cast::<u8>()}}
fn backing()->*mut u8{unsafe{ptr::addr_of_mut!(BACKING.0).cast::<u8>()}}
fn write8(p:*mut u8,o:usize,v:u8){unsafe{ptr::write_volatile(p.add(o),v);}}
fn write16(p:*mut u8,o:usize,v:u16){unsafe{ptr::write_volatile(p.add(o).cast::<u16>(),v);}}
fn write32(p:*mut u8,o:usize,v:u32){unsafe{ptr::write_volatile(p.add(o).cast::<u32>(),v);}}
fn write64(p:*mut u8,o:usize,v:u64){unsafe{ptr::write_volatile(p.add(o).cast::<u64>(),v);}}
fn read16(p:*const u8,o:usize)->u16{unsafe{ptr::read_volatile(p.add(o).cast::<u16>())}}
fn read32(p:*const u8,o:usize)->u32{unsafe{ptr::read_volatile(p.add(o).cast::<u32>())}}
fn read64(p:*const u8,o:usize)->u64{unsafe{ptr::read_volatile(p.add(o).cast::<u64>())}}
fn mmio8(b:u64,o:usize)->u8{unsafe{ptr::read_volatile((b as *const u8).add(o))}}
fn until(mut f:impl FnMut()->bool)->bool{
    for _ in 0..LIMIT{if f(){return true;}core::hint::spin_loop();}false
}
#[derive(Clone,Copy)]
struct Cap{bar:u8,offset:u32,len:u32,multiplier:u32}
fn caps(dev:Device)->Result<(Cap,Cap,Option<Cap>),&'static str>{
    if dev.config(4)&(1<<20)==0{return Err("virtio PCI capabilities absent");}
    let mut next=(dev.config(0x34)&0xff)as u8;
    let mut seen=[false;64];let mut common=None;let mut notify=None;let mut device=None;
    while next!=0{
        if next<0x40||next&3!=0||next>0xfc||seen[next as usize/4]{return Err("invalid PCI cap chain");}
        seen[next as usize/4]=true;
        let h=dev.config(next);let id=h as u8;let following=(h>>8)as u8;
        let len=(h>>16)as u8;let kind=(h>>24)as u8;
        if id==9&&matches!(kind,1|2|4){
            if len<16||(next as u16+len as u16)>256||kind==2&&len<20{return Err("invalid virtio cap size");}
            let bar=dev.config(next+4)as u8;
            let offset=dev.config(next+8);let bytes=dev.config(next+12);
            if bar>=6||bytes==0||offset.checked_add(bytes).is_none(){return Err("invalid virtio BAR range");}
            let cap=Cap{bar,offset,len:bytes,multiplier:if kind==2{dev.config(next+16)}else{0}};
            let target=match kind{1=>&mut common,2=>&mut notify,_=>&mut device};
            if target.is_some(){return Err("duplicate virtio cap");}*target=Some(cap);
        }
        next=following;
    }
    let common=common.ok_or("common config missing")?;
    let notify=notify.ok_or("notify config missing")?;
    if common.len<56||common.offset&3!=0||notify.len<2{return Err("invalid virtio config");}
    Ok((common,notify,device))
}
fn map_cap(mapper:&mut Mapper,dev:Device,cap:Cap,window:u64,offset:u64,len:u64)->Result<u64,&'static str>{
    if offset.checked_add(len).is_none_or(|v|v>u64::from(cap.len)){return Err("virtio cap bounds");}
    let Some(Bar::Memory(bar))=dev.bars()[cap.bar as usize]else{return Err("virtio memory BAR missing");};
    let address=bar.checked_add(u64::from(cap.offset)).and_then(|v|v.checked_add(offset)).ok_or("virtio BAR overflow")?;
    let off=address&4095;
    for i in 0..(off+len).div_ceil(PAGE as u64){
        mapper.map_mmio(window+i*PAGE as u64,(address&!4095)+i*PAGE as u64)?;
    }
    Ok(window+off)
}
/// Loader kernel PT_LOAD backing is contiguous today. Prove it for every
/// page, rather than assuming a virtual pointer is a DMA bus address.
fn dma_span(mapper:&Mapper,p:*const u8,len:usize)->Result<u64,&'static str>{
    let va=p as u64;
    if va&4095!=0||len==0||len%PAGE!=0{return Err("unaligned DMA span");}
    let pa=mapper.physical(va).ok_or("DMA translation")?;
    if pa&4095!=0||pa.checked_add(len as u64).is_none_or(|end|end>1u64<<32){return Err("GPU DMA32 range");}
    for off in (0..len).step_by(PAGE){
        if mapper.physical(va+off as u64)!=Some(pa+off as u64){return Err("noncontiguous GPU DMA span");}
    }
    Ok(pa)
}
#[derive(Clone,Copy)]
struct Resource{pid:u64,width:u32,height:u32,handle:u64}
impl Resource{const EMPTY:Self=Self{pid:0,width:0,height:0,handle:0};}
#[derive(Clone,Copy)]
struct Capset{id:u32,version:u32,size:u32}
impl Capset{const EMPTY:Self=Self{id:0,version:0,size:0};}
#[derive(Clone,Copy)]
struct Context{pid:u64,handle:u64}
impl Context{const EMPTY:Self=Self{pid:0,handle:0};}
struct Gpu{common:u64,notify:u64,dma:u64,stage_pa:u64,offered:u32,negotiated:u32,capsets:u32,known:usize,sets:[Capset;CAPSET_LIMIT],contexts:[Context;crate::scheduler::MAX],avail:u16,used:u16,fence_id:u64,width:usize,height:usize,scanout:u32,online:bool,first:bool,next:u64,resources:[Resource;crate::scheduler::MAX]}
impl Gpu{
    fn quarantine(&mut self){
        self.online=false;
        write8(self.common as *mut u8,20,mmio8(self.common,20)|FAILED);
        // Hardware may still own buffers. Never release or reuse either DMA span.
    }
    fn command(&mut self,kind:u32,body:&[u8],expected:u32)->Result<(),&'static str>{
        let minimum=match expected{OK_DISPLAY=>DISPLAY_BYTES,OK_CAPSET_INFO=>40,_=>24};
        self.exchange(kind,0,body,expected,minimum).map(|_|())
    }
    fn exchange(&mut self,kind:u32,ctx:u32,body:&[u8],expected:u32,minimum:usize)->Result<usize,&'static str>{
        if !self.online||body.len()>RESP-REQ-24||!(24..=RESP_CAP).contains(&minimum){return Err("GPU command bounds/offline");}
        let p=ctrl();self.fence_id=self.fence_id.checked_add(1).ok_or("fence exhausted")?;
        for i in REQ..REQ+24+body.len(){write8(p,i,0);}
        for i in RESP..RESP+RESP_CAP{write8(p,i,0);}
        write32(p,REQ,kind);write32(p,REQ+4,FENCE);write64(p,REQ+8,self.fence_id);write32(p,REQ+16,ctx);
        for (i,&b) in body.iter().enumerate(){write8(p,REQ+24+i,b);}
        // descriptor 0: device reads command; descriptor 1: device writes reply.
        write64(p,0,self.dma+REQ as u64);write32(p,8,(24+body.len())as u32);
        write16(p,12,1);write16(p,14,1);
        write64(p,16,self.dma+RESP as u64);write32(p,24,RESP_CAP as u32);
        write16(p,28,2);write16(p,30,0);
        write16(p,AVAIL+4+2*(self.avail as usize%QUEUE),0);
        fence(Ordering::SeqCst);
        self.avail=self.avail.wrapping_add(1);write16(p,AVAIL+2,self.avail);
        fence(Ordering::SeqCst);
        write16(self.notify as *mut u8,0,0); // notify controlq index 0
        if !until(||read16(p,USED+2)!=self.used){self.quarantine();return Err("GPU fence timeout");}
        fence(Ordering::SeqCst);
        let elem=USED+4+8*(self.used as usize%QUEUE);
        self.used=self.used.wrapping_add(1);
        let n=read32(p,elem+4)as usize;
        if read16(p,USED+2)!=self.used||read32(p,elem)!=0||n<minimum||n>RESP_CAP||
            read32(p,RESP)!=expected||read32(p,RESP+4)&FENCE==0||read64(p,RESP+8)!=self.fence_id{
            self.quarantine();return Err("GPU invalid response/fence");
        }
        Ok(n)
    }
    fn rectangle(&self)->[u8;16]{
        let mut b=[0;16];put32(&mut b,8,self.width as u32);put32(&mut b,12,self.height as u32);b
    }
    fn transfer(&mut self,rect:[u8;16],offset:u64)->Result<(),&'static str>{
        let mut b=[0;32];b[..16].copy_from_slice(&rect);b[16..24].copy_from_slice(&offset.to_le_bytes());put32(&mut b,24,RESOURCE);
        self.command(0x0105,&b,OK_NODATA)
    }
    fn flush(&mut self,rect:[u8;16])->Result<(),&'static str>{
        let mut b=[0;24];b[..16].copy_from_slice(&rect);put32(&mut b,16,RESOURCE);
        self.command(0x0104,&b,OK_NODATA)
    }
    fn prepare(&mut self,backing_pa:u64)->Result<(),&'static str>{
        self.command(0x0100,&[],OK_DISPLAY)?;
        let p=ctrl();
        let mut selected=None;
        for i in 0..16{
            let off=RESP+24+i*24;
            let w=read32(p,off+8)as usize;let h=read32(p,off+12)as usize;
            if read32(p,off+16)==1&&w>=320&&h>=240{selected=Some((i,w,h));break;}
        }
        let (index,w,h)=selected.ok_or("no enabled virtio scanout")?;
        self.scanout=index as u32;self.width=w.min(WIDTH);self.height=h.min(HEIGHT);
        debug::write(b"AETHER VIRTIO GPU DISPLAY INFO PASS\n");
        let mut b=[0;16];put32(&mut b,0,RESOURCE);put32(&mut b,4,2); // B8G8R8X8_UNORM
        put32(&mut b,8,self.width as u32);put32(&mut b,12,self.height as u32);
        self.command(0x0101,&b,OK_NODATA)?;
        let mut a=[0;24];put32(&mut a,0,RESOURCE);put32(&mut a,4,1);
        a[8..16].copy_from_slice(&backing_pa.to_le_bytes());
        put32(&mut a,16,(self.width*self.height*4)as u32);
        self.command(0x0106,&a,OK_NODATA)?;
        debug::write(b"AETHER GPU RESOURCE DMA BACKING PASS\n");
        // backing starts cleared. Transfer before enabling display, then flush.
        self.transfer(self.rectangle(),0)?;
        let mut scan=[0;24];scan[..16].copy_from_slice(&self.rectangle());
        put32(&mut scan,16,self.scanout);put32(&mut scan,20,RESOURCE);
        self.command(0x0103,&scan,OK_NODATA)?;
        self.flush(self.rectangle())?;
        debug::write(b"AETHER GPU FENCED COMMAND QUEUE PASS\n");
        Ok(())
    }
}
fn put32(b:&mut[u8],off:usize,v:u32){b[off..off+4].copy_from_slice(&v.to_le_bytes());}
fn attach(mapper:&mut Mapper,dev:Device)->Result<Gpu,&'static str>{
    let (common,notify,device)=caps(dev)?;
    let c=map_cap(mapper,dev,common,COMMON_WINDOW,0,56)?;
    let device_cfg=if let Some(cap)=device.filter(|v|v.len>=16&&v.offset&3==0){map_cap(mapper,dev,cap,DEVICE_WINDOW,0,16).ok()}else{None};
    dev.enable_memory_busmaster();dev.disable_intx();
    let p=c as *mut u8;
    write8(p,20,0);
    if !until(||mmio8(c,20)==0){return Err("virtio reset timeout");}
    write8(p,20,ACK|DRIVER);
    write32(p,0,0);
    let offered=read32(p,4);
    let capsets=if let Some(cfg)=device_cfg{
        let mut count=u32::MAX;
        for _ in 0..8{let generation=mmio8(c,21);let n=read32(cfg as *const u8,12);if generation==mmio8(c,21){count=n;break;}}
        count
    }else{u32::MAX};
    write32(p,0,1); // high device features
    if read32(p,4)&VERSION_1==0{write8(p,20,FAILED);return Err("modern virtio required");}
    // Only the context transport subset; do not negotiate blobs, Venus,
    // ring-index fences or arbitrary command submission.
    let negotiated=if offered&VIRGL!=0&&(1..=CAPSET_LIMIT as u32).contains(&capsets){
        offered&(VIRGL|CONTEXT_INIT)
    }else{0};
    write32(p,8,0);write32(p,12,negotiated);
    write32(p,8,1);write32(p,12,VERSION_1);
    write8(p,20,ACK|DRIVER|FEATURES_OK);
    if mmio8(c,20)&FEATURES_OK==0{return Err("virtio feature negotiation");}
    if read16(p,18)<1{return Err("virtio queues missing");}
    write16(p,16,0xffff); // no config MSI-X vector
    write16(p,22,0); // select controlq
    if read16(p,24)<QUEUE as u16||read16(p,28)!=0{return Err("virtio controlq unavailable");}
    let noff=u64::from(read16(p,30))*u64::from(notify.multiplier);
    let doorbell=map_cap(mapper,dev,notify,NOTIFY_WINDOW,noff,2)?;
    if doorbell&1!=0{return Err("unaligned virtio notify");}
    let dma=dma_span(mapper,ctrl(),PAGE)?;
    let pixels=dma_span(mapper,backing(),ALLOC_BYTES)?;
    let stage_pa=dma_span(mapper,staging(),STAGING_BYTES)?;
    unsafe{ptr::write_bytes(ctrl(),0,PAGE);ptr::write_bytes(backing(),0,ALLOC_BYTES);}
    write16(ctrl(),AVAIL,1); // suppress used notifications (polling)
    write16(p,24,QUEUE as u16);write16(p,26,0xffff);
    // 64-bit common-config addresses expressed as two 32-bit MMIO writes.
    for (off,pa) in [(32,dma),(40,dma+AVAIL as u64),(48,dma+USED as u64)]{
        write32(p,off,pa as u32);write32(p,off+4,(pa>>32)as u32);
    }
    fence(Ordering::SeqCst);write16(p,28,1);
    write8(p,20,ACK|DRIVER|FEATURES_OK|DRIVER_OK);
    let mut gpu=Gpu{common:c,notify:doorbell,dma,stage_pa,offered,negotiated,capsets,known:0,sets:[Capset::EMPTY;CAPSET_LIMIT],contexts:[Context::EMPTY;crate::scheduler::MAX],avail:0,used:0,fence_id:0,width:0,height:0,scanout:0,online:true,first:true,next:1,resources:[Resource::EMPTY;crate::scheduler::MAX]};
    if let Err(e)=gpu.prepare(pixels){gpu.quarantine();return Err(e);}
    if gpu.negotiated&VIRGL!=0{
        if let Err(e)=gpu.enumerate_capsets(){gpu.quarantine();return Err(e);}
    }
    Ok(gpu)
}
pub(crate) fn initialize(mapper:&mut Mapper){
    let _guard=IrqGuard::new();
    let Some(dev)=pci::find(0x1af4,0x1050)else{debug::write(b"AETHER VIRTIO GPU OPTIONAL DEVICE ABSENT\n");return;};
    match attach(mapper,dev){
        Ok(gpu)=>{
            let accelerated=gpu.negotiated&VIRGL!=0;
            unsafe{*GPU.0.get()=Some(gpu);}
            debug::write(b"AETHER VIRTIO GPU 2D DRIVER ONLINE\n");
            debug::write(b"AETHER GPU OFFSCREEN RESOURCE SERVICE ONLINE\n");
            if accelerated{debug::write(b"AETHER GPU VIRGL CONTEXT TRANSPORT ONLINE\n");}
            else{debug::write(b"AETHER GPU COMPUTE BACKEND UNAVAILABLE 2D ONLY\n");}
            debug::write(b"AETHER GPU SHADER EXECUTION NOT IMPLEMENTED\n");
        }
        Err(e)=>{debug::write(b"AETHER VIRTIO GPU UNAVAILABLE: ");debug::write(e.as_bytes());debug::write(b"\n");}
    }
}
/// Single trusted compositor owns source and backing. Scale nearest-neighbor
/// into the bounded resource; only kernel-generated 2D commands are submitted.
pub(crate) fn present(source:&[u32],w:usize,h:usize,dirty:Rect){
    if w==0||h==0||w.checked_mul(h)!=Some(source.len())||dirty.w<=0||dirty.h<=0{return;}
    let _guard=IrqGuard::new();
    let Some(g)=(unsafe{&mut *GPU.0.get()}).as_mut()else{return;};
    if !g.online{return;}
    let x0=(dirty.x.max(0)as usize*g.width/w).min(g.width);
    let y0=(dirty.y.max(0)as usize*g.height/h).min(g.height);
    let x1=((dirty.x+dirty.w).max(0)as usize*g.width).div_ceil(w).min(g.width);
    let y1=((dirty.y+dirty.h).max(0)as usize*g.height).div_ceil(h).min(g.height);
    if x0>=x1||y0>=y1{return;}
    for y in y0..y1{
        for x in x0..x1{
            let c=source[(y*h/g.height)*w+x*w/g.width];
            unsafe{backing().cast::<u32>().add(y*g.width+x).write(c&0xffffff);}
        }
    }
    fence(Ordering::SeqCst);
    let mut rect=[0;16];put32(&mut rect,0,x0 as u32);put32(&mut rect,4,y0 as u32);
    put32(&mut rect,8,(x1-x0)as u32);put32(&mut rect,12,(y1-y0)as u32);
    let offset=((y0*g.width+x0)*4)as u64;
    if let Err(e)=g.transfer(rect,offset).and_then(|()|g.flush(rect)){
        g.quarantine();debug::write(b"AETHER GPU PRESENT UNAVAILABLE: ");debug::write(e.as_bytes());debug::write(b"\n");
    }else if g.first{
        g.first=false;debug::write(b"AETHER GPU COMPOSITOR SCANOUT PASS\n");
    }
}


impl Gpu{
    fn resource_id(slot:usize)->u32{2+slot as u32}
    fn resource_create(&mut self,slot:usize,pid:u64,w:u64,h:u64)->Result<u64,i64>{
        if !(1..=128).contains(&w)||!(1..=128).contains(&h){return Err(-22);}
        if self.resources[slot].handle!=0{return Err(-16);}
        if self.next>=i64::MAX as u64{return Err(-75);}
        let mut body=[0;16];
        put32(&mut body,0,Self::resource_id(slot));put32(&mut body,4,2);
        put32(&mut body,8,w as u32);put32(&mut body,12,h as u32);
        self.command(0x0101,&body,OK_NODATA).map_err(|_|-5i64)?;
        let handle=self.next;self.next+=1;
        self.resources[slot]=Resource{pid,width:w as u32,height:h as u32,handle};
        debug::write(b"AETHER GPU OFFSCREEN RESOURCE CREATED\n");Ok(handle)
    }
    fn resource_upload(&mut self,slot:usize,src:u64,bytes:u64)->Result<u64,i64>{
        let r=self.resources[slot];
        let n=(r.width*r.height*4)as usize;
        if bytes!=n as u64||n>STAGING_BYTES{return Err(-22);}
        // CPU owns staging until ATTACH; do not retain or DMA a user VA.
        let data=unsafe{core::slice::from_raw_parts_mut(staging(),n)};
        if !crate::usercopy::read(src,data){return Err(-14);}
        let id=Self::resource_id(slot);
        let mut attach=[0;24];
        put32(&mut attach,0,id);put32(&mut attach,4,1);
        attach[8..16].copy_from_slice(&self.stage_pa.to_le_bytes());put32(&mut attach,16,n as u32);
        self.command(0x0106,&attach,OK_NODATA).map_err(|_|-5i64)?;
        let mut transfer=[0;32];
        put32(&mut transfer,8,r.width);put32(&mut transfer,12,r.height);
        put32(&mut transfer,24,id);
        self.command(0x0105,&transfer,OK_NODATA).map_err(|_|-5i64)?;
        let mut detach=[0;8];put32(&mut detach,0,id);
        self.command(0x0107,&detach,OK_NODATA).map_err(|_|-5i64)?;
        // Fence-confirmed detach: backing no longer owned by device.
        unsafe{ptr::write_bytes(staging(),0,n);}
        debug::write(b"AETHER GPU OFFSCREEN DMA TRANSFER PASS\n");
        Ok(bytes)
    }
    fn resource_close(&mut self,slot:usize)->Result<u64,i64>{
        let mut b=[0;8];put32(&mut b,0,Self::resource_id(slot));
        self.command(0x0102,&b,OK_NODATA).map_err(|_|-5i64)?;
        self.resources[slot]=Resource::EMPTY;
        debug::write(b"AETHER GPU OFFSCREEN RESOURCE RELEASED\n");Ok(0)
    }
}
/// Capability and resource status, independent of actual shader execution.
pub(crate) fn status()->(bool,u32,u32,usize,u32,usize,usize){
    let _g=IrqGuard::new();
    let Some(g)=(unsafe{&*GPU.0.get()}).as_ref()else{return (false,0,u32::MAX,0,0,0,0);};
    (g.online,g.offered,g.capsets,g.resources.iter().filter(|r|r.handle!=0).count(),g.negotiated,g.known,g.contexts.iter().filter(|c|c.handle!=0).count())
}
pub(crate) fn dispatch(slot:usize,op:u64,a:[u64;6])->u64{
    let _g=IrqGuard::new();
    let pid=crate::scheduler::user_pid(slot);
    if slot==0||slot>=crate::scheduler::MAX||pid==0{return (-13i64)as u64;}
    let result=(||->Result<u64,i64>{
        let Some(g)=(unsafe{&mut*GPU.0.get()}).as_mut()else{return Err(-19);};
        if !g.online{return Err(-19);}
        match op{
            42=>{
                if a[1]<32{return Err(-90);}
                // Version, online, offered features, negotiated features,
                // capset count (unknown = MAX), compute backend, max width/height.
                let mut wire=[0u8;32];
                for (i,v) in [1,1,g.offered,g.negotiated,g.capsets,0,128,128].into_iter().enumerate(){put32(&mut wire,i*4,v);}
                if !crate::usercopy::write(a[0],&wire){return Err(-14);}Ok(32)
            }
            43=>g.resource_create(slot,pid,a[0],a[1]),
            44|45=>{
                let r=g.resources[slot];
                if r.handle==0||r.handle!=a[0]||r.pid!=pid{return Err(-9);}
                if op==44{g.resource_upload(slot,a[1],a[2])}else{g.resource_close(slot)}
            }
            46=>g.capset_info(a[0],a[1],a[2]),
            47=>g.capset_data(a[0],a[1],a[2],a[3]),
            48=>g.context_create(slot,pid,a[0]),
            49=>{
                let c=g.contexts[slot];
                if c.handle==0||c.handle!=a[0]||c.pid!=pid{return Err(-9);}
                g.context_close(slot)
            }
            _=>Err(-38),
        }
    })();
    result.unwrap_or_else(|e|e as u64)
}
/// BSP deferred process reaping. If GPU failed, resources and all DMA backing
/// stay quarantined; no new resource IDs are submitted to that device.
pub(crate) fn release(slot:usize,pid:u64){
    let _g=IrqGuard::new();
    let Some(g)=(unsafe{&mut*GPU.0.get()}).as_mut()else{return;};
    if g.online&&g.contexts[slot].handle!=0&&g.contexts[slot].pid==pid{let _=g.context_close(slot);}
    if g.online&&g.resources[slot].handle!=0&&g.resources[slot].pid==pid{
        let _=g.resource_close(slot);
    }
}


impl Gpu{
    fn enumerate_capsets(&mut self)->Result<(),&'static str>{
        if self.capsets==0||self.capsets>CAPSET_LIMIT as u32{return Err("GPU capset count");}
        for index in 0..self.capsets{
            let mut b=[0;8];put32(&mut b,0,index);
            self.command(0x0108,&b,OK_CAPSET_INFO)?;
            let p=ctrl();
            let cap=Capset{id:read32(p,RESP+24),version:read32(p,RESP+28),size:read32(p,RESP+32)};
            if cap.id==0||cap.size==0||self.sets[..self.known].iter().any(|v|v.id==cap.id){
                return Err("GPU invalid capset metadata");
            }
            self.sets[self.known]=cap;self.known+=1;
        }
        debug::write(b"AETHER GPU CAPSET ENUMERATION PASS\n");
        Ok(())
    }
    fn capset_info(&self,index:u64,out:u64,capacity:u64)->Result<u64,i64>{
        if index>=self.known as u64{return Err(-2);}
        if capacity<12{return Err(-90);}
        let c=self.sets[index as usize];
        let mut wire=[0;12];put32(&mut wire,0,c.id);put32(&mut wire,4,c.version);put32(&mut wire,8,c.size);
        if !crate::usercopy::write(out,&wire){return Err(-14);}Ok(12)
    }
    fn capset_data(&mut self,id:u64,version:u64,out:u64,capacity:u64)->Result<u64,i64>{
        let cap=self.sets[..self.known].iter().copied().find(|c|u64::from(c.id)==id).ok_or(-2i64)?;
        if !matches!(cap.id,1|2)||version!=u64::from(cap.version){return Err(-22);}
        // This transport deliberately limits the blob to the reserved DMA page.
        if cap.size as usize>RESP_CAP-24||capacity<u64::from(cap.size){return Err(-90);}
        if !crate::memory::vmm::user_access(out,u64::from(cap.size),true){return Err(-14);}
        let mut b=[0;8];put32(&mut b,0,cap.id);put32(&mut b,4,version as u32);
        let n=self.exchange(0x0109,0,&b,OK_CAPSET,25).map_err(|_|-5i64)?-24;
        if n>cap.size as usize{self.quarantine();return Err(-5);}
        let mut data=[0u8;RESP_CAP-24];
        for (i,v) in data[..n].iter_mut().enumerate(){*v=unsafe{ptr::read_volatile(ctrl().add(RESP+24+i))};}
        if !crate::usercopy::write(out,&data[..n]){return Err(-14);}
        debug::write(b"AETHER GPU CAPSET DATA RECEIVED\n");Ok(n as u64)
    }
    fn context_create(&mut self,slot:usize,pid:u64,capset:u64)->Result<u64,i64>{
        if self.negotiated&VIRGL==0{return Err(-95);}
        if self.contexts[slot].handle!=0{return Err(-16);}
        if self.next>=i64::MAX as u64{return Err(-75);}
        // Only VirGL family. Venus needs blob and Vulkan protocol support.
        let supported=|id:u64|self.sets[..self.known].iter().any(|c|u64::from(c.id)==id);
        if capset==0{
            if !supported(1)&&!supported(2){return Err(-95);}
            // Avoid an ambiguous device-selected default on mixed backends.
            if self.sets[..self.known].iter().any(|c|c.id!=1&&c.id!=2){return Err(-95);}
        }else if !matches!(capset,1|2)||self.negotiated&CONTEXT_INIT==0||!supported(capset){return Err(-95);}
        let mut b=[0u8;72];let name=b"AETHER-VIRGL";
        put32(&mut b,0,name.len()as u32);put32(&mut b,4,capset as u32);
        b[8..8+name.len()].copy_from_slice(name);
        self.exchange(0x0200,1+slot as u32,&b,OK_NODATA,24).map_err(|_|-5i64)?;
        let handle=self.next;self.next+=1;
        self.contexts[slot]=Context{pid,handle};
        debug::write(b"AETHER GPU VIRGL CONTEXT CREATED\n");Ok(handle)
    }
    fn context_close(&mut self,slot:usize)->Result<u64,i64>{
        self.exchange(0x0201,1+slot as u32,&[],OK_NODATA,24).map_err(|_|-5i64)?;
        self.contexts[slot]=Context::EMPTY;
        debug::write(b"AETHER GPU VIRGL CONTEXT DESTROYED\n");Ok(0)
    }
}
/// Trusted terminal owns a separate context slot (0). No shader submission.
pub(crate) fn shell_context(open:bool)->Result<u64,i64>{
    let _g=IrqGuard::new();
    let Some(g)=(unsafe{&mut*GPU.0.get()}).as_mut()else{return Err(-19);};
    if !g.online{return Err(-19);}
    if open{
        let capset=if g.negotiated&CONTEXT_INIT!=0{
            if g.sets[..g.known].iter().any(|v|v.id==2){2}else{1}
        }else{0};
        g.context_create(0,0,capset)
    }else{
        if g.contexts[0].handle==0{return Err(-9);}
        g.context_close(0)
    }
}
pub(crate) fn shell_capset(index:usize)->Option<(u32,u32,u32)>{
    let _g=IrqGuard::new();
    let g=(unsafe{&*GPU.0.get()}).as_ref()?;
    if !g.online||index>=g.known{return None;}
    let c=g.sets[index];Some((c.id,c.version,c.size))
}
