use super::*;
pub(super) fn blend(a:u32,b:u32,t:u32)->u32{
    let mix=|shift:u32|((((a>>shift)&255)*(256-t)+((b>>shift)&255)*t)>>8)<<shift;
    mix(16)|mix(8)|mix(0)
}
// Rounded scanlines, integer-only gradient. No floating point in kernel.
pub(super) fn rounded(d:Display,r:Rect,clip:Rect,radius:i32,top:u32,bottom:u32){
    if r.w<=0||r.h<=0{return;}
    let rad=radius.max(0).min(r.w/2).min(r.h/2);let area=r.intersect(clip).intersect(d.bounds());
    if !nonempty(area){return;}
    for y in area.y..area.y+area.h{
        let rel=y-r.y;let edge=rel.min(r.h-1-rel);let mut inset=0;
        if edge<rad{let dy=rad-1-edge;while inset<rad&&(rad-1-inset)*(rad-1-inset)+dy*dy>rad*rad{inset+=1;}}
        let color=blend(top,bottom,(rel as u32*256/r.h as u32).min(256));
        d.fill(rect(r.x+inset,y,r.w-2*inset,1),clip,color);
    }
}
pub(super) fn panel(d:Display,r:Rect,clip:Rect,active:bool){
    if !overlaps(painted(r),clip){return;}
    rounded(d,rect(r.x+4,r.y+6,r.w,r.h),clip,12,0x080809,0x080809);
    rounded(d,r,clip,11,if active{LIGHT}else{0x51515a},if active{0x776021}else{0x2a2a2f});
    rounded(d,rect(r.x+1,r.y+1,r.w-2,r.h-2),clip,10,0x202027,0x141418);
}
pub(super) fn button(d:Display,r:Rect,clip:Rect,active:bool){
    if !overlaps(r,clip){return;}
    rounded(d,r,clip,8,if active{0x9e7f35}else{0x393940},0x111113);
    rounded(d,rect(r.x+1,r.y+1,r.w-2,r.h-2),clip,7,if active{0x504222}else{0x2b2b31},0x17171b);
}
pub(super) fn icon(d:Display,k:u8,x:i32,y:i32,clip:Rect,color:u32){
    if !overlaps(rect(x,y,32,32),clip){return;}
    match k{
        0=>{rounded(d,rect(x,y,30,23),clip,4,LIGHT,0x806020);rounded(d,rect(x+3,y+3,24,15),clip,2,0x353840,0x15151a);d.fill(rect(x+12,y+23,6,5),clip,GOLD);d.fill(rect(x+6,y+28,18,2),clip,LIGHT);}
        1=>{rounded(d,rect(x+1,y+2,15,10),clip,3,LIGHT,0xa27e2f);rounded(d,rect(x,y+8,32,24),clip,4,0xc49a43,0x6a4d19);rounded(d,rect(x+2,y+10,28,19),clip,3,LIGHT,0xa67c31);}
        2=>{rounded(d,rect(x,y+3,32,26),clip,5,LIGHT,0x816124);rounded(d,rect(x+2,y+5,28,22),clip,4,0x24242a,0x09090b);d.text(x+5,y+10,b">_",2,LIGHT,clip);}
        3=>{rounded(d,rect(x,y+4,30,22),clip,4,color,0x4b4534);rounded(d,rect(x+2,y+6,26,17),clip,3,0x25252b,0x101013);for i in 0..3{d.fill(rect(x+5+i*7,y+10,4,7),clip,color);}d.fill(rect(x+12,y+26,6,4),clip,color);}
        _=>{rounded(d,rect(x+5,y,22,30),clip,3,0xf0e0b5,0x937746);d.fill(rect(x+9,y+9,14,2),clip,0x786438);d.fill(rect(x+9,y+15,14,2),clip,0x786438);}
    }
}
