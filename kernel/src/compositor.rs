//! Kernel-owned software compositor; bounded layers, dirty-region scanout,
//! focus, z-order and pointer dragging. No untrusted surface access yet.
use core::cell::UnsafeCell;
use crate::{debug,graphics::{self,Display,Rect},input::Event};
const GOLD:u32=0xc9a66b;
const BG:u32=0x111318;
#[derive(Clone,Copy)]
struct Window {r:Rect,title:&'static [u8],lines:[&'static [u8];3]}
const EMPTY:Rect=Rect{x:0,y:0,w:0,h:0};
struct Scene { windows:[Window;2],x:i32,y:i32,buttons:u8,drag:bool,online:bool,first_input:bool }
struct Global(UnsafeCell<Scene>);
unsafe impl Sync for Global{}
static SCENE:Global=Global(UnsafeCell::new(Scene{
    windows:[Window{r:EMPTY,title:b"SYSTEM",lines:[b"AETHER KERNEL",b"RING 3 / VFS / IPC",b"SECURITY POLICY ACTIVE"]},
        Window{r:EMPTY,title:b"WORKSPACE",lines:[b"NULLXES GROUP",b"DRAG TITLE TO MOVE",b"TAB TO SWITCH FOCUS"]}],
    x:0,y:0,buttons:0,drag:false,online:false,first_input:false,
}));
fn rect(x:i32,y:i32,w:i32,h:i32)->Rect{Rect{x,y,w,h}}
fn cursor(s:&Scene)->Rect{rect(s.x,s.y,16,20)}
fn render(s:&Scene,d:Display,dirty:Rect){
    let clip=dirty.intersect(d.bounds());
    d.fill(d.bounds(),clip,BG);
    d.fill(rect(0,0,d.width,48),clip,0x1d2027);
    d.fill(rect(0,47,d.width,1),clip,GOLD);
    d.text(18,15,b"NULLXES / AETHER OS",2,GOLD,clip);
    d.fill(rect(0,d.height-36,d.width,36),clip,0x1d2027);
    d.text(18,d.height-26,b"DESKTOP / SOFTWARE COMPOSITOR",2,0xc2c7d0,clip);
    for (i,w) in s.windows.iter().enumerate(){
        let r=w.r;
        d.fill(r,clip,if i==1{GOLD}else{0x535862});
        d.fill(rect(r.x+1,r.y+1,r.w-2,r.h-2),clip,0x242831);
        d.fill(rect(r.x+1,r.y+1,r.w-2,34),clip,0x343942);
        let inner=clip.intersect(rect(r.x+1,r.y+1,r.w-2,r.h-2));
        d.text(r.x+12,r.y+10,w.title,2,if i==1{GOLD}else{0xb0b5bf},inner);
        for (n,line) in w.lines.iter().enumerate(){d.text(r.x+12,r.y+55+n as i32*26,line,2,0xd9dde4,inner);}
    }
    for y in 0..16{d.fill(rect(s.x,s.y+y,(y/2+1).min(9),1),clip,0x090a0c);}
    for y in 1..13{d.fill(rect(s.x+1,s.y+y,(y/2).max(1),1),clip,0xffffff);}
    d.present(clip);
}
pub(crate) fn initialize(){
    let Some(d)=graphics::display()else{return;};
    let s=unsafe{&mut *SCENE.0.get()};
    let w=(d.width-32).min(510);let h=(d.height-100).min(210);
    s.windows[0].r=rect(16,60,w,h);
    s.windows[1].r=rect((d.width-w-16).max(16),(d.height-h-50).max(60),w,h);
    s.x=d.width/2;s.y=d.height/2;s.online=true;
    render(s,d,d.bounds());
    debug::write(b"AETHER WINDOW COMPOSITOR ONLINE\n");
    debug::write(b"AETHER COMPOSITOR FIRST FRAME PRESENTED\n");
}
pub(crate) fn poll(){
    let Some(d)=graphics::display()else{return;};
    let s=unsafe{&mut *SCENE.0.get()};if !s.online{return;}
    // Only idle owns scene/backbuffer; input IRQ only touches its own queue.
    for _ in 0..16{
        let Some(e)=crate::input::pop()else{break;};
        let mut dirty=cursor(s);
        match e{
            Event::Key(0x0f)=>{s.windows.swap(0,1);dirty=d.bounds();},
            Event::Key(_)=>{},
            Event::Mouse(dx,dy,b)=>{
                let old=(s.x,s.y);
                s.x=(s.x+i32::from(dx)).clamp(0,d.width-1);
                s.y=(s.y+i32::from(dy)).clamp(0,d.height-1);
                if b&1!=0&&s.buttons&1==0{
                    for i in (0..2).rev(){
                        if s.windows[i].r.contains(s.x,s.y){
                            if i==0{s.windows.swap(0,1);dirty=d.bounds();}
                            s.drag=s.y<s.windows[1].r.y+35;break;
                        }
                    }
                }
                if b&1==0{s.drag=false;}
                if s.drag{
                    let r=&mut s.windows[1].r;let before=*r;
                    r.x=(r.x+s.x-old.0).clamp(0,(d.width-r.w).max(0));
                    r.y=(r.y+s.y-old.1).clamp(49,(d.height-r.h-36).max(49));
                    dirty=dirty.union(before).union(*r);
                }
                s.buttons=b;
            }
        }
        render(s,d,dirty.union(cursor(s)));
        if !s.first_input{s.first_input=true;debug::write(b"AETHER COMPOSITOR INPUT EVENT PASS\n");}
    }
}
