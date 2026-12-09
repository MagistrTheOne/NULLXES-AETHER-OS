//! VirtIO 1.x GPU, modern PCI transport, kernel-owned 2D resource.
//! One fixed DMA backing store; deferred scanout and synchronous compute share controlq.
//! Optional VIRGL context transport and fixed renderer operations.
//! No raw user submissions, IOMMU, or native physical GPU support.
use core::{cell::UnsafeCell,ptr,sync::atomic::{fence,Ordering}};
use crate::{debug,graphics::Rect,memory::vmm::Mapper,pci::{self,Bar,Device},scheduler::IrqGuard};
#[path="gpu_tensor.rs"]
mod tensor;
pub(crate) use tensor::{tensor_dispatch,tensor_poll,tensor_pending,shell_buffer,shell_submit,shell_job,shell_tensor_status,shell_cancel,shell_fp,shell_fp_integer,shell_batch,shell_dot_batch};

const PAGE:usize=4096;
const WIDTH:usize=2560;
const HEIGHT:usize=1440;
const PIXEL_BYTES:usize=WIDTH*HEIGHT*4;
const ALLOC_BYTES:usize=PIXEL_BYTES.div_ceil(PAGE)*PAGE;
const QUEUE:usize=8;
const AVAIL:usize=128;
const USED:usize=256;
const REQ:usize=512;
const CTRL_BYTES:usize=2*PAGE;
const RESP:usize=PAGE;
const RESP_CAP:usize=CTRL_BYTES-RESP;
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
struct Control([u8;CTRL_BYTES]);
#[repr(C,align(4096))]
struct Backing([u8;ALLOC_BYTES]);
static mut CONTROL:Control=Control([0;CTRL_BYTES]);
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
const PRESENT_CAP:usize=32;
const EMPTY_RECT:Rect=Rect{x:0,y:0,w:0,h:0};
struct Present {
    pending:[Rect;PRESENT_CAP],len:usize,rect:[u8;16],
    phase:u8,deadline:u64,submitted:u64,completed:u64,coalesced:u64,sync_waits:u64,
}
impl Present{
    const fn new()->Self{Self{pending:[EMPTY_RECT;PRESENT_CAP],len:0,rect:[0;16],phase:0,deadline:0,submitted:0,completed:0,coalesced:0,sync_waits:0}}
    fn add(&mut self,mut r:Rect,bounds:Rect){
        r=r.intersect(bounds);if r.w<=0||r.h<=0{return;}
        let mut i=0;
        while i<self.len{
            let overlap=r.intersect(self.pending[i]);
            if overlap.w>0&&overlap.h>0{
                r=r.union(self.pending[i]);self.len-=1;self.pending[i]=self.pending[self.len];i=0;
                self.coalesced=self.coalesced.saturating_add(1);
            }else{i+=1;}
        }
        // Under sustained input bound queued work; latest software frame
        // is authoritative, so replacing pending rectangles is safe.
        if self.len==PRESENT_CAP{self.pending[0]=bounds;self.len=1;self.coalesced=self.coalesced.saturating_add(1);}
        else{self.pending[self.len]=r;self.len+=1;}
    }
    fn pop(&mut self)->Option<Rect>{
        if self.len==0{return None;}
        let r=self.pending[0];self.pending.copy_within(1..self.len,0);self.len-=1;Some(r)
    }
}
struct Gpu{present:Present,tensor:tensor::Engine,compute_verified:bool,common:u64,notify:u64,dma:u64,stage_pa:u64,offered:u32,negotiated:u32,capsets:u32,known:usize,sets:[Capset;CAPSET_LIMIT],contexts:[Context;crate::scheduler::MAX],avail:u16,used:u16,fence_id:u64,width:usize,height:usize,scanout:u32,online:bool,first:bool,next:u64,resources:[Resource;crate::scheduler::MAX]}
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
        // Legacy synchronous compute/resource users share one descriptor
        // pair. Retire an outstanding scanout command before reusing it.
        if matches!(self.present.phase,1|3){
            self.present.sync_waits=self.present.sync_waits.saturating_add(1);
            self.wait_exchange(OK_NODATA,24)?;
            self.present_advance();
        }
        if !(24..=RESP_CAP).contains(&minimum){return Err("GPU response bounds");}
        self.begin_exchange(kind,ctx,body)?;
        self.wait_exchange(expected,minimum)
    }
    fn begin_exchange(&mut self,kind:u32,ctx:u32,body:&[u8])->Result<(),&'static str>{
        if !self.online||body.len()>RESP-REQ-24||self.avail!=self.used{return Err("GPU command bounds/offline/busy");}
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
        Ok(())
    }
    fn wait_exchange(&mut self,expected:u32,minimum:usize)->Result<usize,&'static str>{
        if !until(||read16(ctrl(),USED+2)!=self.used){self.quarantine();return Err("GPU fence timeout");}
        self.finish_exchange(expected,minimum)
    }
    fn finish_exchange(&mut self,expected:u32,minimum:usize)->Result<usize,&'static str>{
        let p=ctrl();
        if read16(p,USED+2)==self.used{return Err("GPU completion not ready");}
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
        self.scanout=index as u32;
        // Match the compositor's actual pixel grid; do not shrink it to 800x600.
        let (w,h)=crate::graphics::display().map_or((w,h),|d|(d.width as usize,d.height as usize));
        self.width=w.min(WIDTH);self.height=h.min(HEIGHT);
        debug::write(b"AETHER GPU NATIVE RESOLUTION SCANOUT\n");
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
    let dma=dma_span(mapper,ctrl(),CTRL_BYTES)?;
    let pixels=dma_span(mapper,backing(),ALLOC_BYTES)?;
    let stage_pa=dma_span(mapper,staging(),STAGING_BYTES)?;
    let tensor_pa=dma_span(mapper,tensor::backing_ptr(),tensor::BACKING_BYTES)?;
    let weight_pa=dma_span(mapper,tensor::weight_ptr(),tensor::WEIGHT_BYTES)?;
    unsafe{ptr::write_bytes(ctrl(),0,CTRL_BYTES);ptr::write_bytes(backing(),0,ALLOC_BYTES);}
    write16(ctrl(),AVAIL,1); // suppress used notifications (polling)
    write16(p,24,QUEUE as u16);write16(p,26,0xffff);
    // 64-bit common-config addresses expressed as two 32-bit MMIO writes.
    for (off,pa) in [(32,dma),(40,dma+AVAIL as u64),(48,dma+USED as u64)]{
        write32(p,off,pa as u32);write32(p,off+4,(pa>>32)as u32);
    }
    fence(Ordering::SeqCst);write16(p,28,1);
    write8(p,20,ACK|DRIVER|FEATURES_OK|DRIVER_OK);
    let mut gpu=Gpu{present:Present::new(),tensor:tensor::Engine::new(tensor_pa,weight_pa),compute_verified:false,common:c,notify:doorbell,dma,stage_pa,offered,negotiated,capsets,known:0,sets:[Capset::EMPTY;CAPSET_LIMIT],contexts:[Context::EMPTY;crate::scheduler::MAX],avail:0,used:0,fence_id:0,width:0,height:0,scanout:0,online:true,first:true,next:1,resources:[Resource::EMPTY;crate::scheduler::MAX]};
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
            debug::write(b"AETHER VIRTIO GPU 2D DRIVER ONLINE\nAETHER GPU ASYNC PRESENT QUEUE ONLINE\n");
            debug::write(b"AETHER GPU OFFSCREEN RESOURCE SERVICE ONLINE\n");
            if accelerated{debug::write(b"AETHER GPU VIRGL CONTEXT TRANSPORT ONLINE\n");}
            else{debug::write(b"AETHER GPU COMPUTE BACKEND UNAVAILABLE 2D ONLY\n");}
            if accelerated{debug::write(b"AETHER GPU BOUNDED RENDERER SERVICE ONLINE\n");debug::write(b"AETHER GPU TENSOR QUEUE SERVICE ONLINE\n");}
            else{debug::write(b"AETHER GPU SHADER EXECUTION UNAVAILABLE\n");}
        }
        Err(e)=>{debug::write(b"AETHER VIRTIO GPU UNAVAILABLE: ");debug::write(e.as_bytes());debug::write(b"\n");}
    }
}
/// Software framebuffer remains authoritative. Queue only damage metadata;
/// no pointer into the compositor is retained, no fence is awaited here.
pub(crate) fn present(source:&[u32],w:usize,h:usize,dirty:Rect){
    if w==0||h==0||w.checked_mul(h)!=Some(source.len())||dirty.w<=0||dirty.h<=0{return;}
    let _guard=IrqGuard::new();
    let Some(g)=(unsafe{&mut *GPU.0.get()}).as_mut()else{return;};
    if !g.online{return;}
    let x0=(dirty.x.max(0)as usize*g.width/w).min(g.width);
    let y0=(dirty.y.max(0)as usize*g.height/h).min(g.height);
    let x1=((dirty.x+dirty.w).max(0)as usize*g.width).div_ceil(w).min(g.width);
    let y1=((dirty.y+dirty.h).max(0)as usize*g.height/h).div_ceil(h).min(g.height);
    if x0>=x1||y0>=y1{return;}
    g.present.add(Rect{x:x0 as i32,y:y0 as i32,w:(x1-x0)as i32,h:(y1-y0)as i32},
        Rect{x:0,y:0,w:g.width as i32,h:g.height as i32});
}
impl Gpu{
    fn present_advance(&mut self){
        if self.present.phase==1{self.present.phase=2;}
        else if self.present.phase==3{
            self.present.phase=0;self.present.completed=self.present.completed.saturating_add(1);
            if self.first{self.first=false;debug::write(b"AETHER GPU COMPOSITOR SCANOUT PASS\n");}
        }
    }
    fn poll_scanout(&mut self,source:&[u32],w:usize,h:usize,now:u64)->Result<(),&'static str>{
        // One hardware command owns the control DMA descriptors at a time.
        // Backing is immutable from transfer publication until flush completion.
        // Complete already-ready work without spinning, bounded per idle pass.
        for _ in 0..8{
            if matches!(self.present.phase,1|3){
                if read16(ctrl(),USED+2)==self.used{
                    if now.wrapping_sub(self.present.deadline)<(1u64<<63){return Err("GPU async present timeout");}
                    return Ok(());
                }
                self.finish_exchange(OK_NODATA,24)?;self.present_advance();
            }
            if self.present.phase==2{
                let mut b=[0;24];b[..16].copy_from_slice(&self.present.rect);put32(&mut b,16,RESOURCE);
                self.begin_exchange(0x0104,0,&b)?;
                self.present.phase=3;self.present.deadline=now.wrapping_add(200);
                continue;
            }
            let Some(r)=self.present.pop()else{return Ok(());};
            let (x0,y0,x1,y1)=(r.x as usize,r.y as usize,(r.x+r.w)as usize,(r.y+r.h)as usize);
            if w==self.width&&h==self.height{
                for y in y0..y1{
                    unsafe{ptr::copy_nonoverlapping(source.as_ptr().add(y*w+x0),backing().cast::<u32>().add(y*w+x0),x1-x0);}
                }
            }else{
                for y in y0..y1{for x in x0..x1{
                    let c=source[(y*h/self.height)*w+x*w/self.width];
                    unsafe{backing().cast::<u32>().add(y*self.width+x).write(c&0xffffff);}
                }}
            }
            let mut rect=[0;16];put32(&mut rect,0,x0 as u32);put32(&mut rect,4,y0 as u32);
            put32(&mut rect,8,(x1-x0)as u32);put32(&mut rect,12,(y1-y0)as u32);
            let mut b=[0;32];b[..16].copy_from_slice(&rect);
            b[16..24].copy_from_slice(&(((y0*self.width+x0)*4)as u64).to_le_bytes());put32(&mut b,24,RESOURCE);
            self.begin_exchange(0x0105,0,&b)?;
            self.present.rect=rect;self.present.phase=1;self.present.deadline=now.wrapping_add(200);
            self.present.submitted=self.present.submitted.saturating_add(1);
        }
        Ok(())
    }
}
pub(crate) fn poll_present(source:&[u32],w:usize,h:usize){
    if w==0||h==0||w.checked_mul(h)!=Some(source.len()){return;}
    let _g=IrqGuard::new();
    let Some(g)=(unsafe{&mut *GPU.0.get()}).as_mut()else{return;};
    if !g.online{return;}
    if let Err(e)=g.poll_scanout(source,w,h,crate::timer::ticks()){
        g.quarantine();debug::write(b"AETHER GPU ASYNC PRESENT UNAVAILABLE: ");debug::write(e.as_bytes());debug::write(b"\n");
    }
}
pub(crate) fn present_pending()->bool{
    let _g=IrqGuard::new();
    (unsafe{&*GPU.0.get()}).as_ref().is_some_and(|g|g.online&&(g.present.len!=0||g.present.phase!=0))
}
pub(crate) fn present_stats()->Option<(usize,u8,u64,u64,u64,u64)>{
    let _g=IrqGuard::new();
    let g=(unsafe{&*GPU.0.get()}).as_ref()?;
    Some((g.present.len,g.present.phase,g.present.submitted,g.present.completed,g.present.coalesced,g.present.sync_waits))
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
                for (i,v) in [1,1,g.offered,g.negotiated,g.capsets,u32::from(g.compute_verified),128,128].into_iter().enumerate(){put32(&mut wire,i*4,v);}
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
            50=>{
                if a[0]>7||a[2]<1024{return Err(-22);}
                if !crate::memory::vmm::user_access(a[1],1024,true){return Err(-14);}
                let pixels=g.clear_target(a[0]as u32)?;
                if !crate::usercopy::write(a[1],&pixels){return Err(-14);}Ok(1024)
            }
            51=>{
                if a[1]<32||a[3]<16{return Err(-90);}
                if !crate::memory::vmm::user_access(a[2],16,true){return Err(-14);}
                let mut input=[0u8;32];if !crate::usercopy::read(a[0],&mut input){return Err(-14);}
                let mut words=[0u32;8];for (i,v) in words.iter_mut().enumerate(){*v=u32::from_le_bytes(input[i*4..i*4+4].try_into().unwrap());}
                let values=g.add4(words)?;let mut output=[0u8;16];
                for (i,v) in values.into_iter().enumerate(){put32(&mut output,i*4,v);}
                if !crate::usercopy::write(a[2],&output){return Err(-14);}Ok(16)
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
    g.tensor_release(slot,pid);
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


// The scratch resource/context IDs live outside the persistent slot ranges.
// One bounded operation at a time on BSP, with IF=0. A failed fence quarantines
// the whole device and its permanent DMA buffers; no ambiguous ID reuse.
const SCRATCH:u32=0x1000;
const SCRATCH_CTX:u32=0x1000;
const SURFACE:u32=1;
const SHADER:u32=2;
const FORMAT_BGRA8:u32=1;
const FORMAT_R8:u32=64;
const RENDER_TARGET:u32=2;
const SHADER_BUFFER:u32=1<<14;
const COMPUTE_STAGE:u32=5;
const SIDE:u32=16;
const TILE_BYTES:usize=1024;
const ADD_BYTES:usize=48;

// VirGL2 append-only capability layout: v1 308 bytes, then v2 fields.
// These offsets are from virgl_hw.h; never cast a variable wire blob to a
// native struct or read beyond its returned length.
const CAPS_RENDER_MASK:usize=68;
// virgl_caps_v1: max_version + 4*64-byte format masks + 12 u32.
const CAPS_V1_BYTES:usize=308;
const CAPS_GLSL:usize=264;
// virgl_caps_v2 begins immediately after v1; all preceding fields
// are 32-bit words. 388 is shader_buffer_offset_alignment, not flags.
const CAPS_FEATURES:usize=CAPS_V1_BYTES+21*4;
const CAPS_SSBO:usize=CAPS_FEATURES+10*4;
const CAPS_INVOCATIONS:usize=CAPS_SSBO+5*4;
const CAPS_GRID:usize=CAPS_INVOCATIONS+2*4;
const CAPS_BLOCK:usize=CAPS_GRID+3*4;
const CAPS_RENDERER:usize=696;
const CAPS_RENDERER_BYTES:usize=64;
const CAP_BARRIER:u32=1<<6;
const CAP_COMPUTE:u32=1<<7;
#[derive(Clone,Copy)]
pub(crate) struct RendererCaps{
    pub render:bool,pub compute:bool,pub id:u32,pub version:u32,pub bytes:usize,
    pub glsl:u32,pub flags:u32,pub ssbo:u32,pub invocations:u32,
    pub grid:[u32;3],pub block:[u32;3],pub full_compute_fields:bool,
    name:[u8;CAPS_RENDERER_BYTES],name_len:usize,
}
impl RendererCaps{
    pub(crate) fn renderer(&self)->&[u8]{
        if self.name_len==0{b"not reported"}else{&self.name[..self.name_len]}
    }
    fn report(&self){
        use core::fmt::{self,Write};
        struct Log;
        impl Write for Log{
            fn write_str(&mut self,s:&str)->fmt::Result{debug::write(s.as_bytes());Ok(())}
        }
        let mut l=Log;
        let _=writeln!(l,"AETHER VIRGL CAPSET ID {} VERSION {} BYTES {} GLSL {}",self.id,self.version,self.bytes,self.glsl);
        debug::write(b"AETHER VIRGL RENDERER: ");debug::write(self.renderer());debug::write(b"\n");
        let _=writeln!(l,"AETHER VIRGL CAPS FLAGS 0x{:08x} SSBO {} INVOCATIONS {}",self.flags,self.ssbo,self.invocations);
        let _=writeln!(l,"AETHER VIRGL GRID {} {} {} BLOCK {} {} {}",self.grid[0],self.grid[1],self.grid[2],self.block[0],self.block[1],self.block[2]);
        let _=writeln!(l,"AETHER VIRGL COMPUTE FIELDS {} BARRIER {} SHADER {} ELIGIBLE {}",self.full_compute_fields,self.flags&CAP_BARRIER!=0,self.flags&CAP_COMPUTE!=0,self.compute);
    }
}
struct Encoder{bytes:[u8;2048],len:usize}
impl Encoder{
    fn new()->Self{Self{bytes:[0;2048],len:0}}
    fn word(&mut self,v:u32)->Result<(),i64>{
        if self.len+4>self.bytes.len(){return Err(-90);}
        put32(&mut self.bytes,self.len,v);self.len+=4;Ok(())
    }
    fn header(&mut self,op:u8,obj:u8,words:usize)->Result<(),i64>{
        if words>u16::MAX as usize||self.len+4+words*4>self.bytes.len(){return Err(-90);}
        self.word(u32::from(op)|(u32::from(obj)<<8)|((words as u32)<<16))
    }
    fn cmd(&mut self,op:u8,obj:u8,words:&[u32])->Result<(),i64>{
        self.header(op,obj,words.len())?;
        for &v in words{self.word(v)?;}Ok(())
    }
    fn shader(&mut self,text:&[u8])->Result<(),i64>{self.shader_handle(SHADER,text)}
    fn shader_handle(&mut self,handle:u32,text:&[u8])->Result<(),i64>{
        if text.is_empty()||text.last()!=Some(&0){return Err(-22);}
        let words=text.len().div_ceil(4);
        self.header(1,4,5+words)?;
        // Shader handle, stage, total text length, token capacity, local memory.
        for v in [handle,COMPUTE_STAGE,text.len()as u32,if text.len()>800{1024}else{256},0]{self.word(v)?;}
        self.bytes[self.len..self.len+text.len()].copy_from_slice(text);
        self.len+=words*4;Ok(())
    }
}
const ADD_SHADER:&[u8]=b"COMP\n\
PROPERTY CS_FIXED_BLOCK_WIDTH 1\n\
PROPERTY CS_FIXED_BLOCK_HEIGHT 1\n\
PROPERTY CS_FIXED_BLOCK_DEPTH 1\n\
DCL BUFFER[0]\n\
DCL TEMP[0..2]\n\
IMM[0] UINT32 {0, 16, 32, 0}\n\
LOAD TEMP[0], BUFFER[0], IMM[0].xxxx\n\
LOAD TEMP[1], BUFFER[0], IMM[0].yyyy\n\
UADD TEMP[2], TEMP[0], TEMP[1]\n\
STORE BUFFER[0].xyzw, IMM[0].zzzz, TEMP[2]\n\
END\n\0";

impl Gpu{
    fn renderer_caps(&mut self)->Result<RendererCaps,i64>{
        if !self.online||self.negotiated&VIRGL==0{return Err(-95);}
        let cap=self.sets[..self.known].iter().copied().find(|c|c.id==2)
            .or_else(||self.sets[..self.known].iter().copied().find(|c|c.id==1)).ok_or(-95i64)?;
        if cap.size as usize>RESP_CAP-24||cap.size<72{return Err(-95);}
        let mut b=[0;8];put32(&mut b,0,cap.id);put32(&mut b,4,cap.version);
        let len=self.exchange(0x0109,0,&b,OK_CAPSET,24+cap.size as usize).map_err(|_|-5i64)?-24;
        if len!=cap.size as usize{self.quarantine();return Err(-5);}
        // Bounds are checked against the actual fenced response, not the
        // maximum possible struct size. Old hosts may omit the tail.
        let field=|offset:usize|if offset+4<=len{read32(ctrl(),RESP+24+offset)}else{0};
        let render=field(CAPS_RENDER_MASK)&(1<<FORMAT_BGRA8)!=0;
        let v2=|offset:usize|if cap.id==2{field(offset)}else{0};
        let flags=v2(CAPS_FEATURES);
        let ssbo=v2(CAPS_SSBO);
        let invocations=v2(CAPS_INVOCATIONS);
        let grid=core::array::from_fn(|i|v2(CAPS_GRID+i*4));
        let block=core::array::from_fn(|i|v2(CAPS_BLOCK+i*4));
        let full_compute_fields=cap.id==2&&len>=CAPS_BLOCK+12;
        let compute=full_compute_fields&&flags&(CAP_BARRIER|CAP_COMPUTE)==(CAP_BARRIER|CAP_COMPUTE)
            &&ssbo>0&&invocations>0&&grid.iter().all(|&x|x>0)&&block.iter().all(|&x|x>0);
        let mut name=[0u8;CAPS_RENDERER_BYTES];let mut name_len=0;
        if cap.id==2&&len>=CAPS_RENDERER+CAPS_RENDERER_BYTES{
            for i in 0..name.len(){
                let b=unsafe{ptr::read_volatile(ctrl().add(RESP+24+CAPS_RENDERER+i))};
                if b==0{break;}
                name[i]=if (32..=126).contains(&b){b}else{b'?'};
                name_len+=1;
            }
        }
        Ok(RendererCaps{render,compute,id:cap.id,version:cap.version,bytes:len,
            glsl:field(CAPS_GLSL),flags,ssbo,invocations,grid,block,full_compute_fields,name,name_len})
    }
    fn scratch_create(&mut self,target:u32,format:u32,bind:u32,w:u32,h:u32,bytes:usize)->Result<(),i64>{
        if bytes==0||bytes>STAGING_BYTES{return Err(-22);}
        let has2=self.sets[..self.known].iter().any(|c|c.id==2);
        let capset=if self.negotiated&CONTEXT_INIT!=0{if has2{2}else{1}}
            else if self.sets[..self.known].iter().all(|c|matches!(c.id,1|2)){0}else{return Err(-95);};
        let name=b"AETHER-RENDER";
        let mut context=[0u8;72];put32(&mut context,0,name.len()as u32);put32(&mut context,4,capset);
        context[8..8+name.len()].copy_from_slice(name);
        self.exchange(0x0200,SCRATCH_CTX,&context,OK_NODATA,24).map_err(|_|-5i64)?;
        // RESOURCE_CREATE_3D: single level, single layer, no MSAA.
        let mut resource=[0u8;48];
        for (i,v) in [SCRATCH,target,format,bind,w,h,1,1,0,0,0,0].into_iter().enumerate(){put32(&mut resource,4*i,v);}
        self.exchange(0x0204,SCRATCH_CTX,&resource,OK_NODATA,24).map_err(|_|-5i64)?;
        let mut attach=[0;24];put32(&mut attach,0,SCRATCH);put32(&mut attach,4,1);
        attach[8..16].copy_from_slice(&self.stage_pa.to_le_bytes());put32(&mut attach,16,bytes as u32);
        self.command(0x0106,&attach,OK_NODATA).map_err(|_|-5i64)?;
        let mut ctxres=[0;8];put32(&mut ctxres,0,SCRATCH);
        self.exchange(0x0202,SCRATCH_CTX,&ctxres,OK_NODATA,24).map_err(|_|-5i64)?;
        Ok(())
    }
    fn scratch_destroy(&mut self)->Result<(),i64>{
        let mut r=[0;8];put32(&mut r,0,SCRATCH);
        // Destroy the context first so bound surfaces/shaders release their
        // renderer references; then detach the guest backing and unref resource.
        self.exchange(0x0201,SCRATCH_CTX,&[],OK_NODATA,24).map_err(|_|-5i64)?;
        self.command(0x0107,&r,OK_NODATA).map_err(|_|-5i64)?;
        self.command(0x0102,&r,OK_NODATA).map_err(|_|-5i64)?;
        unsafe{ptr::write_bytes(staging(),0,STAGING_BYTES);}
        Ok(())
    }
    fn scratch_submit(&mut self,encoder:&Encoder)->Result<(),i64>{
        if encoder.len==0||encoder.len%4!=0{return Err(-22);}
        let mut body=[0u8;2056];put32(&mut body,0,encoder.len as u32);
        body[8..8+encoder.len].copy_from_slice(&encoder.bytes[..encoder.len]);
        self.exchange(0x0207,SCRATCH_CTX,&body[..8+encoder.len],OK_NODATA,24).map_err(|_|-5i64)?;
        Ok(())
    }
    fn scratch_transfer(&mut self,to_host:bool,w:u32,h:u32,stride:u32)->Result<(),i64>{
        let mut body=[0;48];
        // x/y/z=0, box extent, offset=0, resource, level=0, row/layer pitch.
        put32(&mut body,12,w);put32(&mut body,16,h);put32(&mut body,20,1);
        put32(&mut body,32,SCRATCH);put32(&mut body,40,stride);put32(&mut body,44,stride*h);
        fence(Ordering::SeqCst);
        self.exchange(if to_host{0x0205}else{0x0206},SCRATCH_CTX,&body,OK_NODATA,24).map_err(|_|-5i64)?;
        fence(Ordering::SeqCst);Ok(())
    }
    fn clear_target(&mut self,rgb:u32)->Result<[u8;TILE_BYTES],i64>{
        if rgb>7{return Err(-22);}
        if !self.renderer_caps()?.render{return Err(-95);}
        // Exact endpoint colors 0 and 1, expressed as IEEE-754 bits.
        let one=0x3f800000u32;
        let mut enc=Encoder::new();
        enc.cmd(1,8,&[SURFACE,SCRATCH,FORMAT_BGRA8,0,0])?;
        enc.cmd(5,0,&[1,0,SURFACE])?;
        enc.cmd(7,0,&[4,if rgb&1!=0{one}else{0},if rgb&2!=0{one}else{0},if rgb&4!=0{one}else{0},one,0,0,0])?;
        self.scratch_create(2,FORMAT_BGRA8,RENDER_TARGET,SIDE,SIDE,TILE_BYTES)?;
        // Seed the actual texture with a deliberately different pattern,
        // preventing a skipped clear from appearing successful.
        unsafe{ptr::write_bytes(staging(),0xa5,TILE_BYTES);}
        self.scratch_transfer(true,SIDE,SIDE,SIDE*4)?;
        self.scratch_submit(&enc)?;
        unsafe{ptr::write_bytes(staging(),0x5a,TILE_BYTES);}
        self.scratch_transfer(false,SIDE,SIDE,SIDE*4)?;
        let mut out=[0u8;TILE_BYTES];
        for (i,v) in out.iter_mut().enumerate(){*v=unsafe{ptr::read_volatile(staging().add(i))};}
        self.scratch_destroy()?;
        let expected=[if rgb&4!=0{255}else{0},if rgb&2!=0{255}else{0},if rgb&1!=0{255}else{0},255];
        if !out.chunks_exact(4).all(|p|p==expected){debug::write(b"AETHER GPU RENDER READBACK MISMATCH\n");return Err(-5);}
        debug::write(b"AETHER GPU RENDER CLEAR READBACK PASS\n");Ok(out)
    }
    fn add4(&mut self,words:[u32;8])->Result<[u32;4],i64>{
        self.compute_verified=false;
        let caps=self.renderer_caps()?;
        if !caps.compute{caps.report();debug::write(b"AETHER GPU COMPUTE CAPABILITIES REJECTED\n");return Err(-95);}
        let mut enc=Encoder::new();
        enc.shader(ADD_SHADER)?;
        enc.cmd(31,0,&[SHADER,COMPUTE_STAGE])?;
        enc.cmd(34,0,&[COMPUTE_STAGE,0,0,ADD_BYTES as u32,SCRATCH])?;
        enc.cmd(37,0,&[1,1,1,1,1,1,0,0])?;
        enc.cmd(36,0,&[0xfff])?;
        let mut expected=[0u32;4];let mut wire=[0u8;ADD_BYTES];
        for (i,v) in words.into_iter().enumerate(){put32(&mut wire,i*4,v);}
        for i in 0..4{expected[i]=words[i].wrapping_add(words[i+4]);put32(&mut wire,32+i*4,!expected[i]);}
        self.scratch_create(0,FORMAT_R8,SHADER_BUFFER,ADD_BYTES as u32,1,ADD_BYTES)?;
        unsafe{ptr::copy_nonoverlapping(wire.as_ptr(),staging(),ADD_BYTES);}
        self.scratch_transfer(true,ADD_BYTES as u32,1,ADD_BYTES as u32)?;
        self.scratch_submit(&enc)?;
        // Poison readback memory, including result lanes, with values that
        // cannot equal the expected output. CPU never writes the result here.
        unsafe{ptr::write_bytes(staging(),0xa5,ADD_BYTES);}
        for i in 0..4{write32(staging(),32+i*4,!expected[i]);}
        self.scratch_transfer(false,ADD_BYTES as u32,1,ADD_BYTES as u32)?;
        let mut out=[0u32;4];
        let input_ok=(0..8).all(|i|read32(staging(),i*4)==words[i]);
        for (i,v) in out.iter_mut().enumerate(){*v=read32(staging(),32+i*4);}
        self.scratch_destroy()?;
        if !input_ok||out!=expected{debug::write(b"AETHER GPU COMPUTE READBACK MISMATCH\n");return Err(-5);}
        self.compute_verified=true;
        debug::write(b"AETHER GPU COMPUTE SHADER ADD4 READBACK PASS\n");
        Ok(out)
    }
}
pub(crate) fn shell_features()->Result<RendererCaps,i64>{
    let _g=IrqGuard::new();
    let g=(unsafe{&mut*GPU.0.get()}).as_mut().ok_or(-19i64)?;
    let c=g.renderer_caps()?;c.report();Ok(c)
}
pub(crate) fn shell_clear()->Result<u32,i64>{
    let _g=IrqGuard::new();
    let g=(unsafe{&mut*GPU.0.get()}).as_mut().ok_or(-19i64)?;
    let p=g.clear_target(2)?;
    Ok(u32::from_le_bytes(p[..4].try_into().unwrap()))
}
pub(crate) fn shell_add(words:[u32;8])->Result<[u32;4],i64>{
    let _g=IrqGuard::new();
    let g=(unsafe{&mut*GPU.0.get()}).as_mut().ok_or(-19i64)?;
    g.add4(words)
}
pub(crate) fn compute_verified()->bool{
    let _g=IrqGuard::new();
    (unsafe{&*GPU.0.get()}).as_ref().is_some_and(|g|g.online&&g.compute_verified)
}
