use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase { Offline, Ready, Loading, Processing, Generating, Completed, Error }
impl Phase {
    fn label(self) -> &'static str {
        match self { Self::Offline=>"Offline",Self::Ready=>"Ready",Self::Loading=>"Loading model",
            Self::Processing=>"Processing",Self::Generating=>"Generating",Self::Completed=>"Completed",Self::Error=>"Error" }
    }
}

#[derive(Clone,Copy)]
pub(super) struct Telemetry {
    pub(super) memory:Option<(u64,u64,u64)>, scanout:bool, compute:bool,
    rows:[crate::scheduler::ProcessInfo;crate::scheduler::MAX], count:usize,
}
impl Telemetry {
    pub(super) const EMPTY:Self=Self{memory:None,scanout:false,compute:false,
        rows:[crate::scheduler::ProcessInfo{pid:0,state:0,ticks:0};crate::scheduler::MAX],count:0};
    pub(super) fn sample()->Self{
        let mut v=Self::EMPTY;
        v.memory=crate::memory::desktop_counts();
        v.scanout=crate::gpu::status().0;v.compute=crate::gpu::compute_verified();
        v.count=crate::scheduler::snapshot(&mut v.rows);v
    }
    pub(super) fn system_changed(self,old:Self)->bool{
        self.memory.map(|(m,f,r)|(m/256,f/256,r/256,(m.saturating_sub(f))/256))!=old.memory.map(|(m,f,r)|(m/256,f/256,r/256,(m.saturating_sub(f))/256))||
        self.scanout!=old.scanout||self.compute!=old.compute
    }
    pub(super) fn tasks_changed(self,old:Self)->bool{
        self.count!=old.count||self.rows[..self.count].iter().zip(&old.rows[..old.count]).any(|(a,b)|(a.pid,a.state,a.ticks)!=(b.pid,b.state,b.ticks))
    }
}
#[derive(Clone,Copy,PartialEq,Eq)]
pub(super) struct ChatView {phase:Phase,pid:u64,turn:u64,draft:Line,prompt:Line,reply:Line}
pub(super) struct Desktop {
    pub(super) image:wallpaper::Wallpaper, graphite: bool, notices:[Line;6], count:usize, phase:Phase, pid:u64, turn:u64,
    draft:Line, prompt:Line, reply:Line,
    pub(super) telemetry:Telemetry, pub(super) notice_rev:u64, pub(super) wallpaper_rev:u64,
}
impl Desktop {
    pub(super) const fn new()->Self {
        Self{image:wallpaper::Wallpaper::new(),graphite:false,notices:[Line::EMPTY;6],count:0,phase:Phase::Offline,pid:0,turn:0,
            draft:Line::EMPTY,prompt:Line::EMPTY,reply:Line::EMPTY,telemetry:Telemetry::EMPTY,notice_rev:0,wallpaper_rev:0}
    }
    pub(super) fn wallpaper(&self)->u32 { if self.graphite {0x23252a} else {BG} }
    pub(super) fn chat_view(&self)->ChatView{ChatView{phase:self.phase,pid:self.pid,turn:self.turn,draft:self.draft,prompt:self.prompt,reply:self.reply}}
    pub(super) fn busy(&self)->bool{matches!(self.phase,Phase::Loading|Phase::Processing|Phase::Generating)}
    pub(super) fn notify(&mut self, message:&[u8]) {
        self.notice_rev=self.notice_rev.wrapping_add(1);
        if self.count==self.notices.len(){self.notices.rotate_left(1);self.count-=1;}
        self.notices[self.count]=Line::from(message);self.count+=1;
    }
}

pub(super) fn system(s:&Scene,d:Display,r:Rect,clip:Rect) {
    let mut row=0;
    let mut line=|args:fmt::Arguments|{let y=r.y+54+row*21;row+=1;
        if !overlaps(rect(r.x+14,y,r.w-22,7),clip){return;}
        let mut buf=Line::EMPTY;let _=buf.write_fmt(args);d.text(r.x+14,y,buf.bytes(),1,TEXT,clip);};
    line(format_args!("Kernel {} / uptime {} s",env!("CARGO_PKG_VERSION"),s.ticks/100));
    if let Some((managed,free,reserved))=s.desk.telemetry.memory{
        line(format_args!("Managed {} MiB / free {} MiB",managed/256,free/256));
        line(format_args!("Used managed {} MiB",managed.saturating_sub(free)/256));
        line(format_args!("Unmanaged address space {} MiB",reserved/256));
    }
    line(format_args!("Policy: default deny / GUI IPC initialized"));
    let scanout=if s.desk.telemetry.scanout{"GOP + VirtIO GPU 2D"}else{"GOP"};
    line(format_args!("Display: {}",scanout));
    if s.desk.telemetry.compute{line(format_args!("Compute: VirGL verified"));}
}
fn action(r:Rect,n:i32)->Rect{rect(r.x+14,r.y+58+40*n,r.w-28,32)}
pub(super) fn draw(s:&Scene,d:Display,w:Window,clip:Rect) {
    let r=w.r;let x=r.x+16;let y=r.y+56;
    match w.kind {
        4=>for (i,label) in [b"Cycle terminal text size".as_slice(),b"Switch solid wallpaper",b"Load /disk/DESKTOP.RGB"].iter().enumerate(){
            let a=action(r,i as i32);button(d,a,clip,false);d.text(a.x+8,a.y+8,label,2,TEXT,clip);
        },
        5=>{
            let rows=&s.desk.telemetry.rows;let n=s.desk.telemetry.count;
            d.text(x,y,b"PID       STATE       CPU TICKS",1,LIGHT,clip);
            if n==0{d.text(x,y+20,b"No user processes",2,MUTED,clip);}
            for (i,p) in rows[..n].iter().enumerate(){
                if !overlaps(rect(x,y+20+i as i32*16,r.w-24,7),clip){continue;}
                let mut l=Line::EMPTY;let _=write!(l,"{:<9} {:<11} {}",p.pid,match p.state{1=>"ready",2=>"running",3=>"sleep",4=>"blocked",5=>"exited",_=>"unknown"},p.ticks);
                d.text(x,y+20+i as i32*16,l.bytes(),1,TEXT,clip);
            }
        }
        6=>{
            let a=&s.desk;
            d.text(x,y,a.phase.label().as_bytes(),2,LIGHT,clip);
            let busy=matches!(a.phase,Phase::Loading|Phase::Processing|Phase::Generating);
            for j in 0..10{let h=if busy{4+((s.ticks/100+j*3)%12) as i32}else{3};
                d.fill(rect(x+150+j as i32*5,y+16-h,3,h),clip,GOLD);}
            let cols=((r.w-36)/6).max(1) as usize;
            d.text(x,y+28,a.prompt.bytes(),1,MUTED,clip);
            for (i,chunk) in a.reply.bytes().chunks(cols).enumerate(){d.text(x,y+49+i as i32*12,chunk,1,TEXT,clip);}
            d.text(x,r.y+r.h-53,b"Local prompt / Enter to send",1,LIGHT,clip);
            d.text(x,r.y+r.h-32,a.draft.bytes(),1,TEXT,clip);
        }
        _=>{
            let a=action(r,0);button(d,a,clip,false);d.text(a.x+8,a.y+8,b"Clear notifications",2,TEXT,clip);
            for (i,l) in s.desk.notices[..s.desk.count].iter().rev().enumerate(){d.text(x,y+48+i as i32*20,l.bytes(),1,TEXT,clip);}
        }
    }
}
pub(super) fn click(s:&mut Scene,w:Window){
    if w.kind==4{
        if action(w.r,0).contains(s.x,s.y){s.font=s.font%3+1;s.desk.notify(b"Terminal font size changed");}
        if action(w.r,1).contains(s.x,s.y){s.desk.image.clear();s.desk.graphite=!s.desk.graphite;s.desk.wallpaper_rev=s.desk.wallpaper_rev.wrapping_add(1);s.desk.notify(b"Wallpaper color changed");}
        if action(w.r,2).contains(s.x,s.y){s.desk.wallpaper_rev=s.desk.wallpaper_rev.wrapping_add(1);let msg=match s.desk.image.select(){Ok(())=>"Wallpaper loaded",Err(e)=>e};s.desk.notify(msg.as_bytes());}
    }else if w.kind==7&&action(w.r,0).contains(s.x,s.y){if s.desk.count!=0{s.desk.count=0;s.desk.notice_rev=s.desk.notice_rev.wrapping_add(1);}}
}
pub(super) fn chat_key(s:&mut Scene,k:u8,shift:bool){
    let a=&mut s.desk;
    if k==0x0e{a.draft.len=a.draft.len.saturating_sub(1);return;}
    if k!=0x1c{if let Some(c)=key_ascii(k,shift){if a.draft.len<88{a.draft.bytes[a.draft.len]=c;a.draft.len+=1;}}return;}
    if a.phase==Phase::Offline{a.reply=Line::from(b"Local runtime unavailable. Reopen after mounting its disk.");return;}
    if a.draft.len==0||matches!(a.phase,Phase::Loading|Phase::Processing|Phase::Generating){return;}
    let fresh=a.pid==0;
    let result=if fresh{crate::process::spawn_ai_session_v4(a.draft.bytes(),false,false)}
        else{crate::process::send_ai_session(a.pid,a.draft.bytes()).map(|_|a.pid)};
    match result{
        Ok(pid)=>{a.pid=pid;a.turn=if fresh{1}else{a.turn.saturating_add(1)};
            a.phase=if fresh{Phase::Loading}else{Phase::Processing};a.prompt=a.draft;a.draft=Line::EMPTY;a.reply=Line::EMPTY;}
        Err(e)=>{a.reply=Line::from(e.as_bytes());a.phase=Phase::Error;a.notify(e.as_bytes());}
    }
}
pub(super) fn update(s:&mut Scene){
    let a=&mut s.desk;
    if a.pid==0{return;}
    if matches!(a.phase,Phase::Loading|Phase::Processing|Phase::Generating|Phase::Error){
    let mut path=Line::EMPTY;let _=write!(path,"/tmp/klr{}.txt",a.pid);
    let mut buf=[0;2048];
    if let Some(n)=crate::io::desktop_read(path.bytes(),&mut buf){
        let data=&buf[..n];let mut expected=Line::EMPTY;let _=write!(expected,"turn {}",a.turn);
        if data.starts_with(b"ERROR: "){a.reply=Line::from(data);a.phase=Phase::Error;}
        else if data.split(|&v|v==10).any(|line|line==expected.bytes()){
            let mut phase=Phase::Processing;
            for l in data.split(|&v|v==10){
                if let Some(text)=l.strip_prefix(b"Generated: "){a.reply=Line::from(text);phase=Phase::Generating;}
                if l==b"INFERENCE COMPLETE"{phase=Phase::Completed;}
            }
            if phase==Phase::Completed&&a.phase!=phase{a.notify(b"KLAREN response completed");}
            a.phase=phase;
        }
    }
    }
    let _guard=crate::scheduler::IrqGuard::new();
    if crate::scheduler::slot_for_pid(a.pid).is_none(){
        if a.phase!=Phase::Error{a.reply=Line::from(b"Local session ended");a.phase=Phase::Offline;}
        a.pid=0;
    }
}

pub(super) fn open_chat(s:&mut Scene){
    if s.desk.pid!=0{return;}
    let _guard=crate::scheduler::IrqGuard::new();
    s.desk.phase=match crate::diskfs::lookup(b"/disk/apps/KLAREN4.ELF"){
        Ok(file) if !file.dir=>Phase::Ready,_=>Phase::Offline,
    };
}

/// Optional VFS timestamp, expressed in UTC seconds until a calendar formatter is available.
pub(super) fn modified_label(utc_seconds:Option<i64>)->Line {
    let mut label=Line::EMPTY;
    match utc_seconds{Some(seconds)=>{let _=write!(label,"{}",seconds);},None=>{let _=label.write_str("—");}}
    label
}
