use super::*;

// Small optional desktop texture. The boot splash is independent.
const WIDTH:usize=320;
const HEIGHT:usize=180;
pub(super) struct Wallpaper {
    pixels:[u8;WIDTH*HEIGHT*3], active:bool,
}
impl Wallpaper {
    pub(super) const fn new()->Self{Self{pixels:[0;WIDTH*HEIGHT*3],active:false}}
    pub(super) fn select(&mut self)->Result<(),&'static str>{
        self.active=false;
        let file=crate::diskfs::lookup(b"/disk/DESKTOP.RGB")?;
        if file.dir||file.size as usize!=self.pixels.len(){return Err("Expected 320x180 RGB24");}
        let mut offset=0;
        while offset<self.pixels.len(){
            let end=(offset+4096).min(self.pixels.len());
            let n=crate::diskfs::read_at(file,offset,&mut self.pixels[offset..end])?;
            if n==0||n>end-offset{return Err("Wallpaper read failed");}
            offset+=n;
        }
        self.active=true;Ok(())
    }
    pub(super) fn clear(&mut self){self.active=false;}
    pub(super) fn paint(&self,d:Display,clip:Rect,solid:u32){
        if !self.active{d.fill(d.bounds(),clip,solid);return;}
        let area=clip.intersect(d.bounds());
        let w=d.width as usize;let h=d.height as usize;
        let (sw,sh)=if w*HEIGHT>=h*WIDTH{(WIDTH,(WIDTH*h/w).max(1))}else{((HEIGHT*w/h).max(1),HEIGHT)};
        let mut row=[0u32;64];
        let n=area.w as usize;
        for y in area.y..area.y+area.h{
            let sy=(HEIGHT-sh)/2+y as usize*sh/h;
            for start in (0..n).step_by(row.len()){
            let count=(n-start).min(row.len());
            for (i,p) in row[..count].iter_mut().enumerate(){
                let sx=(WIDTH-sw)/2+(area.x as usize+start+i)*sw/w;
                let at=(sy*WIDTH+sx)*3;let rgb=&self.pixels[at..at+3];
                *p=u32::from_be_bytes([0,rgb[0],rgb[1],rgb[2]]);
            }
            d.blit(area.x+start as i32,y,count,1,&row[..count],area);
            }
        }
    }
}
