//! Kernel-owned software compositor; bounded layers, dirty-region scanout,
//! focus, z-order and pointer dragging. No untrusted surface access yet.
use core::cell::UnsafeCell;
use crate::{debug,graphics::{self,Display,Rect},input::Event};
const GOLD:u32=0xd4af37;
const BG:u32=0x0b0b0d;
#[derive(Clone,Copy)]
struct Window {r:Rect,title:&'static [u8],lines:[&'static [u8];3]}
const EMPTY:Rect=Rect{x:0,y:0,w:0,h:0};
struct Scene { windows:[Window;2],x:i32,y:i32,buttons:u8,drag:bool,online:bool,first_input:bool,net:crate::net::Status,net_open:bool,wifi:[u8;32],wifi_len:usize }
struct Global(UnsafeCell<Scene>);
unsafe impl Sync for Global{}
static SCENE:Global=Global(UnsafeCell::new(Scene{
    windows:[Window{r:EMPTY,title:b"SYSTEM",lines:[b"AETHER KERNEL",b"RING 3 / VFS / IPC",b"SECURITY POLICY ACTIVE"]},
        Window{r:EMPTY,title:b"WORKSPACE",lines:[b"NULLXES GROUP",b"DRAG TITLE TO MOVE",b"TAB TO SWITCH FOCUS"]}],
    x:0,y:0,buttons:0,drag:false,online:false,first_input:false,net:crate::net::Status{level:0,dns_failed:false},net_open:false,wifi:[0;32],wifi_len:0,
}));
fn rect(x:i32,y:i32,w:i32,h:i32)->Rect{Rect{x,y,w,h}}
fn cursor(s:&Scene)->Rect{rect(s.x,s.y,16,20)}
// Optional QEMU fw_cfg boot metadata, not a radio driver or credential store.
// Fixed ASCII label only. All reads bounded; absent fw_cfg is harmless.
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
                *b=match v{b'a'..=b'z'=>v-32,b'A'..=b'Z'|b'0'..=b'9'|b' '|b'-'|b'.'|b'/'=>v,_=>b'-'};
                len+=1;
            }
            return (data,len);
        }
    }
    ([0;32],0)
}
fn net_area(d:Display)->Rect{rect(d.width-142,0,142,48)}
fn popup(d:Display)->Rect{rect((d.width-372).max(4),52,(d.width-8).min(368),174)}
fn dock(d:Display)->Rect{rect(d.width/2-84,d.height-58,168,50)}
fn dock_button(d:Display,i:i32)->Rect{let r=dock(d);rect(r.x+7+i*53,r.y+5,48,40)}
fn net_label(s:&Scene)->&'static [u8]{
    match s.net.level{0=>b"OFFLINE",1=>b"LINK",2=>b"ARP",3=>b"DHCP",4=>b"LAN",_=>b"DNS OK"}
}
fn net_color(s:&Scene)->u32{
    match s.net.level{0=>0xe16b6b,1..=3=>GOLD,4 if s.net.dns_failed=>0xd9a64c,4=>0x8aaec8,_=>0x6bc78a}
}
fn bevel(d:Display,r:Rect,clip:Rect,active:bool){
    d.fill(r,clip,if active{GOLD}else{0x3d3a34});
    d.fill(rect(r.x+1,r.y+1,r.w-2,r.h-2),clip,0x1f1f24);
    d.fill(rect(r.x+2,r.y+2,r.w-4,2),clip,if active{0xf5d78c}else{0x53535b});
    d.fill(rect(r.x+2,r.y+r.h-4,r.w-4,2),clip,0x0b0b0d);
}
fn network_icon(d:Display,x:i32,y:i32,color:u32,clip:Rect){
    // Wired Ethernet symbol: no fabricated Wi-Fi RSSI.
    d.fill(rect(x,y,22,14),clip,color);
    d.fill(rect(x+2,y+2,18,10),clip,0x141418);
    d.fill(rect(x+9,y+14,4,5),clip,color);
    d.fill(rect(x+4,y+19,14,2),clip,color);
    for i in 0..3{d.fill(rect(x+4+i*6,y+5,3,4),clip,color);}
}
fn chrome(s:&Scene,d:Display,clip:Rect){
    let r=net_area(d);
    d.fill(rect(r.x,0,1,48),clip,0x38352c);
    network_icon(d,r.x+9,12,net_color(s),clip);
    d.text(r.x+38,16,net_label(s),2,net_color(s),clip);
    let dr=dock(d);
    bevel(d,dr,clip,false);
    for i in 0..3{
        let b=dock_button(d,i);bevel(d,b,clip,i==2&&s.net_open);
        let x=b.x+13;let y=b.y+10;
        if i==0{
            // Gold monitor, raised top edge and darker lower face.
            d.fill(rect(x,y,22,15),clip,0x98712d);
            d.fill(rect(x+1,y+1,20,11),clip,0xf5d78c);
            d.fill(rect(x+3,y+3,16,7),clip,0x28231b);
            d.fill(rect(x+9,y+15,4,5),clip,GOLD);
            d.fill(rect(x+4,y+20,14,2),clip,GOLD);
        }else if i==1{
            d.fill(rect(x+1,y,10,5),clip,0xf5d78c);
            d.fill(rect(x,y+4,24,17),clip,0x98712d);
            d.fill(rect(x+1,y+5,22,13),clip,GOLD);
            d.fill(rect(x+2,y+6,20,2),clip,0xf5d78c);
        }else{network_icon(d,x,y,net_color(s),clip);}
    }
    if s.net_open{
        let r=popup(d);bevel(d,r,clip,true);
        let x=r.x+10;let y=r.y+12;
        let inner=clip.intersect(rect(r.x+2,r.y+2,r.w-4,r.h-4));
        d.text(x,y,b"AETHER NET / DEBUG",2,GOLD,inner);
        d.text(x,y+26,b"ADAPTER: E1000E / NAT",1,0xd9dde4,inner);
        d.text(x,y+43,if s.net.level>=3{b"IPV4: 10.0.2.15"}else{b"IPV4: NOT ASSIGNED"},1,0xd9dde4,inner);
        d.text(x,y+60,if s.net.level>=4{b"GATEWAY: REACHABLE"}else{b"GATEWAY: PENDING"},1,net_color(s),inner);
        let dns:&[u8]=if s.net.level>=5{b"DNS: EXTERNAL A ANSWER"}else if s.net.dns_failed{b"DNS: FAILED"}else{b"DNS: PENDING"};
        d.text(x,y+77,dns,1,net_color(s),inner);
        d.text(x,y+99,b"HOST WIFI AT BOOT:",1,0xa0a0a6,inner);
        d.text(x,y+116,if s.wifi_len==0{b"NOT PROVIDED"}else{&s.wifi[..s.wifi_len]},1,GOLD,inner);
        d.text(x,y+137,b"NO RADIO PASSTHROUGH / NO RSSI",1,0xa0a0a6,inner);
    }
}
fn render(s:&Scene,d:Display,dirty:Rect){
    let clip=dirty.intersect(d.bounds());
    d.fill(d.bounds(),clip,BG);
    d.fill(rect(0,0,d.width,48),clip,0x141418);
    d.fill(rect(0,47,d.width,1),clip,GOLD);
    d.text(18,15,b"NULLXES / AETHER OS",2,GOLD,clip);
    d.fill(rect(0,d.height-36,d.width,36),clip,0x141418);
    d.text(12,d.height-20,b"COMPOSER 2.0 / PREVIEW",1,0xa0a0a6,clip);
    for (i,w) in s.windows.iter().enumerate(){
        let r=w.r;
        bevel(d,r,clip,i==1);
        d.fill(rect(r.x+2,r.y+3,r.w-4,32),clip,0x2a2a2f);
        let inner=clip.intersect(rect(r.x+1,r.y+1,r.w-2,r.h-2));
        d.text(r.x+12,r.y+10,w.title,2,if i==1{GOLD}else{0xb0b5bf},inner);
        for (n,line) in w.lines.iter().enumerate(){d.text(r.x+12,r.y+55+n as i32*26,line,2,0xd9dde4,inner);}
    }
    chrome(s,d,clip);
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
    (s.wifi,s.wifi_len)=host_wifi();s.net=crate::net::status();
    if s.wifi_len!=0{debug::write(b"AETHER HOST WIFI BOOT LABEL READY\n");}
    render(s,d,d.bounds());
    debug::write(b"AETHER WINDOW COMPOSITOR ONLINE\n");
    debug::write(b"AETHER COMPOSITOR FIRST FRAME PRESENTED\n");
    debug::write(b"AETHER COMPOSER 2 SHELL PREVIEW ONLINE\n");
}
pub(crate) fn poll(){
    let Some(d)=graphics::display()else{return;};
    let s=unsafe{&mut *SCENE.0.get()};if !s.online{return;}
    // Refresh status even with no keyboard or mouse activity.
    let net=crate::net::status();
    if net!=s.net{
        s.net=net;let mut dirty=net_area(d);if s.net_open{dirty=dirty.union(popup(d));}
        dirty=dirty.union(dock_button(d,2));render(s,d,dirty);
        debug::write(b"AETHER NETWORK STATUS UI UPDATED\n");
    }
    // Only idle owns scene/backbuffer; input IRQ only touches its own queue.
    for _ in 0..16{
        let Some(e)=crate::input::pop()else{break;};
        let mut dirty=cursor(s);
        match e{
            Event::Key(0x0f)=>{s.windows.swap(0,1);dirty=d.bounds();},
            Event::Key(0x31)=>{s.net_open=!s.net_open;dirty=dirty.union(popup(d)).union(dock(d));},
            Event::Key(_)=>{},
            Event::Mouse(dx,dy,b)=>{
                let old=(s.x,s.y);
                s.x=(s.x+i32::from(dx)).clamp(0,d.width-1);
                s.y=(s.y+i32::from(dy)).clamp(0,d.height-1);
                if b&1!=0&&s.buttons&1==0{
                    if net_area(d).contains(s.x,s.y)||dock_button(d,2).contains(s.x,s.y){
                        s.net_open=!s.net_open;s.drag=false;dirty=dirty.union(popup(d)).union(dock(d));
                        if s.net_open{debug::write(b"AETHER NETWORK DEBUG PANEL OPEN\n");}
                    }else if s.net_open&&popup(d).contains(s.x,s.y){s.drag=false;}
                    else if dock(d).contains(s.x,s.y){
                        let title: &[u8]=if dock_button(d,0).contains(s.x,s.y){b"SYSTEM"}else{b"WORKSPACE"};
                        if s.windows[0].title==title{s.windows.swap(0,1);dirty=d.bounds();}s.drag=false;
                    }else{for i in (0..2).rev(){
                        if s.windows[i].r.contains(s.x,s.y){
                            if i==0{s.windows.swap(0,1);dirty=d.bounds();}
                            s.drag=s.y<s.windows[1].r.y+35;break;
                        }
                    }}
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
