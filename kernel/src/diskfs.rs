//! Read-only FAT16/FAT32 volume on the existing AHCI device. BSP only.
//! Supports primary MBR partitions, primary GPT with CRC checks, and superfloppy.
//! 8.3 names only; bounded directory and cluster walks. No writes to ESP.
use crate::{storage,debug,scheduler::IrqGuard};
use core::cell::UnsafeCell;
const SECTOR:usize=512;
const MAX_CHAIN:u32=1024;
const FILE_CHAIN:usize=65536;
const INDEX_WORK:usize=8192;
// Immutable boot media: retain one validated prefix and a cycle-detection
// hash table. A different file resets the cache. No allocation or user alias.
struct Index{cluster:u32,size:u32,len:usize,chain:[u32;FILE_CHAIN],seen:[u32;FILE_CHAIN*2]}
struct GlobalIndex(UnsafeCell<Index>);unsafe impl Sync for GlobalIndex{}
static INDEX:GlobalIndex=GlobalIndex(UnsafeCell::new(Index{cluster:0,size:0,len:0,chain:[0;FILE_CHAIN],seen:[0;FILE_CHAIN*2]}));
impl Index{
    fn select(&mut self,file:File){
        if self.cluster!=file.cluster||self.size!=file.size{
            self.cluster=file.cluster;self.size=file.size;self.len=0;self.seen.fill(0);
        }
    }
    fn extend(&mut self,v:Volume,n:usize)->Result<(),&'static str>{
        if n>FILE_CHAIN||n.saturating_sub(self.len)>INDEX_WORK{return Err("FAT index window; read sequentially");}
        while self.len<n{
            let c=if self.len==0{self.cluster}else{v.next(self.chain[self.len-1])?.ok_or("FAT truncated chain")?};
            if !v.valid(c){return Err("FAT file chain bounds");}
            let mut i=(c.wrapping_mul(0x9e3779b1)as usize)&(self.seen.len()-1);
            while self.seen[i]!=0{
                if self.seen[i]==c{return Err("FAT cyclic chain");}
                i=(i+1)&(self.seen.len()-1);
            }
            self.seen[i]=c;self.chain[self.len]=c;self.len+=1;
        }Ok(())
    }
}
const ESP:[u8;16]=[0x28,0x73,0x2a,0xc1,0x1f,0xf8,0xd2,0x11,0xba,0x4b,0x00,0xa0,0xc9,0x3e,0xc9,0x3b];
const BASIC:[u8;16]=[0xa2,0xa0,0xd0,0xeb,0xe5,0xb9,0x33,0x44,0x87,0xc0,0x68,0xb6,0xb7,0x26,0x99,0xc7];
fn u16at(b:&[u8],o:usize)->u16{u16::from_le_bytes([b[o],b[o+1]])}
fn u32at(b:&[u8],o:usize)->u32{u32::from_le_bytes(b[o..o+4].try_into().unwrap())}
fn u64at(b:&[u8],o:usize)->u64{u64::from_le_bytes(b[o..o+8].try_into().unwrap())}
fn crc(mut c:u32,b:&[u8])->u32{for &v in b{c^=u32::from(v);for _ in 0..8{c=(c>>1)^(0xedb88320&0u32.wrapping_sub(c&1));}}c}
fn read(lba:u64)->Result<[u8;SECTOR],&'static str>{let mut b=[0;SECTOR];storage::read_sector(lba,&mut b)?;Ok(b)}
#[derive(Clone,Copy)]
struct Volume{start:u64,end:u64,fat:u64,fat_size:u64,data:u64,root:u64,root_sectors:u64,root_cluster:u32,clusters:u32,spc:u32,fat32:bool}
struct Global(UnsafeCell<Option<Volume>>);unsafe impl Sync for Global{}
static VOL:Global=Global(UnsafeCell::new(None));
#[derive(Clone,Copy)]
pub(crate) struct File{pub cluster:u32,pub size:u32,pub dir:bool}
#[derive(Clone,Copy)]
pub(crate) struct Entry{pub name:[u8;12],pub len:usize,pub file:File}
impl Entry{pub const EMPTY:Self=Self{name:[0;12],len:0,file:File{cluster:0,size:0,dir:false}};}
fn volume()->Result<Volume,&'static str>{let _g=IrqGuard::new();unsafe{*VOL.0.get()}.ok_or("disk volume offline")}
fn parse(start:u64,end:u64)->Result<Volume,&'static str>{
    let b=read(start)?;
    if b[510..]!=[0x55,0xaa]||!matches!(b[0],0xeb|0xe9)||u16at(&b,11)!=512{return Err("FAT BPB");}
    let spc=u32::from(b[13]);let reserved=u64::from(u16at(&b,14));let fats=u64::from(b[16]);
    let roots=u64::from(u16at(&b,17));let t16=u64::from(u16at(&b,19));let t32=u64::from(u32at(&b,32));
    let total=if t16!=0{t16}else{t32};let f16=u64::from(u16at(&b,22));let f32=u64::from(u32at(&b,36));
    let fs=if f16!=0{f16}else{f32};let rs=(roots*32).div_ceil(512);
    if spc==0||spc>128||!spc.is_power_of_two()||reserved==0||!(1..=2).contains(&fats)||fs==0||
        total==0||start.checked_add(total).is_none_or(|x|x>end){return Err("FAT geometry");}
    let meta=reserved+fats*fs+rs;if meta>=total{return Err("FAT data bounds");}
    let clusters=(total-meta)/u64::from(spc);
    if !(4085..0x0fff_fff5).contains(&clusters){return Err("FAT12/invalid cluster count");}
    let fat32=clusters>=65525;
    if fat32&&(f16!=0||roots!=0||u16at(&b,42)!=0)||!fat32&&(f16==0||roots==0){return Err("FAT type mismatch");}
    if fs*512/(if fat32{4}else{2})<clusters+2{return Err("FAT table too short");}
    let active=if fat32&&u16at(&b,40)&0x80!=0{u64::from(u16at(&b,40)&15)}else{0};
    if active>=fats{return Err("FAT active index");}
    let root_cluster=if fat32{u32at(&b,44)&0x0fff_ffff}else{0};
    let v=Volume{start,end:start+total,fat:start+reserved+active*fs,fat_size:fs,
        data:start+meta,root:start+reserved+fats*fs,root_sectors:rs,root_cluster,clusters:clusters as u32,spc,fat32};
    if fat32&&!v.valid(root_cluster){return Err("FAT root cluster");}Ok(v)
}
fn gpt(cap:u64)->Result<Volume,&'static str>{
    let h=read(1)?;if &h[..8]!=b"EFI PART"||u32at(&h,8)!=0x10000{return Err("GPT signature/version");}
    let n=u32at(&h,12)as usize;if !(92..=512).contains(&n)||u64at(&h,24)!=1{return Err("GPT header");}
    let mut copy=h;copy[16..20].fill(0);if (!crc(u32::MAX,&copy[..n]))!=u32at(&h,16){return Err("GPT header CRC");}
    let first=u64at(&h,40);let last=u64at(&h,48);let table=u64at(&h,72);let count=u32at(&h,80)as usize;
    if first<2||first>last||last>=cap||u64at(&h,32)>=cap||count==0||count>128||u32at(&h,84)!=128||
        table<2||table.checked_add((count*128).div_ceil(512)as u64).is_none_or(|x|x>first){return Err("GPT bounds");}
    let mut candidates=[(0u64,0u64);128];let mut used=0;let mut crcval=u32::MAX;
    for i in 0..(count*128).div_ceil(512){
        let b=read(table+i as u64)?;let bytes=(count*128-i*512).min(512);crcval=crc(crcval,&b[..bytes]);
        for e in b[..bytes].chunks_exact(128){
            if e[..16]!=ESP&&e[..16]!=BASIC{continue;}
            let a=u64at(e,32);let z=u64at(e,40);
            if a<first||a>z||z>last{return Err("GPT partition bounds");}
            candidates[used]=(a,z+1);used+=1;
        }
    }
    if (!crcval)!=u32at(&h,88){return Err("GPT entry CRC");}
    for &(a,z) in &candidates[..used]{if let Ok(v)=parse(a,z){debug::write(b"AETHER GPT PARTITION ONLINE\n");return Ok(v);}}
    Err("GPT FAT partition absent")
}
fn discover(cap:u64)->Result<Volume,&'static str>{
    let m=read(0)?;if m[510..]!=[0x55,0xaa]{return Err("disk signature");}
    if (0..4).any(|i|m[446+i*16+4]==0xee){return gpt(cap);}
    for i in 0..4{
        let p=446+i*16;
        if !matches!(m[p+4],0x04|0x06|0x0b|0x0c|0x0e|0xef){continue;}
        let a=u64::from(u32at(&m,p+8));let n=u64::from(u32at(&m,p+12));
        if a==0||n==0||a.checked_add(n).is_none_or(|x|x>cap){continue;}
        if let Ok(v)=parse(a,a+n){debug::write(b"AETHER MBR PARTITION ONLINE\n");return Ok(v);}
    }
    parse(0,cap)
}
pub(crate) fn initialize(){
    let result=storage::capacity().ok_or("block device absent").and_then(discover);
    match result{
        Ok(v)=>{unsafe{*VOL.0.get()=Some(v);}
            debug::write(if v.fat32{b"AETHER FAT32 READONLY MOUNT ONLINE\n"}else{b"AETHER FAT16 READONLY MOUNT ONLINE\n"});
            debug::write(b"AETHER PERSISTENT STORAGE READ ONLINE\n");
        }
        Err(e)=>{debug::write(b"AETHER DISKFS UNAVAILABLE: ");debug::write(e.as_bytes());debug::write(b"\n");}
    }
}
impl Volume{
    fn valid(self,c:u32)->bool{c>=2&&c<self.clusters+2&&c<(if self.fat32{0x0fff_fff0}else{0xfff0})}
    fn sector(self,c:u32)->Result<u64,&'static str>{
        if !self.valid(c){return Err("FAT cluster range");}
        let s=self.data+u64::from(c-2)*u64::from(self.spc);
        if s<self.start||s+u64::from(self.spc)>self.end{return Err("FAT sector range");}Ok(s)
    }
    fn next(self,c:u32)->Result<Option<u32>,&'static str>{
        if !self.valid(c){return Err("FAT chain range");}
        let width=if self.fat32{4}else{2};let offset=u64::from(c)*width;
        if offset/512>=self.fat_size{return Err("FAT entry bounds");}
        let b=read(self.fat+offset/512)?;let o=(offset%512)as usize;
        let v=if self.fat32{u32at(&b,o)&0x0fff_ffff}else{u32::from(u16at(&b,o))};
        if v>=if self.fat32{0x0fff_fff8}else{0xfff8}{return Ok(None);}
        if !self.valid(v)||v>=if self.fat32{0x0fff_fff0}else{0xfff0}{return Err("FAT chain corrupt");}Ok(Some(v))
    }
    fn root(self)->File{File{cluster:self.root_cluster,size:0,dir:true}}
    fn walk(self,dir:File,mut visit:impl FnMut(Entry)->bool)->Result<(),&'static str>{
        if !dir.dir{return Err("not directory");}
        let mut cluster=dir.cluster;let mut walked=0usize;let mut sectors=0;let mut seen=[0u32;MAX_CHAIN as usize];
        loop{
            if cluster!=0{
                if walked>=seen.len()||seen[..walked].contains(&cluster){return Err("FAT cyclic directory");}
                seen[walked]=cluster;
            }
            let (start,count)=if cluster==0&&!self.fat32{(self.root,self.root_sectors)}else{(self.sector(cluster)?,u64::from(self.spc))};
            for s in start..start+count{
                sectors+=1;if sectors>1024{return Err("FAT directory sector limit");}
                let b=read(s)?;
                for e in b.chunks_exact(32){
                    if e[0]==0{return Ok(());}
                    if e[0]==0xe5||e[0]==0x05||e[0]==b'.'||e[11]&8!=0{continue;}
                    let base=e[..8].iter().rposition(|&v|v!=b' ').map_or(0,|i|i+1);
                    let ext=e[8..11].iter().rposition(|&v|v!=b' ').map_or(0,|i|i+1);
                    if base==0||e[..11].iter().any(|&v|v<32||v>=127||v==b'/'){continue;}
                    let mut entry=Entry::EMPTY;entry.name[..base].copy_from_slice(&e[..base]);entry.len=base;
                    if ext!=0{entry.name[base]=b'.';entry.name[base+1..base+1+ext].copy_from_slice(&e[8..8+ext]);entry.len+=1+ext;}
                    let low=u32::from(u16at(e,26));let high=if self.fat32{u32::from(u16at(e,20))<<16}else{0};
                    entry.file=File{cluster:(high|low)&0x0fff_ffff,size:u32at(e,28),dir:e[11]&16!=0};
                    if (entry.file.dir||entry.file.size!=0)&&!self.valid(entry.file.cluster){continue;}
                    if !visit(entry){return Ok(());}
                }
            }
            if cluster==0{return Ok(());}
            walked+=1;if walked>=MAX_CHAIN.min(self.clusters) as usize{return Err("FAT directory chain limit");}
            match self.next(cluster)?{Some(c)=>cluster=c,None=>return Ok(())}
        }
    }
}
fn resolve(v:Volume,path:&[u8])->Result<File,&'static str>{
    if path==b"/disk"||path==b"/disk/"{return Ok(v.root());}
    let tail=path.strip_prefix(b"/disk/").ok_or("disk path")?;
    if tail.is_empty()||tail.len()>128{return Err("disk path length");}
    let mut file=v.root();
    for (depth,part) in tail.split(|&x|x==b'/').enumerate(){
        if depth>=8||part.is_empty()||part.len()>12||part==b"."||part==b".."{return Err("disk path component");}
        let mut found=None;
        v.walk(file,|e|{if e.name[..e.len].eq_ignore_ascii_case(part){found=Some(e.file);false}else{true}})?;
        file=found.ok_or("disk file not found")?;
    }
    Ok(file)
}
pub(crate) fn lookup(path:&[u8])->Result<File,&'static str>{let v=volume()?;resolve(v,path)}
pub(crate) fn list(path:&[u8],out:&mut[Entry;16])->Result<usize,&'static str>{
    let v=volume()?;let f=resolve(v,path)?;let mut n=0;*out=[Entry::EMPTY;16];
    v.walk(f,|e|{out[n]=e;n+=1;n<out.len()})?;Ok(n)
}
pub(crate) fn read_at(file:File,offset:usize,out:&mut[u8])->Result<usize,&'static str>{
    let _g=IrqGuard::new();
    let v=volume()?;if file.dir{return Err("cannot read directory");}
    let count=out.len().min((file.size as usize).saturating_sub(offset));if count==0{return Ok(0);}
    let cb=v.spc as usize*512;let skip=offset/cb;
    let end=offset.checked_add(count).ok_or("FAT read overflow")?.div_ceil(cb);
    if end>FILE_CHAIN{return Err("FAT read chain limit");}
    let index=unsafe{&mut*INDEX.0.get()};index.select(file);index.extend(v,end)?;
    let mut done=0;let mut local=offset%cb;
    for &c in &index.chain[skip..end]{
        let start=v.sector(c)?;
        while local<cb&&done<count{
            let b=read(start+(local/512)as u64)?;let o=local%512;let n=(512-o).min(count-done);
            out[done..done+n].copy_from_slice(&b[o..o+n]);done+=n;local+=n;
        }
        if done==count{return Ok(done);}local=0;
    }
    Err("FAT short indexed read")
}
