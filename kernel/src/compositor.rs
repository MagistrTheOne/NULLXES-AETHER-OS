//! Composer 3.0 GOLD. Native trusted kernel shell, bounded widgets and VFS viewer.
//! No web runtime, heap allocations, user surfaces or privileged command execution.
use core::{cell::UnsafeCell,fmt::{self,Write}};
use crate::{debug,graphics::{self,Display,Rect},input::Event,io::DesktopEntry};
mod theme;
mod widgets;
mod desktop;
mod windows;
use windows::{focus,launch,maximize};
mod wallpaper;
use theme::*;
use widgets::*;
const LINE_CAP:usize=256;
const CMD_CAP:usize=192;
const SCROLLBACK:usize=128;
const HISTORY:usize=32;
const EMPTY:Rect=Rect{x:0,y:0,w:0,h:0};
const MOUNTS:[&[u8];5]=[b"/",b"/bin",b"/tmp",b"/ipc",b"/disk"];
#[derive(Clone,Copy)]
struct Window{r:Rect,restore:Rect,kind:u8,visible:bool,maximized:bool}
const fn window(kind:u8)->Window{Window{r:EMPTY,restore:EMPTY,kind,visible:kind<3,maximized:false}}
#[derive(Clone,Copy,PartialEq,Eq)]
struct Line{bytes:[u8;LINE_CAP],len:usize}
impl Line{
    const EMPTY:Self=Self{bytes:[0;LINE_CAP],len:0};
    fn from(b:&[u8])->Self{let mut a=Self::EMPTY;let n=b.len().min(LINE_CAP);for (i,&v) in b[..n].iter().enumerate(){a.bytes[i]=if (32..=126).contains(&v){v}else{b'.'};}a.len=n;a}
    fn bytes(&self)->&[u8]{&self.bytes[..self.len]}
}
impl Write for Line{
    fn write_str(&mut self,s:&str)->fmt::Result{let n=s.len().min(LINE_CAP-self.len);self.bytes[self.len..self.len+n].copy_from_slice(&s.as_bytes()[..n]);self.len+=n;Ok(())}
}
struct Scene{
    desk:desktop::Desktop,windows:[Window;7],x:i32,y:i32,buttons:u8,drag:bool,online:bool,first_input:bool,
    net:crate::net::Status,net_open:bool,wifi:[u8;32],wifi_len:usize,
    file_first:usize,mount:usize,cwd:[u8;64],cwd_len:usize,gui_gen:u64,entries:[DesktopEntry;16],count:usize,selected:usize,preview:Line,
    lines:[Line;SCROLLBACK],line_count:usize,command:[u8;CMD_CAP],command_len:usize,
    caret:usize,select_input:bool,selected_line:Option<usize>,scroll:usize,font:i32,
    history:[Line;HISTORY],history_len:usize,history_pos:usize,draft:Line,shell_cwd:[u8;64],shell_cwd_len:usize,
    clipboard:crate::clipboard::Clipboard,
    last_refresh:u64,last_net:u64,ticks:u64,
    file_rev:u64,term_rev:u64,term_layout:TermLayout,
    gui_stamps:[crate::gui::SurfaceStamp;crate::scheduler::MAX],stats:RenderStats,
}
struct Global(UnsafeCell<Scene>);unsafe impl Sync for Global{}
static SCENE:Global=Global(UnsafeCell::new(Scene{
    desk:desktop::Desktop::new(),windows:[window(0),window(1),window(2),window(4),window(5),window(6),window(7)],x:0,y:0,buttons:0,drag:false,online:false,first_input:false,
    net:crate::net::Status{level:0,dns_failed:false,ipv4:None,gateway:false},net_open:false,wifi:[0;32],wifi_len:0,
    file_first:0,mount:0,cwd:[0;64],cwd_len:0,gui_gen:0,entries:[DesktopEntry::EMPTY;16],count:0,selected:usize::MAX,preview:Line::EMPTY,
    lines:[Line::EMPTY;SCROLLBACK],line_count:0,command:[0;CMD_CAP],command_len:0,
    caret:0,select_input:false,selected_line:None,scroll:0,font:2,
    history:[Line::EMPTY;HISTORY],history_len:0,history_pos:0,draft:Line::EMPTY,shell_cwd:[0;64],shell_cwd_len:0,
    last_refresh:0,last_net:0,ticks:0,
    file_rev:0,term_rev:0,term_layout:TermLayout::EMPTY,
    gui_stamps:[crate::gui::SurfaceStamp::EMPTY;crate::scheduler::MAX],stats:RenderStats::EMPTY,
    clipboard:crate::clipboard::Clipboard::new(),
}));
fn rect(x:i32,y:i32,w:i32,h:i32)->Rect{Rect{x,y,w,h}}
fn cursor(s:&Scene)->Rect{rect(s.x,s.y,10,17)}
fn nonempty(r:Rect)->bool{r.w>0&&r.h>0}
fn overlaps(a:Rect,b:Rect)->bool{nonempty(a.intersect(b))}
fn same_rect(a:Rect,b:Rect)->bool{(a.x,a.y,a.w,a.h)==(b.x,b.y,b.w,b.h)}
fn painted(r:Rect)->Rect{rect(r.x,r.y,r.w+4,r.h+6)}
fn area(r:Rect)->u64{(r.w.max(0)as u64)*(r.h.max(0)as u64)}
const DIRTY_CAP:usize=32;
struct Damage{regions:[Rect;DIRTY_CAP],len:usize,bounds:Rect,overflow:bool}
impl Damage{
    fn new(bounds:Rect)->Self{Self{regions:[EMPTY;DIRTY_CAP],len:0,bounds,overflow:false}}
    fn full(&mut self){self.regions[0]=self.bounds;self.len=1;}
    fn add(&mut self,r:Rect){
        let mut r=r.intersect(self.bounds);if !nonempty(r){return;}
        let mut i=0;
        // Restart after a merge because the bounding rectangle may intersect
        // a region previously visited. Disjoint/edge-touching regions stay separate.
        while i<self.len{
            if overlaps(r,self.regions[i]){
                r=r.union(self.regions[i]);self.len-=1;self.regions[i]=self.regions[self.len];i=0;
            }else{i+=1;}
        }
        if self.len==DIRTY_CAP{self.overflow=true;self.full();return;}
        self.regions[self.len]=r;self.len+=1;
    }
    fn content(&mut self,s:&Scene,kind:u8){
        if let Some(w)=s.windows.iter().find(|w|w.visible&&w.kind==kind){
            let r=w.r;self.add(rect(r.x+8,r.y+41,r.w-16,r.h-49));
        }
    }
    fn terminal(&mut self,s:&Scene,old:&TermView,new:&TermView){
        if old==new{return;}
        if old.revision!=new.revision||old.font!=new.font||old.line!=new.line||old.scroll!=new.scroll{
            self.content(s,2);
        }else if let Some(w)=s.windows.iter().find(|w|w.visible&&w.kind==2){
            let r=w.r;self.add(rect(r.x+8,r.y+r.h-36,r.w-16,28));
        }
    }
}
#[derive(Clone,Copy)]
struct RenderStats{
    batches:u64,regions:u64,pixels:u64,full:u64,overflows:u64,
    last_regions:u64,last_pixels:u64,last_tsc:u64,max_tsc:u64,last_ticks:u64,
}
impl RenderStats{const EMPTY:Self=Self{batches:0,regions:0,pixels:0,full:0,overflows:0,last_regions:0,last_pixels:0,last_tsc:0,max_tsc:0,last_ticks:0};}
fn stamp()->u64{
    // x86_64 TSC is optional on unusual CPUs; PIT elapsed ticks are also
    // recorded. No assumption about TSC frequency or host execution cycles.
    if unsafe{core::arch::x86_64::__cpuid(1)}.edx&(1<<4)==0{return 0;}
    let lo:u32;let hi:u32;
    unsafe{core::arch::asm!("lfence","rdtsc",out("eax")lo,out("edx")hi,options(nostack,preserves_flags));}
    (u64::from(hi)<<32)|u64::from(lo)
}
struct TermLayout{cols:usize,revision:u64,offsets:[usize;SCROLLBACK+1]}
impl TermLayout{const EMPTY:Self=Self{cols:0,revision:0,offsets:[0;SCROLLBACK+1]};}
fn update_term_layout(s:&mut Scene){
    let Some(w)=s.windows.iter().find(|w|w.kind==2)else{return;};
    let cols=term_cols(s,w.r);
    if s.term_layout.cols==cols&&s.term_layout.revision==s.term_rev{return;}
    s.term_layout.cols=cols;s.term_layout.revision=s.term_rev;s.term_layout.offsets[0]=0;
    for i in 0..s.line_count{s.term_layout.offsets[i+1]=s.term_layout.offsets[i]+line_rows(&s.lines[i],cols);}
}
#[derive(PartialEq,Eq)]
struct TermView{revision:u64,input:Line,caret:usize,select:bool,line:Option<usize>,scroll:usize,font:i32}
impl TermView{
    fn get(s:&Scene)->Self{Self{revision:s.term_rev,input:Line::from(&s.command[..s.command_len]),caret:s.caret,
        select:s.select_input,line:s.selected_line,scroll:s.scroll,font:s.font}}
}
#[derive(PartialEq,Eq)]
struct FileView{revision:u64,mount:usize,first:usize,cwd:Line,selected:usize,preview:Line}
impl FileView{fn get(s:&Scene)->Self{Self{revision:s.file_rev,mount:s.mount,first:s.file_first,cwd:Line::from(&s.cwd[..s.cwd_len]),selected:s.selected,preview:s.preview}}}
fn window_changes(old:&[Window;7],s:&Scene,d:Display,damage:&mut Damage){
    let old_focus=old.iter().rposition(|w|w.visible).map(|i|old[i].kind);
    let new_focus=active(s).map(|i|s.windows[i].kind);
    for (i,w) in old.iter().enumerate(){
        let Some(j)=s.windows.iter().position(|v|v.kind==w.kind)else{continue;};
        let v=s.windows[j];
        if w.visible!=v.visible{
            damage.add(dock_button(d,i32::from(w.kind)));
        }
        if w.visible!=v.visible||!same_rect(w.r,v.r)||w.maximized!=v.maximized||
           (old_focus==Some(w.kind))!=(new_focus==Some(w.kind)){
            if w.visible{damage.add(painted(w.r));}
            if v.visible{damage.add(painted(v.r));}
        }
        // Only a changed overlap needs recomposition when relative z-order
        // changes but neither window moves nor changes visibility.
        if w.visible&&v.visible{
            for u in &old[i+1..]{
                if !u.visible{continue;}
                if let Some(k)=s.windows.iter().position(|n|n.kind==u.kind&&n.visible){
                    if j>k{damage.add(painted(w.r).intersect(painted(u.r)));damage.add(painted(v.r).intersect(painted(s.windows[k].r)));}
                }
            }
        }
    }
}
fn surface_rect(v:crate::gui::SurfaceStamp)->Option<Rect>{v.rect.map(|(x,y,w,h)|rect(x,y,w,h))}
fn update_surfaces(s:&mut Scene,d:Display,damage:&mut Damage){
    let generation=crate::gui::generation();if generation==s.gui_gen{return;}
    let next=crate::gui::surface_stamps(d);
    for i in 1..crate::scheduler::MAX{
        if next[i]!=s.gui_stamps[i]{
            if let Some(r)=surface_rect(s.gui_stamps[i]){damage.add(r);}
            if let Some(r)=surface_rect(next[i]){damage.add(r);}
        }
    }
    s.gui_stamps=next;s.gui_gen=generation;
}
fn host_wifi()->([u8;32],usize){
    use crate::drivers::{inb,outw};
    fn read32()->u32{let mut b=[0;4];for v in &mut b{*v=crate::drivers::inb(0x511);}u32::from_be_bytes(b)}
    outw(0x510,0);
    if [inb(0x511),inb(0x511),inb(0x511),inb(0x511)]!=*b"QEMU"{return ([0;32],0);}
    outw(0x510,0x19);
    let count=read32();
    if count>512{return ([0;32],0);}
    for _ in 0..count{
        let size=read32();
        let selector=u16::from_be_bytes([inb(0x511),inb(0x511)]);
        let _=inb(0x511);let _=inb(0x511);
        let mut name=[0;56];for b in &mut name{*b=inb(0x511);}
        let key=b"opt/nullxes/host-wifi";
        if name.starts_with(key)&&name[key.len()]==0&&selector>=0x20&&size<=32{
            outw(0x510,selector);
            let mut data=[0;32];let mut len=0;
            for b in data.iter_mut().take(size as usize){
                let v=inb(0x511);
                if v==0{break;}
                *b=match v{b'a'..=b'z'|b'A'..=b'Z'|b'0'..=b'9'|b' '|b'-'|b'_'|b'.'|b'/'=>v,_=>b'-'};
                len+=1;
            }
            return (data,len);
        }
    }
    ([0;32],0)
}

fn net_label(s:&Scene)->&'static[u8]{match s.net.level{0=>b"OFFLINE",1=>b"LINK",2=>b"ARP",3=>b"DHCP",4=>b"LAN",_=>b"DNS OK"}}
fn net_color(s:&Scene)->u32{match s.net.level{0=>0xe16b6b,1..=3=>GOLD,4 if s.net.dns_failed=>0xd9a64c,4=>0x8aaec8,_=>0x6bc78a}}
fn net_area(d:Display)->Rect{rect(d.width-152,0,152,48)}
fn popup(d:Display)->Rect{rect((d.width-430).max(8),58,(d.width-16).min(414),(d.height-76).min(226))}
fn dock(d:Display)->Rect{rect((d.width-8*dock_step(d))/2,d.height-76,8*dock_step(d),64)}
fn dock_step(d:Display)->i32{(d.width/8).clamp(34,58)}
fn dock_button(d:Display,i:i32)->Rect{let r=dock(d);rect(r.x+2+i*dock_step(d),r.y+5,dock_step(d)-4,54)}
fn sidebar(d:Display,i:i32)->Rect{rect(10,70+i*62,54,54).intersect(d.bounds())}
fn title(k:u8)->&'static[u8]{match k{0=>b"System",1=>b"Files",2=>b"Aether Terminal",4=>b"Settings",5=>b"Task Manager",6=>b"KLAREN Chat",_=>b"Notifications"}}
fn close_button(r:Rect)->Rect{rect(r.x+r.w-34,r.y+6,26,26)}
fn max_button(r:Rect)->Rect{rect(r.x+r.w-66,r.y+6,26,26)}
fn min_button(r:Rect)->Rect{rect(r.x+r.w-98,r.y+6,26,26)}
fn mount_button(r:Rect,i:usize)->Rect{let width=(r.w-24)/5;rect(r.x+12+i as i32*width,r.y+52,width-5,30)}
fn file_row(r:Rect,i:usize)->Rect{rect(r.x+12,r.y+102+i as i32*34,r.w-24,30)}
fn shown_rows(r:Rect)->usize{((r.h-168).max(0)/34)as usize}
fn active(s:&Scene)->Option<usize>{s.windows.iter().rposition(|w|w.visible)}
fn push(s:&mut Scene,l:Line){
    if s.line_count==s.lines.len(){s.lines.rotate_left(1);s.line_count-=1;s.selected_line=s.selected_line.and_then(|i|i.checked_sub(1));}
    s.lines[s.line_count]=l;s.line_count+=1;s.term_rev=s.term_rev.wrapping_add(1);
}
fn say(s:&mut Scene,b:&[u8]){push(s,Line::from(b));}
fn refresh(s:&mut Scene){
    let old=s.entries;let count=s.count;
    if s.cwd_len==0{s.cwd[0]=b'/';s.cwd_len=1;}
    s.count=match crate::io::list_path(&s.cwd[..s.cwd_len],&mut s.entries){Ok(n)=>n,Err(e)=>{s.preview=Line::from(e.as_bytes());0}};
    if s.selected>=s.count{s.selected=usize::MAX;s.preview=Line::EMPTY;}
    if count!=s.count||old[..count]!=s.entries[..s.count]{s.file_rev=s.file_rev.wrapping_add(1);}
}
fn mount(s:&mut Scene,m:usize){
    s.file_first=0;s.mount=m;s.cwd.fill(0);s.cwd[..MOUNTS[m].len()].copy_from_slice(MOUNTS[m]);s.cwd_len=MOUNTS[m].len();
    s.selected=usize::MAX;s.preview=Line::EMPTY;refresh(s);
}
fn child(s:&Scene,e:DesktopEntry)->Option<([u8;64],usize)>{
    let n=s.cwd_len+1+e.len;if n>64{return None;}
    let mut p=[0;64];p[..s.cwd_len].copy_from_slice(&s.cwd[..s.cwd_len]);p[s.cwd_len]=b'/';
    p[s.cwd_len+1..n].copy_from_slice(&e.name[..e.len]);Some((p,n))
}
fn up(s:&mut Scene){
    if s.cwd_len<=MOUNTS[s.mount].len(){mount(s,0);return;}
    if let Some(i)=s.cwd[..s.cwd_len].iter().rposition(|&b|b==b'/'){s.cwd_len=i.max(1);}
    s.selected=usize::MAX;s.preview=Line::EMPTY;refresh(s);
}
fn preview(s:&mut Scene,i:usize){
    if i>=s.count{return;}
    s.selected=i;let e=s.entries[i];
    let Some((path,len))=child(s,e)else{s.preview=Line::from(b"Path too long");return;};
    if e.kind==4{s.cwd=path;s.cwd_len=len;s.selected=usize::MAX;s.preview=Line::EMPTY;refresh(s);return;}
    if e.kind!=2&&e.kind!=5{s.preview=Line::from(if e.kind==1{b"ELF executable - read only"}else{b"IPC pipe - not consumed"});return;}
    let mut b=[0u8;96];
    match crate::io::desktop_read(&path[..len],&mut b){
        Some(n)=>{
            s.preview=if n==0{Line::from(b"Empty file")}else{Line::from(&b[..n])};
            debug::write(if e.kind==5{b"AETHER DESKTOP DISK FILE READ\n"}else{b"AETHER DESKTOP RAMFS PREVIEW READ\n"});
        }
        None=>s.preview=Line::from(b"Read unavailable"),
    }
}

fn clear_output(s:&mut Scene){if s.line_count!=0{s.term_rev=s.term_rev.wrapping_add(1);}s.line_count=0;s.scroll=0;s.selected_line=None;}
fn clear_input(s:&mut Scene){s.command_len=0;s.caret=0;s.select_input=false;}
fn insert_input(s:&mut Scene,data:&[u8])->bool{
    let base=if s.select_input{0}else{s.command_len};
    if data.len()>CMD_CAP-base{return false;}
    if s.select_input{clear_input(s);}
    s.command.copy_within(s.caret..s.command_len,s.caret+data.len());
    s.command[s.caret..s.caret+data.len()].copy_from_slice(data);
    s.caret+=data.len();s.command_len+=data.len();
    s.scroll=0;s.selected_line=None;true
}
fn append_clip(s:&mut Scene,v:crate::clipboard::Text){
    if v.len==0{return;}
    if !insert_input(s,&v.bytes[..v.len]){say(s,b"Clipboard does not fit command buffer");return;}
    debug::write(b"AETHER TERMINAL CLIPBOARD PASTE\n");
}
fn set_command(s:&mut Scene,line:Line){
    let n=line.len.min(CMD_CAP);s.command[..n].copy_from_slice(&line.bytes[..n]);
    s.command_len=n;s.caret=n;s.select_input=false;s.scroll=0;s.selected_line=None;
}
fn remember(s:&mut Scene,line:Line){
    if line.len!=0&&(s.history_len==0||s.history[s.history_len-1].bytes()!=line.bytes()){
        if s.history_len==HISTORY{s.history.rotate_left(1);s.history_len-=1;}
        s.history[s.history_len]=line;s.history_len+=1;
    }
    s.history_pos=s.history_len;s.draft=Line::EMPTY;
}
fn recall(s:&mut Scene,older:bool){
    if older{
        if s.history_pos==0{return;}
        if s.history_pos==s.history_len{s.draft=Line::from(&s.command[..s.command_len]);}
        s.history_pos-=1;let l=s.history[s.history_pos];set_command(s,l);
    }else if s.history_pos<s.history_len{
        s.history_pos+=1;let l=if s.history_pos==s.history_len{s.draft}else{s.history[s.history_pos]};set_command(s,l);
    }
}
fn term_cols(s:&Scene,r:Rect)->usize{((r.w-36).max(6*s.font)/(6*s.font))as usize}
fn term_rows(s:&Scene,r:Rect)->usize{((r.h-110).max(0)/(10*s.font))as usize}
fn line_rows(l:&Line,cols:usize)->usize{l.len.max(1).div_ceil(cols)}
fn term_total(s:&Scene,cols:usize)->usize{s.lines[..s.line_count].iter().map(|l|line_rows(l,cols)).sum()}
fn term_first(s:&Scene,r:Rect)->usize{
    let total=term_total(s,term_cols(s,r));let rows=term_rows(s,r);
    total.saturating_sub(rows).saturating_sub(s.scroll)
}
fn selected_at(s:&Scene,r:Rect,y:i32)->Option<usize>{
    if y<r.y+60||y>=r.y+60+term_rows(s,r)as i32*10*s.font{return None;}
    let mut row=term_first(s,r)+(y-r.y-60)as usize/(10*s.font)as usize;
    let cols=term_cols(s,r);
    for (i,l) in s.lines[..s.line_count].iter().enumerate(){
        let n=line_rows(l,cols);if row<n{return Some(i);}row-=n;
    }None
}
fn edit_key(s:&mut Scene,r:Rect,k:u8){
    match k{
        0x48=>recall(s,true),0x50=>recall(s,false),
        0x4b=>{s.select_input=false;s.caret=s.caret.saturating_sub(1);}
        0x4d=>{s.select_input=false;s.caret=(s.caret+1).min(s.command_len);}
        0x47=>{s.select_input=false;s.caret=0;}
        0x4f=>{s.select_input=false;s.caret=s.command_len;}
        0x53=>{if s.select_input{clear_input(s);}else if s.caret<s.command_len{
            s.command.copy_within(s.caret+1..s.command_len,s.caret);s.command_len-=1;
        }}
        0x49=>{let max=term_total(s,term_cols(s,r)).saturating_sub(term_rows(s,r));s.scroll=(s.scroll+term_rows(s,r).max(1)).min(max);}
        0x51=>{s.scroll=s.scroll.saturating_sub(term_rows(s,r).max(1));}
        _=>{}
    }
}
fn copy_output(s:&mut Scene){
    let mut b=[0u8;crate::clipboard::COPY_CAP];let mut first=s.line_count;let mut size=0;
    while first>0{
        let n=s.lines[first-1].len+1;
        if size+n>b.len(){break;}first-=1;size+=n;
    }
    let mut n=0;
    for l in &s.lines[first..s.line_count]{
        b[n..n+l.len].copy_from_slice(l.bytes());n+=l.len;b[n]=b'\n';n+=1;
    }
    if n==0{say(s,b"No terminal output");return;}
    let ok=s.clipboard.copy(&b[..n]);
    say(s,if ok{b"Output queued to Windows clipboard"}else{b"Clipboard bridge unavailable / busy"});
    if ok{debug::write(b"AETHER TERMINAL TRANSCRIPT COPY QUEUED\n");}
}
fn copy_selected(s:&mut Scene){
    if let Some(i)=s.selected_line.filter(|&i|i<s.line_count){
        let l=s.lines[i];let ok=s.clipboard.copy(l.bytes());say(s,if ok{b"Line queued to clipboard"}else{b"Local clipboard only / bridge busy"});
    }else if s.command_len!=0{
        let ok=s.clipboard.copy(&s.command[..s.command_len]);say(s,if ok{b"Input queued to clipboard"}else{b"Local clipboard only / bridge busy"});
    }else{copy_output(s);}
}
fn shell_path(s:&Scene,arg:&[u8])->Option<Line>{
    // Canonicalize bounded slash/backslash paths with . and .. components.
    if arg.iter().any(|&v|v<=32||v>=127||v==b':'||v==b'"'||v==b'*'||v==b'?'){return None;}
    let mut p=Line::from(b"/");
    if !arg.starts_with(b"/")&&!arg.starts_with(b"\\")&&s.shell_cwd_len!=0{p=Line::from(&s.shell_cwd[..s.shell_cwd_len]);}
    for c in arg.split(|&v|v==b'/'||v==b'\\'){
        if c.is_empty()||c==b"."{continue;}
        if c==b".."{p.len=p.bytes().iter().rposition(|&v|v==b'/').unwrap_or(0).max(1);continue;}
        let slash=usize::from(p.len>1);
        if p.len+slash+c.len()>64{return None;}
        if slash!=0{p.bytes[p.len]=b'/';p.len+=1;}
        p.bytes[p.len..p.len+c.len()].copy_from_slice(c);p.len+=c.len();
    }
    Some(p)
}
fn shell_cd(s:&mut Scene,arg:&[u8]){
    let Some(p)=shell_path(s,arg)else{say(s,b"Invalid path");return;};
    let mut entries=[DesktopEntry::EMPTY;16];
    if p.bytes()!=b"/"&&crate::io::list_path(p.bytes(),&mut entries).is_err(){say(s,b"Directory not found");return;}
    s.shell_cwd[..p.len].copy_from_slice(p.bytes());s.shell_cwd_len=p.len;say(s,p.bytes());
}
fn shell_dir(s:&mut Scene,arg:&[u8]){
    let Some(p)=shell_path(s,arg)else{say(s,b"Invalid path");return;};
    if p.bytes()==b"/"{say(s,b"/bin  /tmp  /ipc  /disk  /data");return;}
    let mut entries=[DesktopEntry::EMPTY;16];
    match crate::io::list_path(p.bytes(),&mut entries){
        Ok(n)=>{if n==0{say(s,b"(empty)");}
            for e in &entries[..n]{let mut l=Line::from(&e.name[..e.len]);
                if e.kind==4{let _=l.write_str("/");}else{let _=write!(l,"  {} bytes",e.size);}push(s,l);}
        }
        Err(e)=>say(s,e.as_bytes()),
    }
}
fn shell_copy(s:&mut Scene,arg:&[u8]){
    let Some(i)=arg.iter().position(|&b|b==b' ')else{say(s,b"Usage: copy SOURCE DEST");return;};
    let (Some(src),Some(dst))=(shell_path(s,&arg[..i]),shell_path(s,&arg[i+1..]))else{say(s,b"Invalid path");return;};
    if src.bytes()==dst.bytes(){say(s,b"Source and destination are identical");return;}
    let mut b=[0u8;4097];
    let Some(n)=crate::io::desktop_read(src.bytes(),&mut b)else{say(s,b"Source file unavailable");return;};
    if n>4096{say(s,b"Copy limit: 4096 bytes");return;}
    // Explicit /data destination is the validated NVMe data volume.
    // Copy remains create-only, boot disk remains read-only.
    if dst.bytes().starts_with(b"/data/"){
        match crate::datafs::create(dst.bytes(),&b[..n]){
            Ok(())=>{let mut l=Line::EMPTY;let _=write!(l,"Persisted {} bytes",n);push(s,l);}
            Err(e)=>say(s,e.as_bytes()),
        }return;
    }
    let result=crate::io::desktop_mutate(100,dst.bytes(),b"",0);
    if let Err(e)=result{let mut l=Line::EMPTY;let _=write!(l,"Copy errno {}",e);push(s,l);return;}
    if let Err(e)=crate::io::desktop_write(dst.bytes(),&b[..n]){
        let _=crate::io::desktop_mutate(17,dst.bytes(),b"",0);
        let mut l=Line::EMPTY;let _=write!(l,"Copy errno {}",e);push(s,l);return;
    }
    let mut l=Line::EMPTY;let _=write!(l,"Copied {} bytes",n);push(s,l);refresh(s);
}
fn copy_report(s:&mut Scene,p:&[u8]){
    let Some(pid)=core::str::from_utf8(p).ok().and_then(|v|v.parse::<u64>().ok())else{say(s,b"Invalid PID");return;};
    let mut path=Line::EMPTY;let _=write!(path,"/tmp/klr{}.txt",pid);
    let mut b=[0u8;crate::clipboard::COPY_CAP];
    match crate::io::desktop_read(path.bytes(),&mut b){
        Some(n) if n!=0=>{
            let ok=s.clipboard.copy(&b[..n]);
            say(s,if ok{b"AI report queued to Windows clipboard"}else{b"Clipboard bridge unavailable / busy"});
        }
        _=>say(s,b"Report not found / runtime not finished"),
    }
}
fn shell_type(s:&mut Scene,arg:&[u8]){
    let Some(p)=shell_path(s,arg)else{say(s,b"Invalid path");return;};
    let mut b=[0u8;4096];
    match crate::io::desktop_read(p.bytes(),&mut b){
        Some(n)=>{
            for l in b[..n].split(|&v|v==b'\n'){
                let l=l.strip_suffix(b"\r").unwrap_or(l);
                if l.is_empty(){say(s,b"");}else{for part in l.chunks(LINE_CAP){say(s,part);}}
            }
            if n==b.len(){say(s,b"Read limit: 4096 bytes");}
            if p.bytes().starts_with(b"/disk/"){debug::write(b"AETHER TERMINAL DISK FILE READ\n");}
        }
        None=>say(s,b"File not found / access denied"),
    }
}
fn terminal_focus(s:&Scene)->Option<usize>{
    if s.net_open||crate::gui::has_focus(){return None;}
    active(s).filter(|&i|s.windows[i].kind==2)
}
fn execute(s:&mut Scene){
    let mut command=Line::from(&s.command[..s.command_len]);
    s.scroll=0;s.selected_line=None;
    remember(s,command);
    let mut echo=Line::from(b"$ ");let _=echo.write_str(core::str::from_utf8(command.bytes()).unwrap_or(""));push(s,echo);
    clear_input(s);
    // CMD-like case-insensitive verb, preserve argument bytes.
    let end=command.bytes().iter().position(|&b|b==b' ').unwrap_or(command.len);
    command.bytes[..end].make_ascii_lowercase();
    let c=command.bytes();
    if c==b"clear"||c==b"cls"{clear_output(s);}
    else if let Some(app)=c.strip_prefix(b"open "){match app{b"settings"=>launch(s,4),b"tasks"=>launch(s,5),b"chat"=>launch(s,6),b"notifications"=>launch(s,7),b"files"=>launch(s,1),_=>say(s,b"open settings | tasks | chat | notifications | files")}}
    else if c==b"copyout"{copy_output(s);}
    else if let Some(p)=c.strip_prefix(b"copylog "){copy_report(s,p);}
    else if let Some(p)=c.strip_prefix(b"copy "){shell_copy(s,p);}
    else if c==b"history"||c==b"doskey /history"{
        for i in 0..s.history_len{let l=s.history[i];push(s,l);}
    }
    else if c==b"pwd"||c==b"cd"{let l=Line::from(&s.shell_cwd[..s.shell_cwd_len]);say(s,l.bytes());}
    else if let Some(p)=c.strip_prefix(b"cd "){shell_cd(s,p);}
    else if c==b"echo"{say(s,b"");}
    else if let Some(p)=c.strip_prefix(b"echo "){say(s,p);}
    else if c==b"exit"{if let Some(i)=terminal_focus(s){s.windows[i].visible=false;}}
    else if c==b"renderstats"{
        let v=s.stats;
        for (label,n) in [
            ("Batches",v.batches),("Dirty regions total",v.regions),("Dirty pixels total",v.pixels),
            ("Full-screen redraws",v.full),("Damage overflow fallbacks",v.overflows),
            ("Last regions",v.last_regions),("Last dirty pixels",v.last_pixels),
            ("Last render + present TSC ticks",v.last_tsc),("Max render + present TSC ticks",v.max_tsc),
            ("Last render + present PIT ticks (10ms)",v.last_ticks)
        ]{let mut l=Line::EMPTY;let _=write!(l,"{}: {}",label,n);push(s,l);}
    }
    else if c==b"presentstats"{
        if let Some((queued,phase,submitted,completed,merged,waits))=crate::gpu::present_stats(){
            for (label,n) in [("Pending regions",queued as u64),("Present phase",phase as u64),("Transfers submitted",submitted),("Flushes completed",completed),("Coalesced regions",merged),("Sync queue drains",waits)]{
                let mut l=Line::EMPTY;let _=write!(l,"{}: {}",label,n);push(s,l);
            }
        }else{say(s,b"GPU present unavailable");}
    }
    else if c==b"storage"{
        let mut l=Line::EMPTY;
        if let Some(n)=crate::storage::capacity(){let _=write!(l,"AHCI boot (RO): {} sectors",n);push(s,l);}else{say(s,b"AHCI boot offline");}
        if let Some(n)=crate::nvme::capacity(){let mut l=Line::EMPTY;let _=write!(l,"NVMe: {} sectors",n);push(s,l);}else{say(s,b"NVMe offline/absent");}
        say(s,crate::datafs::status().as_bytes());
    }
    else if let Some(p)=c.strip_prefix(b"persistdel "){
        let mut path=Line::from(b"/data/");let _=path.write_str(core::str::from_utf8(p).unwrap_or(""));
        match crate::datafs::remove(path.bytes()){Ok(())=>say(s,b"Persistent file removed"),Err(e)=>say(s,e.as_bytes())}
    }
    else if let Some(p)=c.strip_prefix(b"persist ").or_else(||c.strip_prefix(b"persistset ")){
        if let Some(i)=p.iter().position(|&b|b==b' '){
            let mut path=Line::from(b"/data/");let name=&p[..i];
            if let Ok(name)=core::str::from_utf8(name){let _=path.write_str(name);}
            let result=if c.starts_with(b"persistset "){crate::datafs::replace(path.bytes(),&p[i+1..])}else{crate::datafs::create(path.bytes(),&p[i+1..])};
            match result{
                Ok(())=>say(s,b"Persistent file committed"),
                Err(e)=>say(s,e.as_bytes()),
            }
        }else{say(s,b"Usage: persist NAME.EXT TEXT");}
    }
    else if c==b"cpuinfo"{
        let t=crate::smp::topology();let (ap,bsp_jobs,ap_jobs)=crate::work::cpu_status();
        for (label,n) in [("MADT enabled CPUs",t.enabled as u64),("Online-capable only",t.capable as u64),("BSP APIC ID",t.bsp as u64),("IOAPIC descriptors",t.ioapics as u64),("Online compute CPUs",if ap{2}else{1}),("Ring3 scheduling CPUs",1),("BSP compute jobs",bsp_jobs),("AP compute jobs",ap_jobs)]{
            let mut l=Line::EMPTY;let _=write!(l,"{}: {}",label,n);push(s,l);
        }
        for &id in &t.ids[..t.count]{let mut l=Line::EMPTY;let _=write!(l,"Enabled APIC ID: {}",id);push(s,l);}
        say(s,b"IRQ routing: legacy PIC/PIT");
    }
    else if c==b"resolution"{
        if let Some(d)=graphics::display(){let mut l=Line::EMPTY;let _=write!(l,"Native framebuffer: {} x {}",d.width,d.height);push(s,l);}
    }
    else if let Some(p)=c.strip_prefix(b"font "){
        match p{b"1"=>s.font=1,b"2"=>s.font=2,b"3"=>s.font=3,_=>say(s,b"Usage: font 1|2|3")}
    }
    else if c==b"help"{say(s,b"help version uptime mem net clear");say(s,b"open settings | tasks | chat | notifications | files");say(s,b"ls /disk  cat PATH  mkdir PATH  touch PATH");say(s,b"write PATH TEXT  rm PATH");say(s,b"mv OLD NEW  chmod MODE PATH");say(s,b"exec /disk/apps/panel.elf  ps  kill PID");say(s,b"cpu  shm  gpu  dot ap 1 2 3 4  jobs  jobcancel");say(s,b"matmul ap 2 1 2 3 4 5 6 7 8");say(s,b"gpucaps gpuctx gpuclose");say(s,b"gpufeatures gpuclear gpuadd");say(s,b"gpubuf gpubufclose gputensor");say(s,b"gpumat gpufmat gpufadd gpufmul");say(s,b"gpujobs gpucancel gpubatch N");say(s,b"gpubatchdot N");say(s,b"klaren  klrlog PID");say(s,b"ask TEXT  askgpu TEXT");say(s,b"ask3 TEXT  askgpu3 TEXT");say(s,b"chat3 PID TEXT  kill PID");say(s,b"ask4 TEXT  askgpu4 TEXT");say(s,b"askmoe TEXT  askmoegpu TEXT");say(s,b"chat4 PID TEXT");say(s,b"dir [PATH]  cd PATH  pwd  type PATH  echo TEXT");say(s,b"cls ver history doskey /history exit");say(s,b"md rd del ren copy SRC DEST");say(s,b"copyout copylog PID resolution font 1|2|3");say(s,b"renderstats / presentstats - diagnostics");say(s,b"storage | dir /data | persist NAME.EXT TEXT");say(s,b"persistset NAME.EXT TEXT | persistdel NAME.EXT");say(s,b"cpuinfo - validated MADT topology");say(s,b"tasklist ipconfig");say(s,b"Up/Down history; PgUp/PgDn scroll; Ctrl+Shift+C output");}
    else if c==b"version"||c==b"ver"{say(s,b"NULLXES AETHER OS / x86_64");say(s,b"Native Rust shell / Composer 3.0 GOLD");}
    else if c==b"uptime"{let mut l=Line::EMPTY;let _=write!(l,"Uptime: {} s",crate::timer::ticks()/100);push(s,l);}
    else if c==b"mem"{let mut l=Line::EMPTY;let _=write!(l,"PMM free: {} MiB",crate::memory::free_count()/256);push(s,l);say(s,b"User VA 1024 MiB / private quota 256 MiB");let (m,f)=crate::memory::high_counts();let mut l=Line::EMPTY;let _=write!(l,"PMM above 4 GiB: {} MiB / free {} MiB",m/256,f/256);push(s,l);}
    else if c==b"net"||c==b"ipconfig"{
        let mut l=Line::from(b"Status: ");let _=l.write_str(core::str::from_utf8(net_label(s)).unwrap_or(""));push(s,l);
        if let Some([a,b,c,d])=s.net.ipv4{let mut l=Line::EMPTY;let _=write!(l,"IPv4: {}.{}.{}.{}",a,b,c,d);push(s,l);}else{say(s,b"IPv4: not assigned");}
        say(s,if s.net.dns_failed{b"DNS: failed"}else if s.net.level>=5{b"DNS: A answer"}else{b"DNS: pending"});
    }
    else if c==b"gpu"{
        let (online,features,capsets,resources,negotiated,known,contexts)=crate::gpu::status();
        say(s,if online{b"VirtIO GPU: 2D online"}else{b"VirtIO GPU: offline"});
        say(s,if online&&negotiated&1!=0{b"VIRGL context transport online"}else if features&1!=0{b"VIRGL offered / inactive"}else{b"VIRGL not advertised"});
        let mut l=Line::EMPTY;
        if capsets==u32::MAX{let _=l.write_str("Capset count: unknown");}
        else{let _=write!(l,"Capset count: {}",capsets);}
        push(s,l);
        let mut l=Line::EMPTY;let _=write!(l,"Offscreen resources: {}",resources);push(s,l);
        let mut l=Line::EMPTY;let _=write!(l,"Known capsets: {} / contexts: {}",known,contexts);push(s,l);
        say(s,if crate::gpu::compute_verified(){b"GPU compute: readback verified"}else{b"GPU compute: not verified"});
    }
    else if c==b"gputensor"{
        let (buffers,queued,done,handle,shaders)=crate::gpu::shell_tensor_status();
        let mut l=Line::EMPTY;let _=write!(l,"Tensor buffers: {} / 8",buffers);push(s,l);
        let mut l=Line::EMPTY;let _=write!(l,"Queued: {} / completed: {}",queued,done);push(s,l);
        let mut l=Line::EMPTY;let _=write!(l,"Shell buffer: {}",handle);push(s,l);
        let mut l=Line::EMPTY;let _=write!(l,"Cached shaders: {}",shaders.count_ones());push(s,l);
    }
    else if c==b"gpubuf"||c==b"gpubufclose"{
        let mut l=Line::EMPTY;
        match crate::gpu::shell_buffer(c==b"gpubuf"){
            Ok(h)=>{if c==b"gpubuf"{let _=write!(l,"GPU buffer {} / 65536 bytes",h);}else{let _=l.write_str("GPU buffer closed");}}
            Err(e)=>{let _=write!(l,"GPU buffer errno {}",e);}
        }
        push(s,l);
    }
    else if c.starts_with(b"gpumat ")||c.starts_with(b"gpufmat ")||c.starts_with(b"gpufadd ")||c.starts_with(b"gpufmul "){
        let res=(||->Result<u64,i64>{
            let raw=core::str::from_utf8(c).map_err(|_|-22i64)?;
            let mut words=raw.split_ascii_whitespace();
            let op=match words.next(){Some("gpumat")=>1,Some("gpufmat")=>2,Some("gpufadd")=>3,Some("gpufmul")=>4,_=>return Err(-22)};
            let mut input=[0u32;8];
            for v in &mut input{
                let word=words.next().ok_or(-22i64)?;
                *v=if op==1{word.parse::<u32>().map_err(|_|-22i64)?}else{crate::gpu::shell_fp(word)?};
            }
            if words.next().is_some(){return Err(-22);}
            crate::gpu::shell_submit(op,input)
        })();
        let mut l=Line::EMPTY;
        match res{
            Ok(h)=>{let _=write!(l,"GPU job {} queued. Type gpujobs.",h);}
            Err(e)=>{let _=write!(l,"GPU tensor errno {}",e);}
        }
        push(s,l);
    }
    else if let Some(n)=c.strip_prefix(b"gpubatchdot "){
        let res=core::str::from_utf8(n).ok().and_then(|v|v.parse::<u64>().ok()).ok_or(-22i64).and_then(crate::gpu::shell_dot_batch);
        let mut l=Line::EMPTY;
        match res{Ok(h)=>{let _=write!(l,"GPU dot batch {} queued.",h);},Err(e)=>{let _=write!(l,"GPU dot errno {}",e);}}
        push(s,l);
    }
    else if let Some(n)=c.strip_prefix(b"gpubatch "){
        let res=core::str::from_utf8(n).ok().and_then(|v|v.parse::<u64>().ok()).ok_or(-22i64).and_then(crate::gpu::shell_batch);
        let mut l=Line::EMPTY;
        match res{Ok(h)=>{let _=write!(l,"GPU batch {} queued. Type gpujobs.",h);},Err(e)=>{let _=write!(l,"GPU batch errno {}",e);}}
        push(s,l);
    }
    else if c==b"gpujobs"{
        match crate::gpu::shell_job(){
            Ok(Some(j))=>{
                let mut l=Line::EMPTY;let _=write!(l,"GPU job {} complete",j.handle);push(s,l);
                let mut l=Line::EMPTY;
                for (i,v) in j.words.into_iter().enumerate(){
                    if j.op==1{let _=write!(l,"{} ",v);}
                    else if let Some(n)=crate::gpu::shell_fp_integer(v){let _=write!(l,"{} ",n);}
                    else{let _=write!(l,"0x{:08x} ",v);}
                    if matches!(j.op,1|2)&&i%2==1{push(s,l);l=Line::EMPTY;}
                }
                if !matches!(j.op,1|2){push(s,l);}
                                if matches!(j.op,5|6){let mut l=Line::EMPTY;let _=write!(l,"Batch: {} records / {} values",j.records,j.records*4);push(s,l);}
                say(s,if j.exact{b"Exact reference match"}else{b"FP32 readback / no exact reference"});
            }
            Ok(None)=>say(s,b"No GPU shell job"),
            Err(-11)=>say(s,b"GPU job pending"),
            Err(e)=>{let mut l=Line::EMPTY;let _=write!(l,"GPU job errno {}",e);push(s,l);}
        }
    }
    else if c==b"gpucancel"{
        match crate::gpu::shell_cancel(){Ok(())=>say(s,b"GPU job cancelled"),Err(e)=>{let mut l=Line::EMPTY;let _=write!(l,"GPU cancel errno {}",e);push(s,l);}}
    }
    else if c==b"gpufeatures"{
        match crate::gpu::shell_features(){
            Ok(c)=>{
                say(s,b"Host renderer:");
                for chunk in c.renderer().chunks(30){say(s,chunk);}
                let mut l=Line::EMPTY;let _=write!(l,"Capset {} v{} / {} B",c.id,c.version,c.bytes);push(s,l);
                let mut l=Line::EMPTY;let _=write!(l,"GLSL {} flags {:08x}",c.glsl,c.flags);push(s,l);
                let mut l=Line::EMPTY;let _=write!(l,"SSBO {} / invocations {}",c.ssbo,c.invocations);push(s,l);
                let mut l=Line::EMPTY;let _=write!(l,"Grid {} {} {}",c.grid[0],c.grid[1],c.grid[2]);push(s,l);
                let mut l=Line::EMPTY;let _=write!(l,"Block {} {} {}",c.block[0],c.block[1],c.block[2]);push(s,l);
                say(s,if c.full_compute_fields{b"VirGL2 compute fields present"}else{b"VirGL2 compute fields absent"});
                say(s,if c.render{b"BGRA render target: supported"}else{b"BGRA render target: unsupported"});
                say(s,if c.compute{b"Compute + SSBO + barrier: supported"}else{b"Compute requirements: unsupported"});
            }
            Err(e)=>{let mut l=Line::EMPTY;let _=write!(l,"GPU feature errno {}",e);push(s,l);}
        }
    }
    else if c==b"gpuclear"{
        let mut l=Line::EMPTY;
        match crate::gpu::shell_clear(){
            Ok(pixel)=>{let _=write!(l,"GPU clear 16x16: {:08x}",pixel);}
            Err(e)=>{let _=write!(l,"GPU clear errno {}",e);}
        }
        push(s,l);
    }
    else if let Some(args)=c.strip_prefix(b"gpuadd "){
        let res=(||->Result<[u32;4],i64>{
            let raw=core::str::from_utf8(args).map_err(|_|-22i64)?;
            let mut words=raw.split_ascii_whitespace();let mut input=[0u32;8];
            for v in &mut input{*v=words.next().ok_or(-22i64)?.parse::<u32>().map_err(|_|-22i64)?;}
            if words.next().is_some(){return Err(-22);}
            crate::gpu::shell_add(input)
        })();
        let mut l=Line::EMPTY;
        match res{
            Ok(v)=>{say(s,b"VirGL compute result:");let _=write!(l,"{} {} {} {}",v[0],v[1],v[2],v[3]);}
            Err(e)=>{let _=write!(l,"GPU compute errno {}",e);}
        }
        push(s,l);
    }
    else if c==b"gpucaps"{
        let (_,_,_,_,_,known,_)=crate::gpu::status();
        if known==0{say(s,b"No negotiated renderer capsets");}
        for i in 0..known{
            if let Some((id,v,n))=crate::gpu::shell_capset(i){
                let mut l=Line::EMPTY;let _=write!(l,"Capset {}: v{} / {} bytes",id,v,n);push(s,l);
            }
        }
    }
    else if c==b"gpuctx"||c==b"gpuclose"{
        let mut l=Line::EMPTY;
        match crate::gpu::shell_context(c==b"gpuctx"){
            Ok(h)=>{if c==b"gpuctx"{let _=write!(l,"Renderer context {}",h);}else{let _=l.write_str("Renderer context closed");}}
            Err(e)=>{let _=write!(l,"GPU context errno {}",e);}
        }
        push(s,l);
    }
    else if c==b"shm"{
        let (objects,pages,maps)=crate::shared::status();
        let mut l=Line::EMPTY;let _=write!(l,"Shared objects: {} / 8",objects);push(s,l);
        let mut l=Line::EMPTY;let _=write!(l,"Physical pages: {} / 2048",pages);push(s,l);
        let mut l=Line::EMPTY;let _=write!(l,"Mapped page references: {}",maps);push(s,l);
    }
    else if c==b"cpu"{
        let (ap,bsp_jobs,ap_jobs)=crate::work::cpu_status();
        say(s,if ap{b"CPU 0 BSP + CPU 1 AP: online"}else{b"CPU 0 BSP: online / AP unavailable"});
        let mut l=Line::EMPTY;let _=write!(l,"Completed jobs: BSP {} / AP {}",bsp_jobs,ap_jobs);push(s,l);
    }
    else if c.starts_with(b"dot ")||c.starts_with(b"matmul "){
        let matrix=c.starts_with(b"matmul ");
        let args=&c[if matrix{7}else{4}..];
        let res=(||->Result<u64,i64>{
            let raw=core::str::from_utf8(args).map_err(|_|-22i64)?;
            let mut words=raw.split_ascii_whitespace();
            let affinity=match words.next(){Some("bsp")=>0,Some("ap")=>1,Some("auto")=>2,_=>return Err(-22)};
            let n=if matrix{words.next().ok_or(-22i64)?.parse::<u64>().map_err(|_|-22i64)?}else{0};
            let mut values=[0i16;32];let mut len=0;
            for word in words{
                if len==values.len(){return Err(-22);}
                values[len]=word.parse::<i16>().map_err(|_|-22i64)?;len+=1;
            }
            if matrix{crate::work::shell_matrix(affinity,n,&values[..len])}else{crate::work::shell_dot(affinity,&values[..len])}
        })();
        let mut l=Line::EMPTY;
        match res{Ok(h)=>{let _=write!(l,"Queued job {}. Type jobs.",h);}
            Err(e)=>{let _=write!(l,"Compute errno {}",e);}}
        push(s,l);
    }
    else if c==b"jobs"{
        match crate::work::shell_result(){
            Ok(Some(v))=>{
                let mut l=Line::EMPTY;let _=write!(l,"Job {} CPU {}:",v.handle,v.cpu);push(s,l);
                for r in 0..v.n{
                    let mut l=Line::EMPTY;
                    for col in 0..v.n{let _=write!(l,"{} ",v.values[r*v.n+col]);}
                    push(s,l);
                }
            }
            Ok(None)=>say(s,b"No shell job"),
            Err(-11)=>say(s,b"Compute job pending"),
            Err(_)=>say(s,b"Compute job failed"),
        }
    }
    else if c==b"jobcancel"{crate::work::shell_cancel();say(s,b"Shell job cancelled");}
    else if c==b"ls"||c==b"dir"{shell_dir(s,b"");}
    else if let Some(p)=c.strip_prefix(b"ls ").or_else(||c.strip_prefix(b"dir ")){shell_dir(s,p);}
    else if let Some(p)=c.strip_prefix(b"cat ").or_else(||c.strip_prefix(b"type ")){shell_type(s,p);}
    else if c.starts_with(b"ask4 ")||c.starts_with(b"askgpu4 ")||c.starts_with(b"askmoe ")||c.starts_with(b"askmoegpu "){
        let (prefix,gpu,moe)=if c.starts_with(b"askgpu4 "){(8,true,false)}
            else if c.starts_with(b"askmoegpu "){(10,true,true)}
            else if c.starts_with(b"askmoe "){(7,false,true)}
            else{(5,false,false)};
        match crate::process::spawn_ai_session_v4(&c[prefix..],gpu,moe){
            Ok(pid)=>{
                let mut l=Line::EMPTY;let _=write!(l,"KLAREN {} PID {}",if moe{"MoE"}else{"V4"},pid);push(s,l);
                let mut l=Line::EMPTY;let _=write!(l,"Read report: klrlog {}",pid);push(s,l);
                let mut l=Line::EMPTY;let _=write!(l,"Next: chat4 {} TEXT",pid);push(s,l);
            }
            Err(e)=>say(s,e.as_bytes()),
        }
    }
    else if c.starts_with(b"ask3 ")||c.starts_with(b"askgpu3 "){
        let gpu=c.starts_with(b"askgpu3 ");
        let prompt=if gpu{&c[8..]}else{&c[5..]};
        match crate::process::spawn_ai_session(prompt,gpu){
            Ok(pid)=>{
                let mut l=Line::EMPTY;let _=write!(l,"KLAREN V3 session PID {}",pid);push(s,l);
                let mut l=Line::EMPTY;let _=write!(l,"Read report: klrlog {}",pid);push(s,l);
                let mut l=Line::EMPTY;let _=write!(l,"Next: chat3 {} TEXT",pid);push(s,l);
            }
            Err(e)=>say(s,e.as_bytes()),
        }
    }
    else if let Some(p)=c.strip_prefix(b"chat3 ").or_else(||c.strip_prefix(b"chat4 ")){
        if let Some(i)=p.iter().position(|&b|b==b' '){
            if let Some(pid)=core::str::from_utf8(&p[..i]).ok().and_then(|v|v.parse::<u64>().ok()){
                match crate::process::send_ai_session(pid,&p[i+1..]){
                    Ok(())=>say(s,b"AI session request queued"),
                    Err(e)=>say(s,e.as_bytes()),
                }
            }else{say(s,b"Invalid session PID");}
        }else{say(s,b"Usage: chat3 PID TEXT");}
    }
    else if c.starts_with(b"ask ")||c.starts_with(b"askgpu "){
        let gpu=c.starts_with(b"askgpu ");
        let prompt=if gpu{&c[7..]}else{&c[4..]};
        match crate::process::spawn_ai(prompt,gpu){
            Ok(pid)=>{
                let mut l=Line::EMPTY;let _=write!(l,"KLAREN V2 PID {} {}",pid,if gpu{"GPU"}else{"CPU"});push(s,l);
                let mut l=Line::EMPTY;let _=write!(l,"Read report: klrlog {}",pid);push(s,l);
            }
            Err(e)=>say(s,e.as_bytes()),
        }
    }
    else if c==b"klaren"{
        match crate::process::spawn_disk(b"/disk/apps/KLAREN.ELF"){
            Ok(pid)=>{
                let mut l=Line::EMPTY;let _=write!(l,"KLAREN runtime PID {}",pid);push(s,l);
                let mut l=Line::EMPTY;let _=write!(l,"Read report: klrlog {}",pid);push(s,l);
            }
            Err(e)=>say(s,e.as_bytes()),
        }
    }
    else if let Some(p)=c.strip_prefix(b"klrlog "){
        if let Some(pid)=core::str::from_utf8(p).ok().and_then(|v|v.parse::<u64>().ok()){
            let mut path=Line::EMPTY;let _=write!(path,"/tmp/klr{}.txt",pid);
            let mut b=[0;2048];
            match crate::io::desktop_read(path.bytes(),&mut b){
                Some(n)=>{for line in b[..n].split(|&v|v==b'\n'){if !line.is_empty(){say(s,line);}}}
                None=>say(s,b"Report not found / runtime not finished"),
            }
        }else{say(s,b"Invalid PID");}
    }
    else if let Some(p)=c.strip_prefix(b"exec "){
        let Some(path)=shell_path(s,p)else{say(s,b"Invalid path");return;};
        match crate::process::spawn_disk(path.bytes()){Ok(pid)=>{let mut l=Line::EMPTY;let _=write!(l,"Started PID {}",pid);push(s,l);},Err(e)=>say(s,e.as_bytes())}
    }
    else if c==b"ps"||c==b"tasklist"{
        let mut entries=[crate::scheduler::ProcessInfo{pid:0,state:0,ticks:0};crate::scheduler::MAX];
        let n=crate::scheduler::snapshot(&mut entries);
        if n==0{say(s,b"No user processes");}
        for p in &entries[..n]{let mut l=Line::EMPTY;let _=write!(l,"PID {}  {}  ticks {}",p.pid,
            match p.state{1=>"ready",2=>"running",3=>"sleep",4=>"blocked",5=>"exited",_=>"free"},p.ticks);push(s,l);}
    }
    else if let Some(p)=c.strip_prefix(b"kill "){
        match core::str::from_utf8(p).ok().and_then(|v|v.parse::<u64>().ok()){
            Some(pid)=>match crate::process::terminate(pid){Ok(())=>say(s,b"Terminated"),Err(e)=>say(s,e.as_bytes())},
            None=>say(s,b"Invalid PID"),
        }
    }
    else if let Some(p)=c.strip_prefix(b"mkdir ").or_else(||c.strip_prefix(b"md ")){mutate(s,16,p,b"",0);}
    else if let Some(p)=c.strip_prefix(b"touch "){mutate(s,100,p,b"",0);}
    else if let Some(p)=c.strip_prefix(b"write "){
        if let Some(i)=p.iter().position(|&v|v==b' '){
            let Some(path)=shell_path(s,&p[..i])else{say(s,b"Invalid path");return;};
            match crate::io::desktop_write(path.bytes(),&p[i+1..]){
                Ok(())=>{say(s,b"OK");debug::write(b"AETHER VFS MUTATION COMPLETED\n");refresh(s);}
                Err(e)=>{let mut l=Line::EMPTY;let _=write!(l,"VFS errno {}",e);push(s,l);}
            }
        }else{say(s,b"Usage: write PATH TEXT");}
    }
    else if let Some(p)=c.strip_prefix(b"rm ").or_else(||c.strip_prefix(b"del ")).or_else(||c.strip_prefix(b"rd ")){mutate(s,17,p,b"",0);}
    else if let Some(p)=c.strip_prefix(b"mv ").or_else(||c.strip_prefix(b"ren ")){
        if let Some(i)=p.iter().position(|&v|v==b' '){mutate(s,18,&p[..i],&p[i+1..],0);}else{say(s,b"Usage: mv OLD NEW");}
    }
    else if let Some(p)=c.strip_prefix(b"chmod "){
        if let Some(i)=p.iter().position(|&v|v==b' '){
            if let Some(mode)=core::str::from_utf8(&p[..i]).ok().and_then(|v|u64::from_str_radix(v,8).ok()){
                mutate(s,19,&p[i+1..],b"",mode);
            }else{say(s,b"Invalid octal mode");}
        }else{say(s,b"Usage: chmod MODE PATH");}
    }
    else if !c.is_empty(){say(s,b"Unknown command. Type help.");}
    debug::write(b"AETHER TERMINAL COMMAND EXECUTED\n");
}
fn mutate(s:&mut Scene,op:u64,p:&[u8],q:&[u8],mode:u64){
    let Some(path)=shell_path(s,p)else{say(s,b"Invalid path");return;};
    let dest=if op==18{let Some(v)=shell_path(s,q)else{say(s,b"Invalid destination");return;};v}else{Line::EMPTY};
    match crate::io::desktop_mutate(op,path.bytes(),dest.bytes(),mode){
        Ok(())=>{say(s,b"OK");debug::write(b"AETHER VFS MUTATION COMPLETED\n");refresh(s);}
        Err(e)=>{let mut l=Line::EMPTY;let _=write!(l,"VFS errno {}",e);push(s,l);}
    }
}
fn key_ascii(k:u8,shift:bool)->Option<u8>{
    let b=match k{
        0x02..=0x0b=>(if shift{b"!@#$%^&*()"}else{b"1234567890"})[(k-2)as usize],
        0x10..=0x19=>b"qwertyuiop"[(k-0x10)as usize],
        0x1e..=0x26=>b"asdfghjkl"[(k-0x1e)as usize],
        0x2c..=0x32=>b"zxcvbnm"[(k-0x2c)as usize],
        0x39=>b' ',0x35=>if shift{b'?'}else{b'/'},
        0x0c=>if shift{b'_'}else{b'-'},0x0d=>if shift{b'+'}else{b'='},
        0x1a=>if shift{b'{'}else{b'['},0x1b=>if shift{b'}'}else{b']'},
        0x27=>if shift{b':'}else{b';'},0x28=>if shift{b'"'}else{b'\''},
        0x29=>if shift{b'~'}else{b'\x60'},0x2b=>if shift{b'|'}else{b'\\'},
        0x33=>if shift{b'<'}else{b','},0x34=>if shift{b'>'}else{b'.'},
        _=>return None,
    };
    Some(if shift{b.to_ascii_uppercase()}else{b})
}
fn draw_window(s:&Scene,d:Display,w:Window,clip:Rect,focused:bool){
    let r=w.r;if !overlaps(painted(r),clip){return;}
    panel(d,r,clip,focused);let inner=clip.intersect(rect(r.x+8,r.y+4,r.w-16,r.h-12));if !nonempty(inner){return;}
    d.text(r.x+14,r.y+13,title(w.kind),2,if focused{LIGHT}else{TEXT},inner);
    for (b,label) in [(min_button(r),b"-" as &[u8]),(max_button(r),b"[]"),(close_button(r),b"x")]{
        button(d,b,inner,false);d.text(b.x+7,b.y+7,label,2,TEXT,inner);
    }
    d.fill(rect(r.x+8,r.y+40,r.w-16,1),inner,0x3a3835);
    if !overlaps(rect(r.x,r.y+41,r.w,r.h-41),inner){return;}
    match w.kind{
        0=>{
            desktop::system(s,d,r,inner);
        }
        4..=7=>desktop::draw(s,d,w,inner),
        1=>{
            for i in 0..5{let b=mount_button(r,i);button(d,b,inner,s.mount==i);d.text(b.x+8,b.y+8,MOUNTS[i],2,if s.mount==i{LIGHT}else{TEXT},inner);}
            d.text(r.x+22,r.y+88,b"NAME",1,MUTED,inner);
            if r.w>=464{d.text(r.x+r.w-150,r.y+88,b"TYPE",1,MUTED,inner);d.text(r.x+r.w-114,r.y+88,b"SIZE",1,MUTED,inner);d.text(r.x+r.w-63,r.y+88,b"MODIFIED",1,MUTED,inner);}
            if s.mount==0{
                for i in 1..5{let b=file_row(r,i-1);if !overlaps(rect(r.x+8,b.y-2,r.w-16,b.h+4),inner){continue;}button(d,b,inner,false);icon(d,1,b.x+6,b.y-2,inner,GOLD);d.text(b.x+48,b.y+8,MOUNTS[i],2,TEXT,inner);}
            }else{
                let first=s.file_first.min(s.count.saturating_sub(shown_rows(r)));
                for i in first..(first+shown_rows(r)).min(s.count){
                    let b=file_row(r,i-first);if !overlaps(rect(r.x+8,b.y,r.w-16,b.h+2),inner){continue;}
                    let e=s.entries[i];button(d,b,inner,s.selected==i);
                    icon(d,if e.kind==4{1}else{4},b.x+4,b.y,inner,GOLD);d.text(b.x+42,b.y+8,&e.name[..e.len],2,TEXT,inner);
                    let mut l=Line::EMPTY;let _=write!(l,"{} B",e.size);
                    if b.w>=440{d.text(b.x+b.w-137,b.y+8,if e.kind==4{b"DIR"}else{b"FILE"},1,MUTED,inner);let modified=desktop::modified_label(None);d.text(b.x+b.w-22,b.y+8,modified.bytes(),1,MUTED,inner);}
                    if b.w>=330{d.text(b.x+b.w-100,b.y+8,l.bytes(),2,MUTED,inner);}
                }
                if s.count==0{d.text(r.x+16,r.y+98,b"No entries",2,MUTED,inner);}
            }
            d.fill(rect(r.x+12,r.y+r.h-58,r.w-24,1),inner,0x3a3835);
            d.text(r.x+14,r.y+r.h-46,&s.cwd[..s.cwd_len],2,GOLD,inner);
            let up=rect(r.x+r.w-44,r.y+r.h-54,32,24);button(d,up,inner,false);d.text(up.x+5,up.y+5,b"Up",2,TEXT,inner);
            d.text(r.x+14,r.y+r.h-23,s.preview.bytes(),2,TEXT,inner);
        }
        _=>{
            rounded(d,rect(r.x+9,r.y+49,r.w-18,r.h-59),inner,6,0x101013,0x09090b);
            let rows=term_rows(s,r);let cols=term_cols(s,r);let step=10*s.font;
            let offsets=&s.term_layout.offsets[..=s.line_count];
            let total=offsets[s.line_count];
            let first=total.saturating_sub(rows).saturating_sub(s.scroll);
            let body=inner.intersect(rect(r.x+12,r.y+58,r.w-24,rows as i32*step+2));
            if nonempty(body){
                let y0=r.y+60;
                let start_row=((body.y-y0).max(0)/step)as usize;
                let end_row=(((body.y+body.h-y0).max(0)as usize).div_ceil(step as usize)+1).min(rows);
                for view_row in start_row..end_row{
                    let row=first+view_row;if row>=total{break;}
                    let index=offsets.partition_point(|&v|v<=row)-1;
                    let l=&s.lines[index];let q=row-offsets[index];
                    let y=y0+view_row as i32*step;
                    let start=(q*cols).min(l.len);let end=(start+cols).min(l.len);
                    if s.selected_line==Some(index){d.fill(rect(r.x+12,y-1,r.w-24,step),body,0x514523);}
                    d.text(r.x+16,y,&l.bytes[start..end],s.font,TEXT,body);
                }
            }
            let y=r.y+r.h-34;let cell=6*s.font;
            d.text(r.x+16,y,b"$",s.font,LIGHT,inner);
            let visible=((r.w-54).max(cell)/cell)as usize;
            let first=s.caret.saturating_sub(visible.saturating_sub(1));
            let end=(first+visible).min(s.command_len);
            let x=r.x+16+cell*2;
            if s.select_input{d.fill(rect(x,y-1,((end-first)as i32*cell).max(cell),step),inner,0x514523);}
            d.text(x,y,&s.command[first..end],s.font,TEXT,inner);
            let cx=x+(s.caret-first)as i32*cell;d.fill(rect(cx,y+7*s.font,cell-2,2),inner,LIGHT);
            if s.scroll!=0{d.text(r.x+r.w-110,r.y+43,b"SCROLLBACK",1,LIGHT,inner);}

        }
    }
}
fn draw_chrome(s:&Scene,d:Display,clip:Rect){
    if overlaps(rect(0,0,d.width,48),clip){
    d.fill(rect(0,0,d.width,48),clip,0x141418);d.fill(rect(0,47,d.width,1),clip,0x564721);
    d.text(18,9,"NULLXES ÆTHER OS".as_bytes(),2,LIGHT,clip);d.text(18,28,b"Rust OS / Composer 3.0 GOLD",1,MUTED,clip);
    let n=net_area(d);icon(d,3,n.x+8,6,clip,net_color(s));d.text(n.x+48,16,net_label(s),2,net_color(s),clip);
    }
    if d.width>=700{for i in 0..4{let b=sidebar(d,i);if !overlaps(b,clip){continue;}button(d,b,clip,i==3&&s.net_open);icon(d,i as u8,b.x+11,b.y+10,clip,net_color(s));}}
    if overlaps(painted(dock(d)),clip){panel(d,dock(d),clip,false);
    for i in 0..8{let b=dock_button(d,i);if !overlaps(b,clip){continue;}let on=if i==3{s.net_open}else{s.windows.iter().any(|w|w.kind==i as u8&&w.visible)};
        button(d,b,clip,on);if i<4{icon(d,i as u8,b.x+4,b.y+9,clip,net_color(s));}else{d.text(b.x+4,b.y+21,[b"SET".as_slice(),b"TASK",b"CHAT",b"NEWS"][(i-4) as usize],1,LIGHT,clip);}
        if on{d.fill(rect(b.x+22,b.y+b.h-5,13,2),clip,GOLD);}
    }
    }
    d.text(12,d.height-18,b"NULLXES GROUP",1,MUTED,clip);
    if s.net_open&&overlaps(painted(popup(d)),clip){
        let r=popup(d);panel(d,r,clip,true);let i=clip.intersect(rect(r.x+10,r.y+8,r.w-20,r.h-16));let x=r.x+14;let y=r.y+12;
        d.text(x,y,b"AETHER NET / DEBUG",2,LIGHT,i);
        d.text(x,y+32,if s.net.level>0{b"Ethernet: link up"}else{b"Ethernet: no active link"},2,TEXT,i);
        let mut ip=Line::EMPTY;if let Some([a,b,c,d])=s.net.ipv4{let _=write!(ip,"IPv4: {}.{}.{}.{}",a,b,c,d);}else{ip=Line::from(b"IPv4: not assigned");}d.text(x,y+56,ip.bytes(),2,TEXT,i);
        d.text(x,y+80,if s.net.gateway{b"Gateway: ARP confirmed"}else{b"Gateway: pending"},2,net_color(s),i);
        d.text(x,y+104,if s.net.level>=5{b"DNS: A answer"}else if s.net.dns_failed{b"DNS: failed"}else{b"DNS: pending"},2,net_color(s),i);
        d.text(x,y+136,if s.net.ipv4.is_some(){b"DHCP: lease bound"}else{b"DHCP: no active lease"},2,MUTED,i);
        d.text(x,y+160,b"RTT: N/A",2,LIGHT,i);
        d.text(x,y+190,b"Virtual Ethernet / no radio RSSI",1,MUTED,i);
    }
}
fn render(s:&Scene,d:Display,dirty:Rect){
    let clip=dirty.intersect(d.bounds());
    s.desk.image.paint(d,clip,s.desk.wallpaper());
    let focused=active(s);
    for (i,&w) in s.windows.iter().enumerate(){if w.visible{draw_window(s,d,w,clip,Some(i)==focused);}}
    if s.gui_stamps.iter().any(|&v|surface_rect(v).is_some_and(|r|overlaps(r,clip))){crate::gui::paint(d,clip);}
    draw_chrome(s,d,clip);
    if overlaps(cursor(s),clip){for y in 0..17{d.fill(rect(s.x,s.y+y,(y/2+1).min(10),1),clip,0x09090b);}
    for y in 1..14{d.fill(rect(s.x+1,s.y+y,(y/2).max(1),1),clip,0xffffff);}
    }
    d.present(clip);
}
fn render_damage(s:&mut Scene,d:Display,damage:&Damage){
    if damage.len==0{return;}
    update_term_layout(s);
    let start=stamp();let ticks=crate::timer::ticks();let mut pixels=0u64;
    for &r in &damage.regions[..damage.len]{pixels+=area(r);render(s,d,r);}
    let elapsed=stamp().wrapping_sub(start);let elapsed_ticks=crate::timer::ticks().wrapping_sub(ticks);
    let v=&mut s.stats;v.batches=v.batches.saturating_add(1);v.regions=v.regions.saturating_add(damage.len as u64);
    v.pixels=v.pixels.saturating_add(pixels);if pixels==area(d.bounds()){v.full=v.full.saturating_add(1);}
    if damage.overflow{v.overflows=v.overflows.saturating_add(1);}
    v.last_regions=damage.len as u64;v.last_pixels=pixels;v.last_tsc=elapsed;v.max_tsc=v.max_tsc.max(elapsed);v.last_ticks=elapsed_ticks;
}
pub(crate) fn initialize(){
    let Some(d)=graphics::display()else{return;};let s=unsafe{&mut *SCENE.0.get()};
    let left=if d.width>=700{78}else{8};
    let available=d.width-left-16;
    let width=if d.width>=1000{(available-396).max(480).min(820).min(available)}else{available.min(820)};
    let height=((d.height-160)/2).max(96).min(560);
    let right=(d.width-width-16).max(left);
    s.windows[0].r=rect(left,60,width.min(380),height.min(260));
    s.windows[1].r=rect(right,(d.height-height-86).max(60),width,height);
    s.windows[2].r=rect(right,60,width,height);
    for w in &mut s.windows[3..]{w.r=rect(right,60,width,(d.height-165).clamp(96,440));}
    s.x=d.width/2;s.y=d.height/2;s.online=true;
    s.shell_cwd[0]=b'/';s.shell_cwd_len=1;
    s.font=if d.width<640||d.height<480{1}else if d.height>=1200{3}else{2};
    s.desk.notify(b"Desktop initialized");
    s.clipboard.initialize();
    (s.wifi,s.wifi_len)=host_wifi();s.net=crate::net::status();refresh(s);
    s.desk.telemetry=desktop::Telemetry::sample();s.ticks=crate::timer::ticks();
    s.gui_gen=crate::gui::generation();s.gui_stamps=crate::gui::surface_stamps(d);
    if s.wifi_len!=0{debug::write(b"AETHER HOST WIFI BOOT LABEL READY\n");}
    say(s,b"NULLXES AETHER / Native shell");say(s,b"Type help and press Enter.");say(s,b"Ctrl+C copy / Ctrl+V paste");say(s,b"Ctrl+Shift+C transcript / PgUp scroll");
    let mut damage=Damage::new(d.bounds());damage.full();render_damage(s,d,&damage);
    debug::write(b"AETHER COMPOSER 09.0.1 DIRTY REGION ENGINE ONLINE\n");
    debug::write(b"AETHER WINDOW COMPOSITOR ONLINE\nAETHER COMPOSITOR FIRST FRAME PRESENTED\nAETHER COMPOSER 3.0 GOLD ONLINE\n");
}
pub(crate) fn poll(){
    let Some(d)=graphics::display()else{return;};let s=unsafe{&mut *SCENE.0.get()};if !s.online{return;}
    let mut damage=Damage::new(d.bounds());
    let windows=s.windows;let old_cursor=cursor(s);let old_net_open=s.net_open;
    let old_term=TermView::get(s);let old_file=FileView::get(s);
    let old_chat=s.desk.chat_view();let old_notices=s.desk.notice_rev;let old_wallpaper=s.desk.wallpaper_rev;
    let now=crate::timer::ticks();
    if now.wrapping_sub(s.last_net)>=10{
        s.last_net=now;let net=crate::net::status();
        if net!=s.net{s.net=net;damage.add(net_area(d));damage.add(dock_button(d,3));
            if d.width>=700{damage.add(sidebar(d,3));}if s.net_open{damage.add(painted(popup(d)));}
            debug::write(b"AETHER NETWORK STATUS UI UPDATED\n");}
    }
    if now.wrapping_sub(s.last_refresh)>=100{
        s.last_refresh=now;let old=s.desk.telemetry;let old_second=s.ticks/100;
        s.desk.telemetry=desktop::Telemetry::sample();s.ticks=now;

        desktop::update(s);
        if s.mount!=0&&s.mount!=4&&s.windows.iter().any(|w|w.visible&&w.kind==1){refresh(s);}
        if old_second!=s.ticks/100||s.desk.telemetry.system_changed(old){damage.content(s,0);}
        if s.desk.telemetry.tasks_changed(old){damage.content(s,5);}
        if s.desk.busy()&&old_second!=s.ticks/100{damage.content(s,6);}
    }
    for _ in 0..32{
        let Some(e)=crate::input::pop()else{break;};
        match e{
            Event::Key(0x0f)=>{s.clipboard.cancel();crate::gui::defocus();if let Some(i)=(0..active(s).unwrap_or(0)).rev().find(|&i|s.windows[i].visible){focus(s,i);}}
            Event::Shortcut(k)=>{
                if terminal_focus(s).is_some(){
                    if k==0x2e{copy_selected(s);}
                    else if k==0xae{copy_output(s);}
                    else if k==0x1e{s.select_input=true;s.selected_line=None;s.caret=s.command_len;}
                    else if k==0x26{clear_output(s);}
                    else if k==0x2f{if let Some(v)=s.clipboard.paste(now){append_clip(s,v);}}

                }
            }
            Event::Edit(k)=>{s.clipboard.cancel();
                if let Some(i)=active(s).filter(|&i|s.windows[i].kind==1&&!s.net_open&&!crate::gui::has_focus()){
                    let rows=shown_rows(s.windows[i].r).max(1);
                    match k{0x49=>s.file_first=s.file_first.saturating_sub(rows),0x51=>s.file_first=(s.file_first+rows).min(s.count.saturating_sub(rows)),_=>{}}

                }
                if let Some(i)=terminal_focus(s){let r=s.windows[i].r;edit_key(s,r,k);}}
            Event::ShiftKey(k)=>{s.clipboard.cancel();if !s.net_open&&active(s).is_some_and(|i|s.windows[i].kind==6)&&!crate::gui::has_focus(){desktop::chat_key(s,k,true);continue;}if !crate::gui::input_key(k){if terminal_focus(s).is_some(){if let Some(c)=key_ascii(k,true){let _=insert_input(s,&[c]);}}}}
            Event::Key(k)=>{
                s.clipboard.cancel();
                if k==1&&s.net_open{s.net_open=false;}
                else if k==0x3b{launch(s,0);}
                else if k==0x3c{launch(s,1);}
                else if k==0x3d{launch(s,2);}
                else if (0x3f..=0x42).contains(&k){launch(s,4+k-0x3f);}
                else if k==0x3e{launch(s,3);}
                else if s.net_open{}
                else if crate::gui::input_key(k){}
                else if let Some(i)=active(s){
                    if s.windows[i].kind==6{desktop::chat_key(s,k,false);}
                    else if s.windows[i].kind==2{
                        if k==0x1c{execute(s);}
                        else if k==1{clear_input(s);s.selected_line=None;s.scroll=0;}
                        else if k==0x0e{
                            if s.select_input{clear_input(s);}else if s.caret>0{
                                s.command.copy_within(s.caret..s.command_len,s.caret-1);s.caret-=1;s.command_len-=1;
                            }
                        }
                        else if let Some(c)=key_ascii(k,false){let _=insert_input(s,&[c]);}

                    }
                }
            }
            Event::Mouse(dx,dy,b)=>{
                let old=(s.x,s.y);s.x=(s.x+i32::from(dx)).clamp(0,d.width-1);s.y=(s.y+i32::from(dy)).clamp(0,d.height-1);
                if b&1!=0&&s.buttons&1==0{
                    s.clipboard.cancel();
                    s.drag=false;let mut hit=false;
                    if net_area(d).contains(s.x,s.y){launch(s,3);hit=true;}
                    else{for k in 0..8{if dock_button(d,k).contains(s.x,s.y)||(k<4&&d.width>=700&&sidebar(d,k).contains(s.x,s.y)){launch(s,k as u8);hit=true;break;}}}
                    if hit{}
                    else if s.net_open&&popup(d).contains(s.x,s.y){}
                    else if crate::gui::click(d,s.x,s.y){}
                    else if let Some(i)=s.windows.iter().rposition(|w|w.visible&&w.r.contains(s.x,s.y)){
                        focus(s,i);let w=s.windows[6];let r=w.r;
                        if close_button(r).contains(s.x,s.y)||min_button(r).contains(s.x,s.y){s.windows[6].visible=false;}
                        else if max_button(r).contains(s.x,s.y){maximize(s,d);}
                        else if s.y<r.y+40&&!w.maximized{s.drag=true;}
                        else if w.kind>=4{desktop::click(s,w);}
                        else if w.kind==2{ s.selected_line=selected_at(s,r,s.y);s.select_input=false; }
                        else if w.kind==1{
                            if rect(r.x+r.w-44,r.y+r.h-54,32,24).contains(s.x,s.y){up(s);}
                            else if let Some(m)=(0..5).find(|&m|mount_button(r,m).contains(s.x,s.y)){mount(s,m);}
                            else if s.mount==0{if let Some(j)=(0..4).find(|&j|file_row(r,j).contains(s.x,s.y)){mount(s,j+1);}}
                            else if let Some(j)=(0..s.count.min(shown_rows(r))).find(|&j|file_row(r,j).contains(s.x,s.y)){let first=s.file_first.min(s.count.saturating_sub(shown_rows(r)));preview(s,first+j);}
                        }
                    }
                }
                if b&2!=0&&s.buttons&2==0{if let Some(i)=terminal_focus(s){if s.windows[i].r.contains(s.x,s.y){if let Some(v)=s.clipboard.paste(now){append_clip(s,v);}}}}
                if b&1==0{s.drag=false;}
                if s.drag&&s.buttons&1!=0{
                    let r=&mut s.windows[6].r;
                    r.x=(r.x+s.x-old.0).clamp(0,(d.width-r.w).max(0));
                    r.y=(r.y+s.y-old.1).clamp(49,(d.height-r.h-76).max(49));

                }
                s.buttons=b;
            }
        }

        if !s.first_input{s.first_input=true;debug::write(b"AETHER COMPOSITOR INPUT EVENT PASS\n");}
    }
    let term=terminal_focus(s);
    if term.is_none(){s.clipboard.cancel();}
    if let Some(v)=s.clipboard.poll(now){if term.is_some(){append_clip(s,v);}}
    if !windows.iter().any(|w|w.visible&&w.kind==1)&&s.windows.iter().any(|w|w.visible&&w.kind==1){refresh(s);}
    window_changes(&windows,s,d,&mut damage);
    if old_net_open!=s.net_open{
        damage.add(painted(popup(d)));damage.add(dock_button(d,3));if d.width>=700{damage.add(sidebar(d,3));}
    }
    damage.terminal(s,&old_term,&TermView::get(s));
    if old_file!=FileView::get(s){damage.content(s,1);}
    if old_chat!=s.desk.chat_view(){damage.content(s,6);}
    if old_notices!=s.desk.notice_rev{damage.content(s,7);}
    if old_wallpaper!=s.desk.wallpaper_rev{damage.full();}
    let new_cursor=cursor(s);if !same_rect(old_cursor,new_cursor){damage.add(old_cursor);damage.add(new_cursor);}
    update_surfaces(s,d,&mut damage);
    render_damage(s,d,&damage);
}
