//! Intel 82574L / QEMU e1000e, legacy DMA descriptors, polled RX/TX.
//! Kernel-only IPv4 stack, local QEMU network policy; no raw user sockets.
use core::{cell::UnsafeCell,ptr,sync::atomic::{fence,Ordering}};
use crate::{debug,memory::vmm::Mapper,pci::{self,Bar},scheduler::IrqGuard};
const MMIO:u64=0x5100_0000;
const SPAN:u64=0x20000;
const PAGE:usize=4096;
const N:usize=8;
const BUF:usize=2048;
const RX_RING:usize=0;
const TX_RING:usize=1;
const RX_BUF:usize=2;
const TX_BUF:usize=6;
const PAGES:usize=10;
const LIMIT:usize=200_000;
const LOCAL:[u8;4]=[10,0,2,15];
const GATEWAY:[u8;4]=[10,0,2,2];
#[repr(C,align(4096))]
struct Page([u8;PAGE]);
static mut DMA:[Page;PAGES]=[const{Page([0;PAGE])};PAGES];
struct Nic{base:u64,mac:[u8;6],rx:usize,tx:usize,online:bool,sent:bool,arp_seen:bool,link:bool,arp_deadline:u64,dropped:u64,stack:crate::netstack::Stack}
struct Global(UnsafeCell<Option<Nic>>);
unsafe impl Sync for Global{}
static NIC:Global=Global(UnsafeCell::new(None));
fn page(p:usize)->*mut u8{unsafe{ptr::addr_of_mut!(DMA[p].0).cast::<u8>()}}
fn buffer(first:usize,i:usize)->*mut u8{unsafe{page(first+i/2).add((i%2)*BUF)}}
fn descriptor(p:usize,i:usize)->*mut u8{unsafe{page(p).add(i*16)}}
fn write8(p:*mut u8,off:usize,v:u8){unsafe{ptr::write_volatile(p.add(off),v);}}
fn read8(p:*const u8,off:usize)->u8{unsafe{ptr::read_volatile(p.add(off))}}
fn write16(p:*mut u8,off:usize,v:u16){unsafe{ptr::write_volatile(p.add(off).cast::<u16>(),v);}}
fn read16(p:*const u8,off:usize)->u16{unsafe{ptr::read_volatile(p.add(off).cast::<u16>())}}
fn write64(p:*mut u8,off:usize,v:u64){unsafe{ptr::write_volatile(p.add(off).cast::<u64>(),v);}}
fn reg(b:u64,off:u64)->u32{unsafe{ptr::read_volatile((b+off)as*const u32)}}
fn set(b:u64,off:u64,v:u32){unsafe{ptr::write_volatile((b+off)as*mut u32,v);}}
fn until(mut f:impl FnMut()->bool)->bool{
    for _ in 0..LIMIT{if f(){return true;}core::hint::spin_loop();}false
}
fn addr(mapper:&Mapper,p:*const u8)->Result<u64,&'static str>{
    let pa=mapper.physical(p as u64).ok_or("NIC DMA translation")?;
    if pa>=1u64<<32{return Err("NIC DMA32 required");}Ok(pa)
}
fn ring(b:u64,off:u64,pa:u64){
    set(b,off,pa as u32);set(b,off+4,(pa>>32)as u32);
    set(b,off+8,(N*16)as u32);set(b,off+0x10,0);set(b,off+0x18,0);
}
fn attach(mapper:&mut Mapper,dev:pci::Device)->Result<Nic,&'static str>{
    let Some(Bar::Memory(bar))=dev.bars()[0]else{return Err("82574 BAR0 missing");};
    if bar&0xfff!=0{return Err("82574 BAR alignment");}
    for delta in (0..SPAN).step_by(PAGE){mapper.map_mmio(MMIO+delta,bar+delta)?;}
    dev.enable_memory_busmaster();
    let b=MMIO;
    set(b,0xd8,u32::MAX); // IMC
    set(b,0x100,0);set(b,0x400,0); // stop firmware RX/TX
    set(b,0,reg(b,0)|(1<<26)); // global reset
    if !until(||reg(b,0)&(1<<26)==0){return Err("82574 reset timeout");}
    set(b,0xd8,u32::MAX);let _=reg(b,0xc0);
    // Firmware station address is restored from EEPROM on reset.
    let lo=reg(b,0x5400);let hi=reg(b,0x5404);
    let l=lo.to_le_bytes();let h=hi.to_le_bytes();
    let mac=[l[0],l[1],l[2],l[3],h[0],h[1]];
    if mac==[0;6]||mac==[255;6]||mac[0]&1!=0{return Err("invalid station MAC");}
    set(b,0x5400,lo);set(b,0x5404,(hi&0xffff)|(1<<31));
    // Disable extended RX descriptor format; no checksum/VLAN offloads.
    set(b,0x5008,reg(b,0x5008)&!(1<<15));
    set(b,0x5000,0);
    for p in 0..PAGES{for i in 0..PAGE{write8(page(p),i,0);}}
    for i in 0..N{
        let rx=addr(mapper,buffer(RX_BUF,i))?;
        let tx=addr(mapper,buffer(TX_BUF,i))?;
        write64(descriptor(RX_RING,i),0,rx);
        write64(descriptor(TX_RING,i),0,tx);
        write8(descriptor(TX_RING,i),12,1); // DD, free
    }
    let rx=addr(mapper,page(RX_RING))?;
    let tx=addr(mapper,page(TX_RING))?;
    if rx&127!=0||tx&127!=0{return Err("descriptor ring alignment");}
    ring(b,0x2800,rx);ring(b,0x3800,tx);
    set(b,0x2828,reg(b,0x2828)|(1<<25)); // RX queue enable
    set(b,0x3828,reg(b,0x3828)|(1<<25)); // TX queue enable
    set(b,0,reg(b,0)|(1<<6)); // SLU
    set(b,0x410,0x0060200a); // inter-packet gap
    fence(Ordering::SeqCst);
    set(b,0x2818,(N-1)as u32);
    set(b,0x400,(1<<1)|(1<<3)|(0x10<<4)|(0x40<<12)); // EN, PSP, CT, COLD
    set(b,0x100,(1<<1)|(1<<15)|(1<<26)); // EN, BAM, SECRC, 2048 bytes
    let _=reg(b,8);
    Ok(Nic{base:b,mac,rx:0,tx:0,online:true,sent:false,arp_seen:false,link:false,arp_deadline:0,dropped:0,stack:crate::netstack::Stack::new(mac)})
}
impl Nic{
    /// Kernel-generated frames only. Timeout quarantines DMA.
    fn arp_request(&mut self)->Result<(),&'static str>{
        if !self.online||self.sent{return Err("ARP policy");}
        let mut frame=[0u8;60];
        frame[..6].fill(0xff);frame[6..12].copy_from_slice(&self.mac);
        frame[12..14].copy_from_slice(&[8,6]);
        frame[14..22].copy_from_slice(&[0,1,8,0,6,4,0,1]);
        frame[22..28].copy_from_slice(&self.mac);frame[28..32].copy_from_slice(&LOCAL);
        frame[38..42].copy_from_slice(&GATEWAY);
        self.transmit(&frame)?;
        self.sent=true;
        debug::write(b"AETHER E1000E TX DMA PASS\n");
        Ok(())
    }
    fn transmit(&mut self,frame:&[u8])->Result<(),&'static str>{
        if !self.online||!(60..=1514).contains(&frame.len()){return Err("invalid Ethernet transmit");}
        let i=self.tx;let d=descriptor(TX_RING,i);
        if read8(d,12)&1==0{return Err("TX slot busy");}
        for (j,&v) in frame.iter().enumerate(){write8(buffer(TX_BUF,i),j,v);}
        write16(d,8,frame.len()as u16);write8(d,10,0);write8(d,11,0x0b);
        write8(d,12,0);write8(d,13,0);write16(d,14,0);
        self.tx=(i+1)%N;
        fence(Ordering::SeqCst);set(self.base,0x3818,self.tx as u32);
        if !until(||read8(d,12)&1!=0){self.online=false;return Err("NIC TX timeout");}
        fence(Ordering::SeqCst);
        if read8(d,12)&0x0e!=0{self.online=false;return Err("NIC TX error");}
        Ok(())
    }
    fn receive(&mut self){
        if !self.online{return;}
        for _ in 0..N{
            let i=self.rx;let d=descriptor(RX_RING,i);let status=read8(d,12);
            if status&1==0{break;}
            fence(Ordering::SeqCst);
            let n=read16(d,8)as usize;
            let mut f=[0u8;1514];
            if status&2!=0&&read8(d,13)==0&&(42..=1514).contains(&n){
                for (j,b) in f[..n].iter_mut().enumerate(){*b=read8(buffer(RX_BUF,i),j);}
                // Only a response to the sole local ARP request is accepted.
                if self.sent&&!self.arp_seen&&f[..6]==self.mac&&f[12..22]==[8,6,0,1,8,0,6,4,0,2]
                    &&f[28..32]==GATEWAY&&f[32..38]==self.mac&&f[38..42]==LOCAL&&f[6..12]==f[22..28]
                    &&f[6]&1==0&&f[6..12]!=[0;6]{
                    self.arp_seen=true;
                    let mut mac=[0;6];mac.copy_from_slice(&f[6..12]);self.stack.gateway(mac);
                    debug::write(b"AETHER E1000E RX DMA ARP PASS\n");
                }else if !self.stack.receive(&f[..n],crate::timer::ticks()){self.dropped=self.dropped.saturating_add(1);}
            }else{self.dropped=self.dropped.saturating_add(1);}
            write8(d,12,0);write8(d,13,0);write16(d,8,0);
            fence(Ordering::SeqCst);set(self.base,0x2818,i as u32);
            self.rx=(i+1)%N;
        }
    }
}
pub(crate) fn initialize(mapper:&mut Mapper){
    let _guard=IrqGuard::new();
    debug::write(b"AETHER NETWORK FIREWALL DEFAULT DENY ONLINE\n");
    let Some(dev)=pci::find(0x8086,0x10d3)else{debug::write(b"AETHER E1000E UNAVAILABLE: no 82574L\n");return;};
    match attach(mapper,dev){
        Ok(nic)=>{
            debug::write(b"AETHER E1000E DRIVER ONLINE\n");
            unsafe{*NIC.0.get()=Some(nic);}
        }
        Err(e)=>{debug::write(b"AETHER E1000E UNAVAILABLE: ");debug::write(e.as_bytes());debug::write(b"\n");}
    }
}
pub(crate) fn poll(){
    let _guard=IrqGuard::new();
    let Some(n)= (unsafe{&mut *NIC.0.get()}).as_mut()else{return;};
    let now=crate::timer::ticks();
    let link=n.online&&reg(n.base,8)&2!=0;
    if link!=n.link{
        n.link=link;n.sent=false;n.arp_seen=false;n.arp_deadline=now;
        n.stack=crate::netstack::Stack::new(n.mac);
        debug::write(if link{b"AETHER NETWORK LINK UP\n"}else{b"AETHER NETWORK LINK DOWN\n"});
    }
    if !link{return;}
    if !n.arp_seen&&now.wrapping_sub(n.arp_deadline)<1u64<<63{
        n.sent=false;n.arp_deadline=now.wrapping_add(300);
        if let Err(e)=n.arp_request(){debug::write(b"AETHER E1000E TX UNAVAILABLE: ");debug::write(e.as_bytes());debug::write(b"\n");}
    }
    n.receive();
    if let Some(packet)=n.stack.poll(crate::timer::ticks()){
        if let Err(e)=n.transmit(packet.bytes()){debug::write(b"AETHER NETWORK TX UNAVAILABLE: ");debug::write(e.as_bytes());debug::write(b"\n");}
    }
}

#[derive(Clone,Copy,PartialEq,Eq)]
pub(crate) struct Status{pub level:u8,pub dns_failed:bool,pub ipv4:Option<[u8;4]>,pub gateway:bool}
pub(crate) fn status()->Status{
    let _guard=IrqGuard::new();
    let Some(n)=(unsafe{&*NIC.0.get()}).as_ref()else{return Status{level:0,dns_failed:false,ipv4:None,gateway:false};};
    if !n.online||!n.link||reg(n.base,8)&2==0{return Status{level:0,dns_failed:false,ipv4:None,gateway:false};}
    Status{level:n.stack.status(crate::timer::ticks()),dns_failed:n.stack.dns_failed(),ipv4:n.stack.lease_address(crate::timer::ticks()),gateway:n.stack.gateway_confirmed()}
}


pub(crate) fn socket_call(id:usize,op:u64,a:[u64;6])->u64{
    let _g=IrqGuard::new();
    let Some(n)=(unsafe{&mut*NIC.0.get()}).as_mut()else{return (-100i64)as u64;};
    if !n.online||!n.link{return (-100i64)as u64;}
    n.stack.socket_call(id,op,a,crate::timer::ticks())
}
pub(crate) fn release(id:usize){
    let _g=IrqGuard::new();
    if let Some(n)=(unsafe{&mut*NIC.0.get()}).as_mut(){n.stack.socket_close(id);}
}
