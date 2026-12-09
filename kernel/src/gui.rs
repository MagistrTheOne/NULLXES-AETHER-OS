//! Kernel GUI IPC: owned staging/committed surfaces, bounded input events.
//! A user never maps compositor memory, scanout, DMA or another owner's pixels.
use core::{cell::UnsafeCell,sync::atomic::{AtomicU64,Ordering}};
use crate::{debug,graphics::{Display,Rect},io::Action,memory::vmm,scheduler::{self,IrqGuard}};
const W:usize=160;const H:usize=96;const PIXELS:usize=W*H;const EVENTS:usize=16;
#[derive(Clone,Copy)]
struct Meta{pid:u64,w:usize,h:usize,shown:bool,last:u64,events:[[u32;4];EVENTS],head:usize,len:usize}
impl Meta{const EMPTY:Self=Self{pid:0,w:0,h:0,shown:false,last:0,events:[[0;4];EVENTS],head:0,len:0};}
struct State{meta:[Meta;scheduler::MAX],back:[[u32;PIXELS];scheduler::MAX],front:[[u32;PIXELS];scheduler::MAX],focus:usize,revisions:[u64;scheduler::MAX]}
struct Global(UnsafeCell<State>);unsafe impl Sync for Global{}
static S:Global=Global(UnsafeCell::new(State{meta:[Meta::EMPTY;scheduler::MAX],back:[[0;PIXELS];scheduler::MAX],front:[[0;PIXELS];scheduler::MAX],focus:0,revisions:[0;scheduler::MAX]}));
static GENERATION:AtomicU64=AtomicU64::new(0);
fn state()->&'static mut State{assert!(crate::cpu::instructions::read_rflags()&0x200==0);unsafe{&mut *S.0.get()}}
fn changed(s:&mut State,id:usize){if id!=0{s.revisions[id]=s.revisions[id].wrapping_add(1);}GENERATION.fetch_add(1,Ordering::Relaxed);}
pub(crate) fn generation()->u64{GENERATION.load(Ordering::Relaxed)}
fn key(id:usize)->usize{0x400+id}
fn ok(v:u64)->Action{Action::Return(v)}
fn err(v:i64)->Action{ok(v as u64)}
pub(crate) fn initialize(){debug::write(b"AETHER USER GUI IPC ONLINE\n");}
pub(crate) fn release(id:usize){
    let s=state();if s.meta[id].pid==0{return;}
    s.meta[id]=Meta::EMPTY;s.back[id].fill(0);s.front[id].fill(0);
    if s.focus==id{s.focus=0;}changed(s,id);
    debug::write(b"AETHER USER GUI SURFACE RECLAIMED\n");
}
pub(crate) fn dispatch(id:usize,op:u64,a:[u64;6])->Action{
    let pid=scheduler::user_pid(id);if pid==0{return err(-13);}
    if op==24{release(id);return ok(0);}
    let s=state();
    if op==20{
        if s.meta[id].pid!=0{return err(-16);}
        if a[0]==0||a[0]>W as u64||a[1]==0||a[1]>H as u64{return err(-22);}
        s.back[id].fill(0);s.front[id].fill(0);
        s.meta[id]=Meta{pid,w:a[0]as usize,h:a[1]as usize,..Meta::EMPTY};
        debug::write(b"AETHER USER GUI SURFACE CREATED\n");return ok(0);
    }
    if s.meta[id].pid!=pid{return err(-9);}
    let n=s.meta[id].w*s.meta[id].h;
    match op{
        21=>{
            // UPLOAD(pixel_offset, user RGBX pointer, pixel_count)
            if a[0]>n as u64||a[2]==0||a[2]>1024||a[2]>n as u64-a[0]{return err(-22);}
            let bytes=a[2]*4;if !vmm::user_access(a[1],bytes,false){return err(-14);}
            unsafe{crate::usercopy::copy_raw(a[1]as*const u8,s.back[id].as_mut_ptr().add(a[0]as usize).cast::<u8>(),bytes as usize);}
            ok(a[2])
        }
        22=>{
            let now=crate::timer::ticks();let m=&mut s.meta[id];
            if m.shown&&now.wrapping_sub(m.last)<5{return err(-11);}
            s.front[id][..n].copy_from_slice(&s.back[id][..n]);
            if !m.shown{debug::write(b"AETHER USER GUI PRESENT ACCEPTED\n");}
            m.shown=true;m.last=now;changed(s,id);ok(0)
        }
        23=>{
            // WAIT_EVENT(dst): [kind, code, local_x, local_y] as LE u32.
            if !vmm::user_access(a[0],16,true){return err(-14);}
            let m=&mut s.meta[id];if m.len==0{return Action::Block(key(id));}
            let event=m.events[m.head];m.head=(m.head+1)%EVENTS;m.len-=1;
            unsafe{crate::usercopy::copy_raw(event.as_ptr().cast::<u8>(),a[0]as*mut u8,16);}
            debug::write(b"AETHER USER GUI EVENT DELIVERED\n");ok(1)
        }
        _=>err(-38),
    }
}
fn tile(d:Display,id:usize,m:Meta)->Rect{
    let cols=((d.width-100)/180).clamp(1,3)as usize;
    let left=((d.width-cols as i32*180)/2).max(8);
    let k=id-1;Rect{x:left+(k%cols)as i32*180,y:70+(k/cols)as i32*126,w:m.w as i32+8,h:m.h as i32+25}
}
fn visible(d:Display,r:Rect)->bool{r.x>=0&&r.y>=48&&r.x+r.w<=d.width&&r.y+r.h<=d.height-80}
#[derive(Clone,Copy,PartialEq,Eq)]
pub(crate) struct SurfaceStamp{pub rect:Option<(i32,i32,i32,i32)>,pub revision:u64}
impl SurfaceStamp{pub const EMPTY:Self=Self{rect:None,revision:0};}
pub(crate) fn surface_stamps(d:Display)->[SurfaceStamp;scheduler::MAX]{
    let _g=IrqGuard::new();let s=state();let mut out=[SurfaceStamp::EMPTY;scheduler::MAX];
    for id in 1..scheduler::MAX{
        let m=s.meta[id];let r=tile(d,id,m);
        if m.shown&&visible(d,r){out[id]=SurfaceStamp{rect:Some((r.x,r.y,r.w,r.h)),revision:s.revisions[id]};}
    }
    out
}
pub(crate) fn paint(d:Display,clip:Rect){
    let _guard=IrqGuard::new();let s=state();
    for id in 1..scheduler::MAX{
        let m=s.meta[id];if !m.shown{continue;}
        let r=tile(d,id,m);let area=r.intersect(clip);if !visible(d,r)||area.w<=0||area.h<=0{continue;}
        d.fill(r,clip,if s.focus==id{0xd4af37}else{0x4c4c54});
        d.fill(Rect{x:r.x+1,y:r.y+1,w:r.w-2,h:r.h-2},clip,0x141418);
        d.text(r.x+5,r.y+5,b"USER APP",1,0xf5d78c,clip);
        d.blit(r.x+4,r.y+21,m.w,m.h,&s.front[id][..m.w*m.h],clip);
    }
}
fn push(s:&mut State,id:usize,event:[u32;4]){
    let m=&mut s.meta[id];
    if m.len==EVENTS{m.head=(m.head+1)%EVENTS;m.len-=1;}
    m.events[(m.head+m.len)%EVENTS]=event;m.len+=1;
    scheduler::wake_all(key(id));
}
pub(crate) fn has_focus()->bool{let _g=IrqGuard::new();state().focus!=0}
pub(crate) fn defocus(){let _g=IrqGuard::new();let s=state();if s.focus!=0{let old=s.focus;s.focus=0;changed(s,old);}}
/// Hit test in the same ordering as paint. Only focused app receives keys.
pub(crate) fn click(d:Display,x:i32,y:i32)->bool{
    let _g=IrqGuard::new();let s=state();
    let mut hit=0;
    for id in (1..scheduler::MAX).rev(){
        let m=s.meta[id];if !m.shown{continue;}let r=tile(d,id,m);
        if visible(d,r)&&r.contains(x,y){hit=id;break;}
    }
    if s.focus!=hit{let old=s.focus;s.focus=hit;changed(s,old);changed(s,hit);}
    if hit==0{return false;}
    let r=tile(d,hit,s.meta[hit]);let m=s.meta[hit];
    let x=x-r.x-4;let y=y-r.y-21;
    if x>=0&&y>=0&&x<m.w as i32&&y<m.h as i32{push(s,hit,[2,1,x as u32,y as u32]);}
    true
}
pub(crate) fn input_key(code:u8)->bool{
    let _g=IrqGuard::new();let s=state();let id=s.focus;
    if id==0||!s.meta[id].shown{return false;}
    push(s,id,[1,u32::from(code),0,0]);true
}
