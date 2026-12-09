//! GOP scanout driver and clipped software render target. No firmware calls.
use core::{cell::UnsafeCell,ptr};
use crate::{boot::protocol::AetherBootInfo,debug};
const MAX_PIXELS: usize = 2560*1440;
struct Buffer(UnsafeCell<[u32;MAX_PIXELS]>);
unsafe impl Sync for Buffer {}
static BACK: Buffer = Buffer(UnsafeCell::new([0;MAX_PIXELS]));
#[derive(Clone,Copy)]
pub(crate) struct Rect { pub x:i32,pub y:i32,pub w:i32,pub h:i32 }
impl Rect {
    pub(crate) fn intersect(self,b:Self)->Self {
        let x=self.x.max(b.x);let y=self.y.max(b.y);
        Self{x,y,w:(self.x.saturating_add(self.w).min(b.x.saturating_add(b.w))-x).max(0),
            h:(self.y.saturating_add(self.h).min(b.y.saturating_add(b.h))-y).max(0)}
    }
    pub(crate) fn contains(self,x:i32,y:i32)->bool {
        x>=self.x && y>=self.y && x<self.x+self.w && y<self.y+self.h
    }
    pub(crate) fn union(self,b:Self)->Self {
        let x=self.x.min(b.x);let y=self.y.min(b.y);
        Self{x,y,w:(self.x+self.w).max(b.x+b.w)-x,h:(self.y+self.h).max(b.y+b.h)-y}
    }
}
#[derive(Clone,Copy)]
pub(crate) struct Display { base:u64,pitch:usize,pub width:i32,pub height:i32,bgr:bool }
struct Global(UnsafeCell<Option<Display>>);
unsafe impl Sync for Global {}
static DISPLAY:Global=Global(UnsafeCell::new(None));
pub(crate) fn initialize(info:&AetherBootInfo) {
    let (w,h,p)=(info.framebuffer_width as usize,info.framebuffer_height as usize,info.framebuffer_stride as usize);
    if info.validity&4==0 || info.framebuffer_address==0 || info.framebuffer_address&3!=0 ||
        w<320 || h<240 || w>2560 || h>1440 || p<w ||
        w.checked_mul(h).is_none_or(|n|n>MAX_PIXELS) ||
        p.checked_mul(h).and_then(|n|n.checked_mul(4)).is_none_or(|n|n as u64>info.framebuffer_size) ||
        info.framebuffer_pixel_format>1 {
        debug::write(b"AETHER GOP GRAPHICS UNAVAILABLE\n");return;
    }
    // Loader already identity-maps this range UC, RW, NX, supervisor-only.
    unsafe {*DISPLAY.0.get()=Some(Display{base:info.framebuffer_address,pitch:p,width:w as i32,height:h as i32,bgr:info.framebuffer_pixel_format==1});}
    debug::write(b"AETHER GOP SCANOUT DRIVER ONLINE\n");
    debug::write(b"AETHER FRAMEBUFFER GRAPHICS ENGINE ONLINE\n");
}
pub(crate) fn display()->Option<Display>{unsafe{*DISPLAY.0.get()}}
impl Display {
    pub(crate) fn bounds(self)->Rect{Rect{x:0,y:0,w:self.width,h:self.height}}
    pub(crate) fn fill(self,rect:Rect,clip:Rect,rgb:u32){
        let r=rect.intersect(clip).intersect(self.bounds());
        if r.w<=0||r.h<=0{return;}
        let p=BACK.0.get().cast::<u32>();
        for y in r.y..r.y+r.h {
            for x in r.x..r.x+r.w {
                unsafe {p.add(y as usize*self.width as usize+x as usize).write(rgb&0xffffff);}
            }
        }
    }
    pub(crate) fn blit(self,x:i32,y:i32,w:usize,h:usize,pixels:&[u32],clip:Rect){
        if w==0||h==0||w>2560||h>1440||w.checked_mul(h)!=Some(pixels.len()){return;}
        let r=Rect{x,y,w:w as i32,h:h as i32}.intersect(clip).intersect(self.bounds());
        if r.w<=0||r.h<=0{return;}
        let p=BACK.0.get().cast::<u32>();
        for row in r.y..r.y+r.h{
            for col in r.x..r.x+r.w{
                let c=pixels[(row-y)as usize*w+(col-x)as usize]&0xffffff;
                unsafe{p.add(row as usize*self.width as usize+col as usize).write(c);}
            }
        }
    }
    pub(crate) fn present(self,dirty:Rect){
        let r=dirty.intersect(self.bounds());let p=BACK.0.get().cast::<u32>();
        for y in r.y..r.y+r.h {
            for x in r.x..r.x+r.w {
                let c=unsafe{p.add(y as usize*self.width as usize+x as usize).read()};
                let pixel=if self.bgr {c} else {((c&0xff)<<16)|(c&0xff00)|((c>>16)&0xff)};
                unsafe{ptr::write_volatile((self.base as *mut u32).add(y as usize*self.pitch+x as usize),pixel);}
            }
        }
        // Optional second scanout. Backbuffer has a single idle-thread owner.
        // GPU enqueues metadata only; idle polling later snapshots dirty rows.
        let pixels=unsafe{core::slice::from_raw_parts(p,self.width as usize*self.height as usize)};
        crate::gpu::present(pixels,self.width as usize,self.height as usize,r);
    }
    pub(crate) fn text(self,x:i32,y:i32,bytes:&[u8],scale:i32,color:u32,clip:Rect){
        if scale<=0||bytes.is_empty(){return;}
        let clip=clip.intersect(self.bounds());
        let advance=6*scale;let glyph_w=5*scale;let glyph_h=7*scale;
        if clip.w<=0||clip.h<=0||y>=clip.y+clip.h||y.saturating_add(glyph_h)<=clip.y||
            x>=clip.x+clip.w||x.saturating_add((bytes.len().min(i32::MAX as usize)as i32).saturating_mul(advance))<=clip.x{return;}
        for (i,ch) in bytes.utf8_chunks().flat_map(|part|part.valid().chars().chain((!part.invalid().is_empty()).then_some('�'))).enumerate() {
            let gx=x.saturating_add((i as i32).saturating_mul(advance));
            if gx>=clip.x+clip.w{break;}if gx.saturating_add(glyph_w)<=clip.x{continue;}
            let glyph=match ch {'—'=>[0,0,0,31,0,0,0],'Æ'=>[15,20,20,31,20,20,23],ch if ch.is_ascii()=>glyph(ch as u8),_=>[31,17,21,17,21,17,31]};
            for (row,&bits) in glyph.iter().enumerate() {
                let gy=y+row as i32*scale;
                if gy>=clip.y+clip.h||gy+scale<=clip.y{continue;}
                for col in 0..5 {
                    if bits&(1<<(4-col))!=0 {
                        self.fill(Rect{x:gx+col*scale,y:gy,w:scale,h:scale},clip,color);
                    }
                }
            }
        }
    }
}
/// Called only by the BSP idle owner, after compositor rendering.
pub(crate) fn poll_present(){
    let Some(d)=display()else{return;};
    let p=BACK.0.get().cast::<u32>();
    let pixels=unsafe{core::slice::from_raw_parts(p,d.width as usize*d.height as usize)};
    crate::gpu::poll_present(pixels,d.width as usize,d.height as usize);
}
fn glyph(b:u8)->[u8;7] {
    match b {
        b'A'=>[14,17,17,31,17,17,17],b'B'=>[30,17,17,30,17,17,30],
        b'C'=>[14,17,16,16,16,17,14],b'D'=>[30,17,17,17,17,17,30],
        b'E'=>[31,16,16,30,16,16,31],b'F'=>[31,16,16,30,16,16,16],
        b'G'=>[14,17,16,23,17,17,14],b'H'=>[17,17,17,31,17,17,17],
        b'I'=>[31,4,4,4,4,4,31],b'J'=>[7,2,2,2,18,18,12],
        b'K'=>[17,18,20,24,20,18,17],b'L'=>[16,16,16,16,16,16,31],
        b'M'=>[17,27,21,21,17,17,17],b'N'=>[17,25,21,19,17,17,17],
        b'O'=>[14,17,17,17,17,17,14],b'P'=>[30,17,17,30,16,16,16],
        b'Q'=>[14,17,17,17,21,18,13],b'R'=>[30,17,17,30,20,18,17],
        b'S'=>[15,16,16,14,1,1,30],b'T'=>[31,4,4,4,4,4,4],
        b'U'=>[17,17,17,17,17,17,14],b'V'=>[17,17,17,17,17,10,4],
        b'W'=>[17,17,17,21,21,27,17],b'X'=>[17,17,10,4,10,17,17],
        b'Y'=>[17,17,10,4,4,4,4],b'Z'=>[31,1,2,4,8,16,31],
        b'0'=>[14,17,19,21,25,17,14],b'1'=>[4,12,4,4,4,4,14],
        b'2'=>[14,17,1,2,4,8,31],b'3'=>[30,1,1,14,1,1,30],
        b'4'=>[2,6,10,18,31,2,2],b'5'=>[31,16,16,30,1,1,30],
        b'6'=>[14,16,16,30,17,17,14],b'7'=>[31,1,2,4,8,8,8],
        b'8'=>[14,17,17,14,17,17,14],b'9'=>[14,17,17,15,1,1,14],
        b'-'=>[0,0,0,31,0,0,0],b'.'=>[0,0,0,0,0,12,12],
        b'/'=>[1,1,2,4,8,16,16],b':'=>[0,12,12,0,12,12,0],
        b'a'=>[0,0,14,1,15,17,15],b'b'=>[16,16,22,25,17,17,30],
        b'c'=>[0,0,14,17,16,17,14],b'd'=>[1,1,13,19,17,17,15],
        b'e'=>[0,0,14,17,31,16,14],b'f'=>[6,9,8,28,8,8,8],
        b'g'=>[0,0,15,17,15,1,14],b'h'=>[16,16,22,25,17,17,17],
        b'i'=>[4,0,12,4,4,4,14],b'j'=>[2,0,6,2,2,18,12],
        b'k'=>[16,16,18,20,24,20,18],b'l'=>[12,4,4,4,4,4,14],
        b'm'=>[0,0,26,21,21,21,21],b'n'=>[0,0,22,25,17,17,17],
        b'o'=>[0,0,14,17,17,17,14],b'p'=>[0,0,30,17,30,16,16],
        b'q'=>[0,0,15,17,15,1,1],b'r'=>[0,0,22,25,16,16,16],
        b's'=>[0,0,15,16,14,1,30],b't'=>[8,8,28,8,8,9,6],
        b'u'=>[0,0,17,17,17,19,13],b'v'=>[0,0,17,17,17,10,4],
        b'w'=>[0,0,17,17,21,21,10],b'x'=>[0,0,17,10,4,10,17],
        b'y'=>[0,0,17,17,15,1,14],b'z'=>[0,0,31,2,4,8,31],
        b'_'=>[0,0,0,0,0,0,31],b'>' =>[16,8,4,2,4,8,16],
        b'<' =>[1,2,4,8,4,2,1],b'='=>[0,0,31,0,31,0,0],
        b'@'=>[14,17,23,21,23,16,14],0x24=>[4,15,20,14,5,30,4],
        b'['=>[14,8,8,8,8,8,14],b']'=>[14,2,2,2,2,2,14],
        b'('=>[2,4,8,8,8,4,2],b')'=>[8,4,2,2,2,4,8],
        b'%'=>[17,2,4,8,17,0,0],b','=>[0,0,0,0,4,4,8],
        b'+'=>[0,4,4,31,4,4,0],b'?'=>[14,17,1,2,4,0,4],
        b'!'=>[4,4,4,4,4,0,4],b'|'=>[4,4,4,4,4,4,4],
        b'{'=>[6,8,8,16,8,8,6],b'}'=>[12,2,2,1,2,2,12],
        b'\\'=>[16,16,8,4,2,1,1],b'"'=>[10,10,10,0,0,0,0],
        b'\''=>[4,4,8,0,0,0,0],b';'=>[0,12,12,0,4,4,8],
        b'#'=>[10,10,31,10,31,10,10],b'&'=>[12,18,20,8,21,18,13],
        b'*'=>[0,21,14,31,14,21,0],b'^'=>[4,10,17,0,0,0,0],
        b'~'=>[0,0,0,9,22,0,0],b'\x60'=>[8,4,0,0,0,0,0],
        _=>[0;7],
    }
}
