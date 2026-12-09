//! i8042 PS/2 keyboard and three-byte mouse driver. IRQ1 / IRQ12.
use core::cell::UnsafeCell;
use crate::{debug,drivers::{inb,outb},scheduler::IrqGuard};
const LIMIT:usize=100_000;
#[derive(Clone,Copy)]
pub(crate) enum Event { Key(u8), ShiftKey(u8), Edit(u8), Shortcut(u8), Mouse(i16,i16,u8) }
struct State{q:[Option<Event>;64],head:usize,len:usize,packet:[u8;3],at:usize,extended:bool,pause_bytes:u8,ctrl:u8,shift:u8,caps:bool,caps_down:bool,mouse:bool}
struct Global(UnsafeCell<State>);
unsafe impl Sync for Global{}
static STATE:Global=Global(UnsafeCell::new(State{q:[None;64],head:0,len:0,packet:[0;3],at:0,extended:false,pause_bytes:0,ctrl:0,shift:0,caps:false,caps_down:false,mouse:false}));
fn wait_input()->Result<(),&'static str>{
    for _ in 0..LIMIT{if inb(0x64)&2==0{return Ok(());}core::hint::spin_loop();}
    Err("i8042 input timeout")
}
fn read()->Result<u8,&'static str>{
    for _ in 0..LIMIT{if inb(0x64)&1!=0{return Ok(inb(0x60));}core::hint::spin_loop();}
    Err("i8042 output timeout")
}
fn command(c:u8)->Result<(),&'static str>{wait_input()?;outb(0x64,c);Ok(())}
fn data(c:u8)->Result<(),&'static str>{wait_input()?;outb(0x60,c);Ok(())}
fn device(aux:bool,c:u8)->Result<(),&'static str>{
    for _ in 0..3 {
        if aux{command(0xd4)?;}data(c)?;
        match read()?{0xfa=>return Ok(()),0xfe=>continue,_=>return Err("PS2 unexpected reply")}
    }
    Err("PS2 resend exhausted")
}
pub(crate) fn ready()->Result<(),&'static str>{Ok(())}
pub(crate) fn initialize()->Result<bool,&'static str>{
    command(0xad)?;command(0xa7)?;
    for _ in 0..64{if inb(0x64)&1==0{break;}let _=inb(0x60);}
    command(0x20)?;let config=read()?;
    command(0x60)?;data((config&!3)|0x40)?;
    command(0xae)?;device(false,0xf4)?;
    let mouse=(||->Result<(),&'static str>{
        command(0xa8)?;device(true,0xf6)?;device(true,0xf4)?;Ok(())
    })().is_ok();
    if !mouse {command(0xa7)?;}
    // Re-read current config so port clock-disable bits reflect enabled ports.
    command(0x20)?;let current=read()?;
    command(0x60)?;data((current&!3)|0x41|if mouse{2}else{0})?;
    unsafe{(*STATE.0.get()).mouse=mouse;}
    debug::write(b"AETHER PS2 KEYBOARD ONLINE\n");
    if mouse{debug::write(b"AETHER PS2 MOUSE ONLINE\n");}
    Ok(mouse)
}
impl State{
    fn push(&mut self,event:Event){
        if self.len==self.q.len(){self.q[self.head]=None;self.head=(self.head+1)%self.q.len();self.len-=1;}
        self.q[(self.head+self.len)%self.q.len()]=Some(event);self.len+=1;
    }
    fn consume(&mut self,status:u8,b:u8){
        if status&0xc0!=0{self.at=0;self.extended=false;self.pause_bytes=0;self.ctrl=0;self.shift=0;self.caps_down=false;return;}
        if status&0x20!=0{
            if !self.mouse{return;}
            if self.at==0 && b&8==0{return;}
            self.packet[self.at]=b;self.at+=1;
            if self.at==3{
                self.at=0;let [flags,x,y]=self.packet;
                if flags&0xc0!=0{return;}
                let dx=i16::from(x)-if flags&0x10!=0{256}else{0};
                let dy=i16::from(y)-if flags&0x20!=0{256}else{0};
                self.push(Event::Mouse(dx,-dy,flags&7));
            }
        } else {
            if self.pause_bytes!=0{self.pause_bytes-=1;return;}
            if b==0xe1{self.pause_bytes=5;self.extended=false;return;}
            if b==0xe0{self.extended=true;return;}
            let extended=self.extended;self.extended=false;
            let code=b&0x7f;let released=b&0x80!=0;
            if code==0x1d{
                let bit=if extended{2}else{1};
                if released{self.ctrl&=!bit;}else{self.ctrl|=bit;}
                return;
            }
            if !extended&&matches!(code,0x2a|0x36){
                let bit=if code==0x2a{1}else{2};
                if released{self.shift&=!bit;}else{self.shift|=bit;}return;
            }
            if !extended&&code==0x3a{
                if !released&&!self.caps_down{self.caps=!self.caps;}
                self.caps_down=!released;return;
            }
            if released||b==0xfa{return;}
            if extended{
                if matches!(code,0x47|0x48|0x49|0x4b|0x4d|0x4f|0x50|0x51|0x53){self.push(Event::Edit(code));}
                else if matches!(code,0x1c|0x35){self.push(Event::Key(code));}
                return;
            }
            if self.ctrl!=0{
                if matches!(code,0x1e|0x2e|0x2f|0x26){
                    self.push(Event::Shortcut(if code==0x2e&&self.shift!=0{0xae}else{code}));
                }
                return;
            }
            let letter=matches!(code,0x10..=0x19|0x1e..=0x26|0x2c..=0x32);
            let printable=letter||matches!(code,0x02..=0x0d|0x1a|0x1b|0x27..=0x29|0x2b|0x33..=0x35|0x39);
            if printable&&((self.shift!=0)^(letter&&self.caps)){self.push(Event::ShiftKey(code));}
            else{self.push(Event::Key(code));}
        }
    }
}
pub(crate) fn on_irq()->bool{
    let s=unsafe{&mut *STATE.0.get()};
    for _ in 0..32{let status=inb(0x64);if status&1==0{break;}s.consume(status,inb(0x60));}
    false
}
pub(crate) fn pop()->Option<Event>{
    let _guard=IrqGuard::new();let s=unsafe{&mut *STATE.0.get()};
    if s.len==0{return None;}let e=s.q[s.head].take();s.head=(s.head+1)%s.q.len();s.len-=1;e
}
