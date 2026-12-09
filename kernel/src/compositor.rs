//! Composer 2.5. Native trusted kernel shell, bounded widgets and VFS viewer.
//! No web runtime, heap allocations, user surfaces or privileged command execution.
use core::{cell::UnsafeCell,fmt::{self,Write}};
use crate::{debug,graphics::{self,Display,Rect},input::Event,io::DesktopEntry};
const GOLD:u32=0xd4af37;const LIGHT:u32=0xf5d78c;const TEXT:u32=0xd9dde4;const MUTED:u32=0xa0a0a6;
const BG:u32=0x0b0b0d;
const LINE_CAP:usize=256;
const CMD_CAP:usize=192;
const SCROLLBACK:usize=128;
const HISTORY:usize=32;
const EMPTY:Rect=Rect{x:0,y:0,w:0,h:0};
const MOUNTS:[&[u8];5]=[b"/",b"/bin",b"/tmp",b"/ipc",b"/disk"];
#[derive(Clone,Copy)]
struct Window{r:Rect,restore:Rect,kind:u8,visible:bool,maximized:bool}
const fn window(kind:u8)->Window{Window{r:EMPTY,restore:EMPTY,kind,visible:true,maximized:false}}
#[derive(Clone,Copy)]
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
    windows:[Window;3],x:i32,y:i32,buttons:u8,drag:bool,online:bool,first_input:bool,
    net:crate::net::Status,net_open:bool,wifi:[u8;32],wifi_len:usize,
    mount:usize,cwd:[u8;64],cwd_len:usize,gui_gen:u64,entries:[DesktopEntry;16],count:usize,selected:usize,preview:Line,
    lines:[Line;SCROLLBACK],line_count:usize,command:[u8;CMD_CAP],command_len:usize,
    caret:usize,select_input:bool,selected_line:Option<usize>,scroll:usize,font:i32,
    history:[Line;HISTORY],history_len:usize,history_pos:usize,draft:Line,shell_cwd:[u8;64],shell_cwd_len:usize,
    clipboard:crate::clipboard::Clipboard,
    last_refresh:u64,free:u64,ticks:u64,
}
struct Global(UnsafeCell<Scene>);unsafe impl Sync for Global{}
static SCENE:Global=Global(UnsafeCell::new(Scene{
    windows:[window(0),window(1),window(2)],x:0,y:0,buttons:0,drag:false,online:false,first_input:false,
    net:crate::net::Status{level:0,dns_failed:false},net_open:false,wifi:[0;32],wifi_len:0,
    mount:0,cwd:[0;64],cwd_len:0,gui_gen:0,entries:[DesktopEntry::EMPTY;16],count:0,selected:usize::MAX,preview:Line::EMPTY,
    lines:[Line::EMPTY;SCROLLBACK],line_count:0,command:[0;CMD_CAP],command_len:0,
    caret:0,select_input:false,selected_line:None,scroll:0,font:2,
    history:[Line::EMPTY;HISTORY],history_len:0,history_pos:0,draft:Line::EMPTY,shell_cwd:[0;64],shell_cwd_len:0,
    last_refresh:0,free:0,ticks:0,
    clipboard:crate::clipboard::Clipboard::new(),
}));
fn rect(x:i32,y:i32,w:i32,h:i32)->Rect{Rect{x,y,w,h}}
fn cursor(s:&Scene)->Rect{rect(s.x,s.y,20,24)}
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

fn blend(a:u32,b:u32,t:u32)->u32{
    let mix=|shift:u32|((((a>>shift)&255)*(256-t)+((b>>shift)&255)*t)>>8)<<shift;
    mix(16)|mix(8)|mix(0)
}
// Rounded scanlines, integer-only gradient. No floating point in kernel.
fn rounded(d:Display,r:Rect,clip:Rect,radius:i32,top:u32,bottom:u32){
    if r.w<=0||r.h<=0{return;}
    let rad=radius.max(0).min(r.w/2).min(r.h/2);let area=r.intersect(clip).intersect(d.bounds());
    for y in area.y..area.y+area.h{
        let rel=y-r.y;let edge=rel.min(r.h-1-rel);let mut inset=0;
        if edge<rad{let dy=rad-1-edge;while inset<rad&&(rad-1-inset)*(rad-1-inset)+dy*dy>rad*rad{inset+=1;}}
        let color=blend(top,bottom,(rel as u32*256/r.h as u32).min(256));
        d.fill(rect(r.x+inset,y,r.w-2*inset,1),clip,color);
    }
}
fn panel(d:Display,r:Rect,clip:Rect,active:bool){
    rounded(d,rect(r.x+4,r.y+6,r.w,r.h),clip,12,0x080809,0x080809);
    rounded(d,r,clip,11,if active{LIGHT}else{0x51515a},if active{0x776021}else{0x2a2a2f});
    rounded(d,rect(r.x+1,r.y+1,r.w-2,r.h-2),clip,10,0x202027,0x141418);
}
fn button(d:Display,r:Rect,clip:Rect,active:bool){
    rounded(d,r,clip,8,if active{0x9e7f35}else{0x393940},0x111113);
    rounded(d,rect(r.x+1,r.y+1,r.w-2,r.h-2),clip,7,if active{0x504222}else{0x2b2b31},0x17171b);
}
fn icon(d:Display,k:u8,x:i32,y:i32,clip:Rect,color:u32){
    match k{
        0=>{rounded(d,rect(x,y,30,23),clip,4,LIGHT,0x806020);rounded(d,rect(x+3,y+3,24,15),clip,2,0x353840,0x15151a);d.fill(rect(x+12,y+23,6,5),clip,GOLD);d.fill(rect(x+6,y+28,18,2),clip,LIGHT);}
        1=>{rounded(d,rect(x+1,y+2,15,10),clip,3,LIGHT,0xa27e2f);rounded(d,rect(x,y+8,32,24),clip,4,0xc49a43,0x6a4d19);rounded(d,rect(x+2,y+10,28,19),clip,3,LIGHT,0xa67c31);}
        2=>{rounded(d,rect(x,y+3,32,26),clip,5,LIGHT,0x816124);rounded(d,rect(x+2,y+5,28,22),clip,4,0x24242a,0x09090b);d.text(x+5,y+10,b">_",2,LIGHT,clip);}
        3=>{rounded(d,rect(x,y+4,30,22),clip,4,color,0x4b4534);rounded(d,rect(x+2,y+6,26,17),clip,3,0x25252b,0x101013);for i in 0..3{d.fill(rect(x+5+i*7,y+10,4,7),clip,color);}d.fill(rect(x+12,y+26,6,4),clip,color);}
        _=>{rounded(d,rect(x+5,y,22,30),clip,3,0xf0e0b5,0x937746);d.fill(rect(x+9,y+9,14,2),clip,0x786438);d.fill(rect(x+9,y+15,14,2),clip,0x786438);}
    }
}
fn net_label(s:&Scene)->&'static[u8]{match s.net.level{0=>b"OFFLINE",1=>b"LINK",2=>b"ARP",3=>b"DHCP",4=>b"LAN",_=>b"DNS OK"}}
fn net_color(s:&Scene)->u32{match s.net.level{0=>0xe16b6b,1..=3=>GOLD,4 if s.net.dns_failed=>0xd9a64c,4=>0x8aaec8,_=>0x6bc78a}}
fn net_area(d:Display)->Rect{rect(d.width-152,0,152,48)}
fn popup(d:Display)->Rect{rect((d.width-430).max(8),58,(d.width-16).min(414),(d.height-76).min(226))}
fn dock(d:Display)->Rect{rect(d.width/2-130,d.height-76,260,64)}
fn dock_button(d:Display,i:i32)->Rect{let r=dock(d);rect(r.x+8+i*62,r.y+5,57,54)}
fn sidebar(d:Display,i:i32)->Rect{rect(10,70+i*62,54,54).intersect(d.bounds())}
fn title(k:u8)->&'static[u8]{match k{0=>b"System",1=>b"Files",_=>b"Aether Terminal"}}
fn close_button(r:Rect)->Rect{rect(r.x+r.w-34,r.y+6,26,26)}
fn max_button(r:Rect)->Rect{rect(r.x+r.w-66,r.y+6,26,26)}
fn min_button(r:Rect)->Rect{rect(r.x+r.w-98,r.y+6,26,26)}
fn mount_button(r:Rect,i:usize)->Rect{let width=(r.w-24)/5;rect(r.x+12+i as i32*width,r.y+52,width-5,30)}
fn file_row(r:Rect,i:usize)->Rect{rect(r.x+12,r.y+92+i as i32*34,r.w-24,30)}
fn shown_rows(r:Rect)->usize{((r.h-158).max(0)/34)as usize}
fn active(s:&Scene)->Option<usize>{s.windows.iter().rposition(|w|w.visible)}
fn push(s:&mut Scene,l:Line){
    if s.line_count==s.lines.len(){s.lines.rotate_left(1);s.line_count-=1;s.selected_line=s.selected_line.and_then(|i|i.checked_sub(1));}
    s.lines[s.line_count]=l;s.line_count+=1;
}
fn say(s:&mut Scene,b:&[u8]){push(s,Line::from(b));}
fn refresh(s:&mut Scene){
    if s.cwd_len==0{s.cwd[0]=b'/';s.cwd_len=1;}
    s.count=crate::io::list_path(&s.cwd[..s.cwd_len],&mut s.entries).unwrap_or(0);
    if s.selected>=s.count{s.selected=usize::MAX;s.preview=Line::EMPTY;}
    s.free=crate::memory::free_count();s.ticks=crate::timer::ticks();
}
fn mount(s:&mut Scene,m:usize){
    s.mount=m;s.cwd.fill(0);s.cwd[..MOUNTS[m].len()].copy_from_slice(MOUNTS[m]);s.cwd_len=MOUNTS[m].len();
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

fn clear_output(s:&mut Scene){s.lines.fill(Line::EMPTY);s.line_count=0;s.scroll=0;s.selected_line=None;}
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
    if p.bytes()==b"/"{say(s,b"/bin  /tmp  /ipc  /disk");return;}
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
    // New destination only, under writable /tmp. Never overwrite an
    // existing file or mutate persistent disk.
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
    clear_input(s);refresh(s);
    // CMD-like case-insensitive verb, preserve argument bytes.
    let end=command.bytes().iter().position(|&b|b==b' ').unwrap_or(command.len);
    command.bytes[..end].make_ascii_lowercase();
    let c=command.bytes();
    if c==b"clear"||c==b"cls"{clear_output(s);}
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
    else if c==b"resolution"{
        if let Some(d)=graphics::display(){let mut l=Line::EMPTY;let _=write!(l,"Native framebuffer: {} x {}",d.width,d.height);push(s,l);}
    }
    else if let Some(p)=c.strip_prefix(b"font "){
        match p{b"1"=>s.font=1,b"2"=>s.font=2,b"3"=>s.font=3,_=>say(s,b"Usage: font 1|2|3")}
    }
    else if c==b"help"{say(s,b"help version uptime mem net clear");say(s,b"ls /disk  cat PATH  mkdir PATH  touch PATH");say(s,b"write PATH TEXT  rm PATH");say(s,b"mv OLD NEW  chmod MODE PATH");say(s,b"exec /disk/apps/panel.elf  ps  kill PID");say(s,b"cpu  shm  gpu  dot ap 1 2 3 4  jobs  jobcancel");say(s,b"matmul ap 2 1 2 3 4 5 6 7 8");say(s,b"gpucaps gpuctx gpuclose");say(s,b"gpufeatures gpuclear gpuadd");say(s,b"gpubuf gpubufclose gputensor");say(s,b"gpumat gpufmat gpufadd gpufmul");say(s,b"gpujobs gpucancel gpubatch N");say(s,b"gpubatchdot N");say(s,b"klaren  klrlog PID");say(s,b"ask TEXT  askgpu TEXT");say(s,b"ask3 TEXT  askgpu3 TEXT");say(s,b"chat3 PID TEXT  kill PID");say(s,b"ask4 TEXT  askgpu4 TEXT");say(s,b"askmoe TEXT  askmoegpu TEXT");say(s,b"chat4 PID TEXT");say(s,b"dir [PATH]  cd PATH  pwd  type PATH  echo TEXT");say(s,b"cls ver history doskey /history exit");say(s,b"md rd del ren copy SRC DEST");say(s,b"copyout copylog PID resolution font 1|2|3");say(s,b"tasklist ipconfig");say(s,b"Up/Down history; PgUp/PgDn scroll; Ctrl+Shift+C output");}
    else if c==b"version"||c==b"ver"{say(s,b"NULLXES AETHER OS / x86_64");say(s,b"Native Rust shell / Composer 2.5");}
    else if c==b"uptime"{let mut l=Line::EMPTY;let _=write!(l,"Uptime: {} s",s.ticks/100);push(s,l);}
    else if c==b"mem"{let mut l=Line::EMPTY;let _=write!(l,"PMM free: {} MiB",s.free/256);push(s,l);say(s,b"User VA 64 MiB / anonymous 32 MiB");}
    else if c==b"net"||c==b"ipconfig"{
        let mut l=Line::from(b"Status: ");let _=l.write_str(core::str::from_utf8(net_label(s)).unwrap_or(""));push(s,l);
        say(s,if s.net.level>=3{b"IPv4: 10.0.2.15 / E1000E NAT"}else{b"IPv4: not assigned"});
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
    let r=w.r;panel(d,r,clip,focused);let inner=clip.intersect(rect(r.x+8,r.y+4,r.w-16,r.h-12));
    d.text(r.x+14,r.y+13,title(w.kind),2,if focused{LIGHT}else{TEXT},inner);
    for (b,label) in [(min_button(r),b"-" as &[u8]),(max_button(r),b"[]"),(close_button(r),b"x")]{
        button(d,b,inner,false);d.text(b.x+7,b.y+7,label,2,TEXT,inner);
    }
    d.fill(rect(r.x+8,r.y+40,r.w-16,1),inner,0x3a3835);
    match w.kind{
        0=>{
            let x=r.x+16;let y=r.y+58;
            d.text(x,y,b"AETHER KERNEL",2,LIGHT,inner);
            let mut l=Line::EMPTY;let _=write!(l,"PMM free: {} MiB",s.free/256);d.text(x,y+34,l.bytes(),2,TEXT,inner);
            let mut l=Line::EMPTY;let _=write!(l,"Uptime: {} s",s.ticks/100);d.text(x,y+60,l.bytes(),2,TEXT,inner);
            d.text(x,y+92,b"Ring 3 / VFS / IPC",2,MUTED,inner);
            d.text(x,y+118,b"Security policy active",2,0x84c69a,inner);
            d.text(x,y+150,b"GPU: VirtIO 2D / GOP",2,MUTED,inner);
        }
        1=>{
            for i in 0..5{let b=mount_button(r,i);button(d,b,inner,s.mount==i);d.text(b.x+8,b.y+8,MOUNTS[i],2,if s.mount==i{LIGHT}else{TEXT},inner);}
            if s.mount==0{
                for i in 1..5{let b=file_row(r,i-1);button(d,b,inner,false);icon(d,1,b.x+6,b.y-2,inner,GOLD);d.text(b.x+48,b.y+8,MOUNTS[i],2,TEXT,inner);}
            }else{
                for i in 0..s.count.min(shown_rows(r)){
                    let e=s.entries[i];let b=file_row(r,i);button(d,b,inner,s.selected==i);
                    icon(d,if e.kind==4{1}else{4},b.x+4,b.y,inner,GOLD);d.text(b.x+42,b.y+8,&e.name[..e.len],2,TEXT,inner);
                    let mut l=Line::EMPTY;let _=write!(l,"{} B",e.size);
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
            let rows=term_rows(s,r);let cols=term_cols(s,r);let first=term_first(s,r);let step=10*s.font;
            let body=inner.intersect(rect(r.x+12,r.y+58,r.w-24,rows as i32*step+2));
            let mut row=0;
            for (i,l) in s.lines[..s.line_count].iter().enumerate(){
                for q in 0..line_rows(l,cols){
                    if row>=first&&row<first+rows{
                        let y=r.y+60+(row-first)as i32*step;
                        let start=(q*cols).min(l.len);let end=(start+cols).min(l.len);
                        if s.selected_line==Some(i){d.fill(rect(r.x+12,y-1,r.w-24,step),body,0x514523);}
                        d.text(r.x+16,y,&l.bytes[start..end],s.font,TEXT,body);
                    }
                    row+=1;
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
    d.fill(rect(0,0,d.width,48),clip,0x141418);d.fill(rect(0,47,d.width,1),clip,0x564721);
    d.text(18,9,b"NULLXES AETHER OS",2,LIGHT,clip);d.text(18,28,b"Rust OS / Composer 2.5",1,MUTED,clip);
    let n=net_area(d);icon(d,3,n.x+8,6,clip,net_color(s));d.text(n.x+48,16,net_label(s),2,net_color(s),clip);
    if d.width>=700{for i in 0..4{let b=sidebar(d,i);button(d,b,clip,i==3&&s.net_open);icon(d,i as u8,b.x+11,b.y+10,clip,net_color(s));}}
    panel(d,dock(d),clip,false);
    for i in 0..4{let b=dock_button(d,i);let on=if i==3{s.net_open}else{s.windows.iter().any(|w|w.kind==i as u8&&w.visible)};
        button(d,b,clip,on);icon(d,i as u8,b.x+13,b.y+9,clip,net_color(s));
        if on{d.fill(rect(b.x+22,b.y+b.h-5,13,2),clip,GOLD);}
    }
    d.text(12,d.height-18,b"NULLXES GROUP",1,MUTED,clip);
    if s.net_open{
        let r=popup(d);panel(d,r,clip,true);let i=clip.intersect(rect(r.x+10,r.y+8,r.w-20,r.h-16));let x=r.x+14;let y=r.y+12;
        d.text(x,y,b"AETHER NET / DEBUG",2,LIGHT,i);
        d.text(x,y+32,b"Adapter: E1000E / NAT",2,TEXT,i);
        d.text(x,y+56,if s.net.level>=3{b"IPv4: 10.0.2.15"}else{b"IPv4: not assigned"},2,TEXT,i);
        d.text(x,y+80,if s.net.level>=4{b"Gateway: reachable"}else{b"Gateway: pending"},2,net_color(s),i);
        d.text(x,y+104,if s.net.level>=5{b"DNS: A answer"}else if s.net.dns_failed{b"DNS: failed"}else{b"DNS: pending"},2,net_color(s),i);
        d.text(x,y+136,b"Host Wi-Fi at boot",2,MUTED,i);
        d.text(x,y+160,if s.wifi_len==0{b"Not provided"}else{&s.wifi[..s.wifi_len]},2,LIGHT,i);
        d.text(x,y+190,b"Virtual Ethernet / no radio RSSI",1,MUTED,i);
    }
}
fn render(s:&Scene,d:Display,dirty:Rect){
    let clip=dirty.intersect(d.bounds());
    // Placeholder matte background until the supplied wallpaper arrives.
    d.fill(d.bounds(),clip,BG);
    let focused=active(s);
    for (i,&w) in s.windows.iter().enumerate(){if w.visible{draw_window(s,d,w,clip,Some(i)==focused);}}
    crate::gui::paint(d,clip);
    draw_chrome(s,d,clip);
    for y in 0..17{d.fill(rect(s.x,s.y+y,(y/2+1).min(10),1),clip,0x09090b);}
    for y in 1..14{d.fill(rect(s.x+1,s.y+y,(y/2).max(1),1),clip,0xffffff);}
    d.present(clip);
}
fn focus(s:&mut Scene,i:usize){
    let w=s.windows[i];for j in i..2{s.windows[j]=s.windows[j+1];}s.windows[2]=w;s.windows[2].visible=true;
}
fn launch(s:&mut Scene,k:u8){
    crate::gui::defocus();
    if k==3{s.net_open=!s.net_open;if s.net_open{debug::write(b"AETHER NETWORK DEBUG PANEL OPEN\n");}return;}
    if let Some(i)=s.windows.iter().position(|w|w.kind==k){focus(s,i);}
}
fn maximize(s:&mut Scene,d:Display){
    let w=&mut s.windows[2];
    if w.maximized{w.r=w.restore;w.maximized=false;}
    else{w.restore=w.r;w.r=rect(8,54,d.width-16,(d.height-138).max(92));w.maximized=true;}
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
    s.x=d.width/2;s.y=d.height/2;s.online=true;
    s.shell_cwd[0]=b'/';s.shell_cwd_len=1;
    s.font=if d.height>=1200{3}else{2};
    s.clipboard.initialize();
    (s.wifi,s.wifi_len)=host_wifi();s.net=crate::net::status();refresh(s);
    if s.wifi_len!=0{debug::write(b"AETHER HOST WIFI BOOT LABEL READY\n");}
    say(s,b"NULLXES AETHER / Native shell");say(s,b"Type help and press Enter.");say(s,b"Ctrl+C copy / Ctrl+V paste");say(s,b"Ctrl+Shift+C transcript / PgUp scroll");
    render(s,d,d.bounds());
    debug::write(b"AETHER WINDOW COMPOSITOR ONLINE\nAETHER COMPOSITOR FIRST FRAME PRESENTED\nAETHER COMPOSER 2.5 ONLINE\n");
}
pub(crate) fn poll(){
    let Some(d)=graphics::display()else{return;};let s=unsafe{&mut *SCENE.0.get()};if !s.online{return;}
    let mut damage:Option<Rect>=None;
    let mut add=|r:Rect|{damage=Some(damage.map_or(r,|old|old.union(r)));};
    let generation=crate::gui::generation();if generation!=s.gui_gen{s.gui_gen=generation;add(d.bounds());}
    let net=crate::net::status();
    if net!=s.net{s.net=net;add(net_area(d));add(dock(d));if s.net_open{add(popup(d));}debug::write(b"AETHER NETWORK STATUS UI UPDATED\n");}
    let now=crate::timer::ticks();
    if now.wrapping_sub(s.last_refresh)>=100{
        s.last_refresh=now;let old=s.entries;let old_count=s.count;
        if s.mount==4{s.free=crate::memory::free_count();s.ticks=now;}else{refresh(s);}
        for w in &s.windows{if w.visible&&(w.kind==0||w.kind==1&&(old!=s.entries||old_count!=s.count)){add(w.r);}}
    }
    for _ in 0..32{
        let Some(e)=crate::input::pop()else{break;};add(cursor(s));
        match e{
            Event::Key(0x0f)=>{s.clipboard.cancel();crate::gui::defocus();if let Some(i)=(0..2).rev().find(|&i|s.windows[i].visible){focus(s,i);add(d.bounds());}}
            Event::Shortcut(k)=>{
                if let Some(i)=terminal_focus(s){
                    if k==0x2e{copy_selected(s);}
                    else if k==0xae{copy_output(s);}
                    else if k==0x1e{s.select_input=true;s.selected_line=None;s.caret=s.command_len;}
                    else if k==0x26{clear_output(s);}
                    else if k==0x2f{if let Some(v)=s.clipboard.paste(now){append_clip(s,v);}}
                    add(s.windows[i].r);
                }
            }
            Event::Edit(k)=>{s.clipboard.cancel();if let Some(i)=terminal_focus(s){let r=s.windows[i].r;edit_key(s,r,k);add(r);}}
            Event::ShiftKey(k)=>{s.clipboard.cancel();if !crate::gui::input_key(k){if let Some(i)=terminal_focus(s){if let Some(c)=key_ascii(k,true){let _=insert_input(s,&[c]);}add(s.windows[i].r);}}}
            Event::Key(k)=>{
                s.clipboard.cancel();
                if k==1&&s.net_open{s.net_open=false;add(d.bounds());}
                else if k==0x3b{launch(s,0);add(d.bounds());}
                else if k==0x3c{launch(s,1);add(d.bounds());}
                else if k==0x3d{launch(s,2);add(d.bounds());}
                else if k==0x3e{launch(s,3);add(d.bounds());}
                else if crate::gui::input_key(k){}
                else if let Some(i)=active(s){
                    if s.windows[i].kind==2{
                        if k==0x1c{execute(s);if !s.windows[i].visible{add(d.bounds());}else{for w in &s.windows{if w.visible&&(w.kind==1||w.kind==2){add(w.r);}}}}
                        else if k==1{clear_input(s);s.selected_line=None;s.scroll=0;}
                        else if k==0x0e{
                            if s.select_input{clear_input(s);}else if s.caret>0{
                                s.command.copy_within(s.caret..s.command_len,s.caret-1);s.caret-=1;s.command_len-=1;
                            }
                        }
                        else if let Some(c)=key_ascii(k,false){let _=insert_input(s,&[c]);}
                        add(s.windows[i].r);
                    }
                }
            }
            Event::Mouse(dx,dy,b)=>{
                let old=(s.x,s.y);s.x=(s.x+i32::from(dx)).clamp(0,d.width-1);s.y=(s.y+i32::from(dy)).clamp(0,d.height-1);
                if b&1!=0&&s.buttons&1==0{
                    s.clipboard.cancel();
                    s.drag=false;let mut hit=false;
                    if net_area(d).contains(s.x,s.y){launch(s,3);hit=true;}
                    else{for k in 0..4{if dock_button(d,k).contains(s.x,s.y)||(d.width>=700&&sidebar(d,k).contains(s.x,s.y)){launch(s,k as u8);hit=true;break;}}}
                    if hit{add(d.bounds());}
                    else if s.net_open&&popup(d).contains(s.x,s.y){}
                    else if crate::gui::click(d,s.x,s.y){add(d.bounds());}
                    else if let Some(i)=s.windows.iter().rposition(|w|w.visible&&w.r.contains(s.x,s.y)){
                        focus(s,i);let w=s.windows[2];let r=w.r;add(d.bounds());
                        if close_button(r).contains(s.x,s.y)||min_button(r).contains(s.x,s.y){s.windows[2].visible=false;}
                        else if max_button(r).contains(s.x,s.y){maximize(s,d);}
                        else if s.y<r.y+40&&!w.maximized{s.drag=true;}
                        else if w.kind==2{ s.selected_line=selected_at(s,r,s.y);s.select_input=false; }
                        else if w.kind==1{
                            if rect(r.x+r.w-44,r.y+r.h-54,32,24).contains(s.x,s.y){up(s);}
                            else if let Some(m)=(0..5).find(|&m|mount_button(r,m).contains(s.x,s.y)){mount(s,m);}
                            else if s.mount==0{if let Some(j)=(0..4).find(|&j|file_row(r,j).contains(s.x,s.y)){mount(s,j+1);}}
                            else if let Some(j)=(0..s.count.min(shown_rows(r))).find(|&j|file_row(r,j).contains(s.x,s.y)){preview(s,j);}
                        }
                    }
                }
                if b&2!=0&&s.buttons&2==0{if let Some(i)=terminal_focus(s){if s.windows[i].r.contains(s.x,s.y){if let Some(v)=s.clipboard.paste(now){append_clip(s,v);}add(s.windows[i].r);}}}
                if b&1==0{s.drag=false;}
                if s.drag&&s.buttons&1!=0{
                    let r=&mut s.windows[2].r;let before=*r;
                    r.x=(r.x+s.x-old.0).clamp(0,(d.width-r.w).max(0));
                    r.y=(r.y+s.y-old.1).clamp(49,(d.height-r.h-76).max(49));
                    add(rect(before.x,before.y,before.w+5,before.h+7));add(rect(r.x,r.y,r.w+5,r.h+7));
                }
                s.buttons=b;
            }
        }
        add(cursor(s));
        if !s.first_input{s.first_input=true;debug::write(b"AETHER COMPOSITOR INPUT EVENT PASS\n");}
    }
    let term=terminal_focus(s);
    if term.is_none(){s.clipboard.cancel();}
    if let Some(v)=s.clipboard.poll(now){if let Some(i)=term{append_clip(s,v);add(s.windows[i].r);}}
    if let Some(r)=damage{render(s,d,r);}
}
