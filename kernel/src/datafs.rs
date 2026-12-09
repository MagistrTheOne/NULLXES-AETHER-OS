//! Explicit opt-in FAT32 data volume on NVMe namespace 1.
//! Only the image layout produced by tools/make_data_disk.py is writable.
//! Root-only 8.3 files, create/replace/delete, <=4096 bytes; boot disk remains RO.
//! Publish directory entries last, mark both FATs dirty before mutation.
//! Interrupted/failed transactions require offline recovery, never auto-repair.
use core::cell::UnsafeCell;
use crate::{debug,nvme,io::DesktopEntry,scheduler::IrqGuard};
const SECTOR:usize=512;
const ROOT_FIRST:u32=2;
const ROOT_LAST:u32=9;
const MAX_FILE:usize=4096;
const BASIC:[u8;16]=[0xa2,0xa0,0xd0,0xeb,0xe5,0xb9,0x33,0x44,0x87,0xc0,0x68,0xb6,0xb7,0x26,0x99,0xc7];
const LABEL:&[u8;11]=b"AETHERDATA ";
#[derive(Clone,Copy)]
struct Volume{start:u64,end:u64,fat:u64,fat_size:u64,data:u64,clusters:u32}
struct State{volume:Option<Volume>,writable:bool}
struct Global(UnsafeCell<State>);unsafe impl Sync for Global{}
static S:Global=Global(UnsafeCell::new(State{volume:None,writable:false}));
fn u16at(b:&[u8],o:usize)->u16{u16::from_le_bytes(b[o..o+2].try_into().unwrap())}
fn u32at(b:&[u8],o:usize)->u32{u32::from_le_bytes(b[o..o+4].try_into().unwrap())}
fn u64at(b:&[u8],o:usize)->u64{u64::from_le_bytes(b[o..o+8].try_into().unwrap())}
fn put32(b:&mut[u8],o:usize,n:u32){b[o..o+4].copy_from_slice(&n.to_le_bytes());}
fn crc(mut c:u32,b:&[u8])->u32{for &v in b{c^=u32::from(v);for _ in 0..8{c=(c>>1)^(0xedb88320&0u32.wrapping_sub(c&1));}}c}
fn read(lba:u64)->Result<[u8;SECTOR],&'static str>{let mut b=[0;SECTOR];nvme::read_sector(lba,&mut b)?;Ok(b)}
fn header(lba:u64,other:u64)->Result<[u8;512],&'static str>{
    let h=read(lba)?;
    let n=u32at(&h,12)as usize;
    if &h[..8]!=b"EFI PART"||u32at(&h,8)!=0x10000||!(92..=512).contains(&n)||
        u64at(&h,24)!=lba||u64at(&h,32)!=other||u32at(&h,80)!=128||u32at(&h,84)!=128{return Err("Data GPT header");}
    let mut copy=h;copy[16..20].fill(0);
    if !crc(u32::MAX,&copy[..n])!=u32at(&h,16){return Err("Data GPT header CRC");}Ok(h)
}
fn discover()->Result<(Volume,bool),&'static str>{
    let cap=nvme::capacity().ok_or("NVMe data device absent")?;
    if cap<131072{return Err("Data disk too small");}
    let m=read(0)?;
    if m[510..]!=[0x55,0xaa]||m[450]!=0xee||u32at(&m,454)!=1||m[462..510].iter().any(|&v|v!=0){
        return Err("Data protective MBR");
    }
    let h=header(1,cap-1)?;let backup=header(cap-1,1)?;
    let first=u64at(&h,40);let last=u64at(&h,48);let a=u64at(&h,72);let z=u64at(&backup,72);
    if h[40..72]!=backup[40..72]||h[80..92]!=backup[80..92]||first<34||last>=cap-33||first>last||
        a!=2||z!=cap-33||a+32>first||z<=last{return Err("Data GPT geometry/mirror");}
    let mut sum=u32::MAX;let mut part=None;
    for i in 0..32u64{
        let b=read(a+i)?;if b!=read(z+i)?{return Err("Data GPT table mirror");}
        sum=crc(sum,&b);
        for e in b.chunks_exact(128){
            if e[..16].iter().all(|&v|v==0){continue;}
            if part.is_some()||e[..16]!=BASIC||e[16..32].iter().all(|&v|v==0)||u64at(e,48)!=0{return Err("Data GPT must contain one basic data partition");}
            let start=u64at(e,32);let end=u64at(e,40);
            if start<first||start>end||end>last{return Err("Data partition bounds");}
            let name=b"NULLXES DATA";
            if !name.iter().enumerate().all(|(i,&v)|u16at(e,56+i*2)==u16::from(v))||
                u16at(e,56+name.len()*2)!=0{return Err("Data GPT partition name");}
            part=Some((start,end+1));
        }
    }
    if !sum!=u32at(&h,88){return Err("Data GPT entry CRC");}
    let (start,end)=part.ok_or("Data partition missing")?;
    let b=read(start)?;
    if b[510..]!=[0x55,0xaa]||&b[3..11]!=b"NULLXES "||&b[71..82]!=LABEL||
        u16at(&b,11)!=512||b[13]!=1||u16at(&b,14)!=32||b[16]!=2||u16at(&b,17)!=0||
        u16at(&b,19)!=0||u16at(&b,22)!=0||u16at(&b,40)!=0||u16at(&b,42)!=0||
        u32at(&b,44)!=ROOT_FIRST||u16at(&b,48)!=1||u16at(&b,50)!=6||b!=read(start+6)?{
        return Err("Data FAT32 format/label mismatch");
    }
    let total=u64::from(u32at(&b,32));let fs=u64::from(u32at(&b,36));
    let meta=32+2*fs;
    if total!=end-start||fs==0||meta>=total||!(65525..0x0fff_fff0).contains(&(total-meta))||
        fs*128<total-meta+2{return Err("Data FAT32 geometry");}
    let v=Volume{start,end,fat:start+32,fat_size:fs,data:start+meta,clusters:(total-meta)as u32};
    let f=read(v.fat)?;if f!=read(v.fat+fs)?||u32at(&f,0)&0x0fff_ffff!=0x0fff_fff8{return Err("Data FAT reserved entries");}
    let flags=u32at(&f,4)&0x0fff_ffff;
    let clean=flags&0x0c00_0000==0x0c00_0000;
    for c in ROOT_FIRST..=ROOT_LAST{
        let n=u32at(&f,c as usize*4)&0x0fff_ffff;
        if n!=if c==ROOT_LAST{0x0fff_ffff}else{c+1}{return Err("Data root chain");}
    }
    let root=read(v.sector(ROOT_FIRST)?)?;
    if &root[..11]!=LABEL||root[11]!=8{return Err("Data root label missing");}
    debug::write(b"AETHER DATA GPT PRIMARY BACKUP CRC VALIDATED\n");
    Ok((v,clean))
}
impl Volume{
    fn sector(self,c:u32)->Result<u64,&'static str>{
        if c<2||c>=self.clusters+2{return Err("Data cluster bounds");}
        let n=self.data+u64::from(c-2);
        if n<self.start||n>=self.end{return Err("Data LBA bounds");}Ok(n)
    }
    fn fat_pair(self,index:u64)->Result<[u8;512],&'static str>{
        if index>=self.fat_size{return Err("Data FAT bounds");}
        let b=read(self.fat+index)?;
        if b!=read(self.fat+self.fat_size+index)?{return Err("Data FAT mirror mismatch");}Ok(b)
    }
    fn fat_get(self,c:u32)->Result<u32,&'static str>{
        let _=self.sector(c)?;let b=self.fat_pair(u64::from(c/128))?;
        Ok(u32at(&b,(c%128)as usize*4)&0x0fff_ffff)
    }
    fn fat_set(self,c:u32,value:u32)->Result<(),&'static str>{
        if c!=1{let _=self.sector(c)?;}
        let index=u64::from(c/128);let offset=(c%128)as usize*4;let mut b=self.fat_pair(index)?;
        let old=u32at(&b,offset);put32(&mut b,offset,(old&0xf000_0000)|(value&0x0fff_ffff));
        nvme::write_sector(self.fat+index,&b)?;nvme::write_sector(self.fat+self.fat_size+index,&b)?;
        Ok(())
    }
    fn dirty(self,dirty:bool)->Result<(),&'static str>{
        let flags=u32at(&self.fat_pair(0)?,4)&0x0fff_ffff;
        let new=if dirty{flags&!(1<<27)}else{flags|(1<<27)};
        self.fat_set(1,new)?;nvme::flush()
    }
    fn walk(self,mut f:impl FnMut(u64,usize,&[u8])->bool)->Result<(),&'static str>{
        for c in ROOT_FIRST..=ROOT_LAST{
            let lba=self.sector(c)?;let b=read(lba)?;
            for (i,e) in b.chunks_exact(32).enumerate(){
                if !f(lba,i*32,e)||e[0]==0{return Ok(());}
            }
        }Ok(())
    }
}
fn state()->&'static mut State{unsafe{&mut*S.0.get()}}
pub(crate) fn initialize(){
    let _g=IrqGuard::new();
    if nvme::capacity().is_none(){return;}
    match discover(){
        Ok((v,clean))=>{let s=state();s.volume=Some(v);s.writable=clean;
            debug::write(if clean{b"AETHER DATA FAT32 CREATE READ WRITE ONLINE\n"}else{b"AETHER DATA FAT32 DIRTY READONLY\n"});}
        Err(e)=>{debug::write(b"AETHER DATA VOLUME UNAVAILABLE: ");debug::write(e.as_bytes());debug::write(b"\n");}
    }
}
pub(crate) fn status()->&'static str{
    let _g=IrqGuard::new();let s=state();
    if nvme::capacity().is_none()||s.volume.is_none(){"Data volume absent/offline"}else if s.writable{"Data FAT32 /data: bounded RW, 4KiB per file"}else{"Data FAT32 /data: RO; offline recovery required"}
}
fn name(path:&[u8])->Result<[u8;11],&'static str>{
    let name=path.strip_prefix(b"/data/").ok_or("Data path")?;
    let mut p=name.split(|&v|v==b'.');let base=p.next().unwrap_or(&[]);let ext=p.next().unwrap_or(&[]);
    if base.is_empty()||base.len()>8||ext.len()>3||p.next().is_some()||
        !base.iter().chain(ext).all(|v|v.is_ascii_alphanumeric()||matches!(*v,b'_'|b'-')){
        return Err("Data file name: ASCII 8.3");
    }
    let mut n=[b' ';11];for (i,&v) in base.iter().enumerate(){n[i]=v.to_ascii_uppercase();}
    for (i,&v) in ext.iter().enumerate(){n[8+i]=v.to_ascii_uppercase();}Ok(n)
}
fn ordinary(e:&[u8])->bool{e[0]!=0&&e[0]!=0xe5&&e[0]!=0x05&&e[0]!=b'.'&&e[11]&0x18==0}
fn cluster(e:&[u8])->u32{(u32::from(u16at(e,20))<<16|u32::from(u16at(e,26)))&0x0fff_ffff}
pub(crate) fn list(out:&mut[DesktopEntry;16])->Result<usize,&'static str>{
    let _g=IrqGuard::new();let v=state().volume.ok_or("Data volume absent")?;let mut n=0;*out=[DesktopEntry::EMPTY;16];
    v.walk(|_,_,e|{
        if ordinary(e){
            let b=e[..8].iter().rposition(|&x|x!=b' ').map_or(0,|i|i+1);
            let x=e[8..11].iter().rposition(|&x|x!=b' ').map_or(0,|i|i+1);
            if b!=0{
                let d=&mut out[n];d.name[..b].copy_from_slice(&e[..b]);d.len=b;
                if x!=0{d.name[b]=b'.';d.name[b+1..b+1+x].copy_from_slice(&e[8..8+x]);d.len+=1+x;}
                d.size=u32at(e,28)as usize;d.kind=5;n+=1;
            }
        }n<out.len()
    })?;Ok(n)
}
pub(crate) fn read_file(path:&[u8],out:&mut[u8])->Result<usize,&'static str>{
    let _g=IrqGuard::new();let v=state().volume.ok_or("Data volume absent")?;let name=name(path)?;
    let mut found=None;
    v.walk(|_,_,e|{if ordinary(e)&&e[..11]==name{found=Some((cluster(e),u32at(e,28)as usize));false}else{true}})?;
    let (mut c,len)=found.ok_or("Data file not found")?;
    if len>MAX_FILE{return Err("Data file exceeds supported limit");}
    let count=len.min(out.len());let mut done=0;let mut seen=[0u32;8];let mut steps=0;
    while done<count{
        if c<=ROOT_LAST||steps==seen.len()||seen[..steps].contains(&c){return Err("Data file chain");}
        seen[steps]=c;steps+=1;
        let b=read(v.sector(c)?)?;let n=(count-done).min(512);out[done..done+n].copy_from_slice(&b[..n]);done+=n;
        if done<count{c=v.fat_get(c)?;}
    }Ok(done)
}
#[derive(Clone,Copy)]
struct Record{lba:u64,offset:usize,name:[u8;11],first:u32,size:usize,raw:[u8;32]}
struct Directory{records:[Option<Record>;127],count:usize,slot:Option<(u64,usize,u8)>}
impl Directory{
    fn find(&self,name:[u8;11])->Option<Record>{self.records[..self.count].iter().flatten().copied().find(|r|r.name==name)}
}
fn chain(v:Volume,mut c:u32,len:usize)->Result<([u32;8],usize),&'static str>{
    if len==0||len>MAX_FILE{return Err("Unsupported data file length");}
    let n=len.div_ceil(512);let mut frames=[0;8];
    for i in 0..n{
        if c<=ROOT_LAST||frames[..i].contains(&c){return Err("Data chain duplicate/reserved cluster");}
        let _=v.sector(c)?;frames[i]=c;
        let next=v.fat_get(c)?;
        if i+1==n{if next<0x0fff_fff8{return Err("Data chain missing EOC");}}
        else{c=next;}
    }Ok((frames,n))
}
fn inspect(v:Volume)->Result<Directory,&'static str>{
    let mut dir=Directory{records:[None;127],count:0,slot:None};
    let mut error=None;
    v.walk(|lba,o,e|{
        if e[0]==0||e[0]==0xe5{
            if dir.slot.is_none(){dir.slot=Some((lba,o,e[0]));}
            return true;
        }
        if lba==v.data&&o==0&&e[..11]==*LABEL&&e[11]==8{return true;}
        if !ordinary(e)||e[11]&!0x20!=0||e[..11].iter().any(|&b|!(b==b' '||b.is_ascii_uppercase()||b.is_ascii_digit()||matches!(b,b'_'|b'-'))){
            error=Some("Unsupported root entry; mount read-only");return false;
        }
        let name:[u8;11]=e[..11].try_into().unwrap();
        if dir.count==dir.records.len()||dir.find(name).is_some(){error=Some("Duplicate/full data directory");return false;}
        dir.records[dir.count]=Some(Record{lba,offset:o,name,first:cluster(e),size:u32at(e,28)as usize,raw:e.try_into().unwrap()});
        dir.count+=1;true
    })?;
    if let Some(e)=error{return Err(e);}
    let mut used=[0u32;127*8];let mut len=0;
    for r in dir.records[..dir.count].iter().flatten(){
        let (frames,n)=chain(v,r.first,r.size)?;
        for &c in &frames[..n]{
            if used[..len].contains(&c){return Err("Cross-linked data file");}
            used[len]=c;len+=1;
        }
    }
    Ok(dir)
}
fn allocate(v:Volume,needed:usize)->Result<[u32;8],&'static str>{
    let mut frames=[0u32;8];let mut n=0;
    for index in 0..v.fat_size.min(256){
        let b=v.fat_pair(index)?;
        for off in 0..128usize{
            let c=(index*128+off as u64)as u32;
            if c<=ROOT_LAST||c>=v.clusters+2{continue;}
            if u32at(&b,off*4)&0x0fff_ffff==0{frames[n]=c;n+=1;if n==needed{return Ok(frames);}}
        }
    }Err("Data allocation window exhausted")
}
pub(crate) fn create(path:&[u8],data:&[u8])->Result<(),&'static str>{save(path,data,false)}
pub(crate) fn replace(path:&[u8],data:&[u8])->Result<(),&'static str>{save(path,data,true)}
fn save(path:&[u8],data:&[u8],replace:bool)->Result<(),&'static str>{
    let _g=IrqGuard::new();let name=name(path)?;
    if data.is_empty()||data.len()>MAX_FILE{return Err("Data write limit: 1..4096 bytes");}
    let s=state();let v=s.volume.ok_or("Data volume absent")?;
    if !s.writable{return Err("Data volume read-only");}
    let dir=match inspect(v){Ok(d)=>d,Err(e)=>{s.writable=false;return Err(e);}};
    let existing=dir.find(name);
    if existing.is_some()&&!replace{return Err("Data file already exists; use persistset");}
    let (lba,o,old)=if let Some(r)=existing{(r.lba,r.offset,r.raw[0])}else{dir.slot.ok_or("Data root full")?};
    let (old_frames,old_n)=match existing{Some(r)=>chain(v,r.first,r.size)?,None=>([0;8],0)};
    let needed=data.len().div_ceil(512);let frames=allocate(v,needed)?;
    // Publish a new chain, update directory, then reclaim the old chain.
    // Interrupted metadata transactions leave the volume dirty (no auto-repair).
    s.writable=false;v.dirty(true)?;
    for (i,chunk) in data.chunks(512).enumerate(){
        let mut b=[0u8;512];b[..chunk.len()].copy_from_slice(chunk);nvme::write_sector(v.sector(frames[i])?,&b)?;
    }
    nvme::flush()?;
    for i in 0..needed{v.fat_set(frames[i],if i+1==needed{0x0fff_ffff}else{frames[i+1]})?;}
    nvme::flush()?;
    let mut b=read(lba)?;
    if b[o]!=old||existing.is_some_and(|r|b[o..o+32]!=r.raw){return Err("Data directory changed");}
    let e=&mut b[o..o+32];e.fill(0);e[..11].copy_from_slice(&name);e[11]=0x20;
    e[20..22].copy_from_slice(&((frames[0]>>16)as u16).to_le_bytes());
    e[26..28].copy_from_slice(&(frames[0]as u16).to_le_bytes());put32(e,28,data.len()as u32);
    nvme::write_sector(lba,&b)?;nvme::flush()?;
    for &c in &old_frames[..old_n]{v.fat_set(c,0)?;}
    nvme::flush()?;v.dirty(false)?;s.writable=true;
    debug::write(b"AETHER DATA FAT32 FILE COMMITTED\n");Ok(())
}
pub(crate) fn remove(path:&[u8])->Result<(),&'static str>{
    let _g=IrqGuard::new();let name=name(path)?;
    let s=state();let v=s.volume.ok_or("Data volume absent")?;
    if !s.writable{return Err("Data volume read-only");}
    let dir=match inspect(v){Ok(d)=>d,Err(e)=>{s.writable=false;return Err(e);}};
    let r=dir.find(name).ok_or("Data file not found")?;
    let (frames,n)=chain(v,r.first,r.size)?;
    s.writable=false;v.dirty(true)?;
    let mut b=read(r.lba)?;
    if b[r.offset..r.offset+32]!=r.raw{return Err("Data directory changed");}
    b[r.offset]=0xe5;nvme::write_sector(r.lba,&b)?;nvme::flush()?;
    for &c in &frames[..n]{v.fat_set(c,0)?;}
    nvme::flush()?;v.dirty(false)?;s.writable=true;
    debug::write(b"AETHER DATA FAT32 FILE REMOVED\n");Ok(())
}
