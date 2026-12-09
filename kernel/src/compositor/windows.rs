use super::*;

pub(super) fn focus(s:&mut Scene,i:usize){
    s.windows[i].visible=true;
    s.windows[i..].rotate_left(1);
}
pub(super) fn launch(s:&mut Scene,k:u8){
    crate::gui::defocus();
    if k==3{s.net_open=!s.net_open;if s.net_open{debug::write(b"AETHER NETWORK DEBUG PANEL OPEN\n");}return;}
    s.net_open=false;
    if k==6{desktop::open_chat(s);}
    if let Some(i)=s.windows.iter().position(|w|w.kind==k){focus(s,i);}
}
pub(super) fn maximize(s:&mut Scene,d:Display){
    let w=&mut s.windows[6];
    if w.maximized{w.r=w.restore;w.maximized=false;}
    else{w.restore=w.r;w.r=rect(8,54,d.width-16,(d.height-138).max(92));w.maximized=true;}
}
