//! Bounded top-k MoE with lazy CRC-checked expert shards and two-slot LRU.
use super::{File,Region,R,Shape,ONE,DMAX,HMAX,u16at,u32at,crc32_update,packed_len,decode_weight,quant,clip,qmul,silu,exp_neg,math};
const EMAX:usize=8;
const TOP:usize=2;
const CACHE:usize=2;
struct Slot{
    data:Region,key:Option<usize>,stamp:u64,offsets:[usize;3],scales:[i32;3],
}
impl Slot{
    fn new(bytes:usize)->R<Self>{
        Ok(Self{data:Region::new(bytes)?,key:None,stamp:0,offsets:[0;3],scales:[0;3]})
    }
}
pub(crate) struct Experts{
    s:Shape,dtype:u16,count:usize,k:usize,router:Region,offsets:[usize;4],scales:[i32;4],crc:[u32;32],
    slots:[Slot;CACHE],clock:u64,payload:usize,
    pub hits:usize,pub misses:usize,pub evictions:usize,pub read_bytes:usize,pub routed:usize,
}
fn verify_tensor(data:&[u8],dtype:u16,scale:i32,n:usize)->R<()>{
    if scale<=0||scale>16*ONE||data.len()!=packed_len(n,dtype)?{return Err("MoE tensor bounds");}
    for j in 0..n{let v=decode_weight(data,dtype,scale,j)?;if !(-16*ONE..=16*ONE).contains(&v){return Err("MoE weight magnitude");}}
    Ok(())
}
fn cpu_linear(data:&[u8],dtype:u16,scale:i32,x:&[i32],out:&mut[i32]){
    for (r,v) in out.iter_mut().enumerate(){
        let mut sum=0i64;
        for (j,&z) in x.iter().enumerate(){sum+=i64::from(quant(data,dtype,r*x.len()+j))*i64::from(z);}
        *v=clip((sum*i64::from(scale))>>16);
    }
}
fn read_checked(f:&File,data:&mut[u8],expected:u32)->R<()>{
    let mut crc=!0u32;
    for chunk in data.chunks_mut(4096){f.exact(chunk)?;crc=crc32_update(crc,chunk);}
    let mut extra=[0;1];if f.read(&mut extra)?!=0||(!crc)!=expected{return Err("MoE shard CRC/length");}
    Ok(())
}
impl Experts{
    pub(crate) fn load(s:Shape,dtype:u16)->R<Self>{
        if !matches!(dtype,2|3){return Err("MoE requires packed INT8/INT4");}
        let f=File::open(b"/disk/apps/KLRMOE.NXM",0)?;
        let mut h=[0;32];f.exact(&mut h)?;
        if &h[..8]!=b"NXMOE001"||u16at(&h,8)as usize!=s.d||u16at(&h,10)as usize!=s.h||
            u16at(&h,12)as usize!=s.layers||u16at(&h,18)!=dtype||u32at(&h,28)!=0{return Err("MoE manifest shape");}
        let count=u16at(&h,14)as usize;let k=u16at(&h,16)as usize;
        if !(2..=EMAX).contains(&count)||!(1..=TOP).contains(&k)||k>count{return Err("MoE routing bounds");}
        let router_bytes=packed_len(count*s.d,dtype)?;
        let size=s.layers*(4+router_bytes)+s.layers*count*4;
        if u32at(&h,20)as usize!=size{return Err("MoE manifest length");}
        let mut router=Region::new(size)?;
        let data=router.bytes();read_checked(&f,data,u32at(&h,24))?;
        let mut offsets=[0;4];let mut scales=[0;4];let mut crc=[0;32];let mut at=0;
        for l in 0..s.layers{
            scales[l]=u32at(data,at)as i32;at+=4;offsets[l]=at;
            verify_tensor(&data[at..at+router_bytes],dtype,scales[l],count*s.d)?;at+=router_bytes;
        }
        for v in &mut crc[..s.layers*count]{*v=u32at(data,at);at+=4;}
        let payload=3*(4+packed_len(s.h*s.d,dtype)?);
        Ok(Self{s,dtype,count,k,router,offsets,scales,crc,
            slots:[Slot::new(payload)?,Slot::new(payload)?],clock:0,payload,
            hits:0,misses:0,evictions:0,read_bytes:0,routed:0})
    }
    pub(crate) fn expert_count(&self)->usize{self.count}
    pub(crate) fn top_k(&self)->usize{self.k}
    fn get(&mut self,layer:usize,expert:usize)->R<usize>{
        let key=layer*self.count+expert;self.clock=self.clock.checked_add(1).ok_or("MoE cache clock")?;
        if let Some(i)=self.slots.iter().position(|v|v.key==Some(key)){
            self.hits+=1;self.slots[i].stamp=self.clock;return Ok(i);
        }
        let i=self.slots.iter().position(|v|v.key.is_none()).unwrap_or_else(||if self.slots[0].stamp<=self.slots[1].stamp{0}else{1});
        if self.slots[i].key.is_some(){self.evictions+=1;}
        self.misses+=1;
        let slot=&mut self.slots[i];slot.key=None;
        // E<layer:02><expert:02>.NXE; 8.3 names. Each file independently
        // validated against manifest CRC and identity before entering cache.
        let mut path=*b"/disk/apps/E0000.NXE";
        path[12]=b'0'+(layer/10)as u8;path[13]=b'0'+(layer%10)as u8;
        path[14]=b'0'+(expert/10)as u8;path[15]=b'0'+(expert%10)as u8;
        let f=File::open(&path,0)?;let mut h=[0;32];f.exact(&mut h)?;
        if &h[..8]!=b"NXEX0001"||u16at(&h,8)as usize!=self.s.d||u16at(&h,10)as usize!=self.s.h||
            u16at(&h,12)as usize!=layer||u16at(&h,14)as usize!=expert||u16at(&h,16)!=self.dtype||
            u16at(&h,18)!=0||u32at(&h,20)as usize!=self.payload||u32at(&h,24)!=self.crc[key]||u32at(&h,28)!=0{
            return Err("MoE expert shard header");
        }
        let data=slot.data.bytes();read_checked(&f,data,self.crc[key])?;
        let n=self.s.h*self.s.d;let len=packed_len(n,self.dtype)?;let mut at=0;
        for j in 0..3{
            slot.scales[j]=u32at(data,at)as i32;at+=4;slot.offsets[j]=at;
            verify_tensor(&data[at..at+len],self.dtype,slot.scales[j],n)?;at+=len;
        }
        slot.key=Some(key);slot.stamp=self.clock;self.read_bytes+=self.payload+32;Ok(i)
    }
    fn matrix(&self,slot:usize,key:usize,op:usize,x:&[i32],out:&mut[i32],engine:&mut math::Engine,gpu:bool)->R<()>{
        let slot=&self.slots[slot];let n=self.s.h*self.s.d;let len=packed_len(n,self.dtype)?;
        let data=unsafe{core::slice::from_raw_parts(slot.data.ptr.add(slot.offsets[op]),len)};
        if x.len()*out.len()!=n{return Err("MoE matrix shape");}
        if gpu{engine.packed_linear(1000+key*3+op,data,self.dtype,slot.scales[op],x,out)}
        else{cpu_linear(data,self.dtype,slot.scales[op],x,out);Ok(())}
    }
    pub(crate) fn forward(&mut self,layer:usize,x:&[i32],out:&mut[i32],engine:&mut math::Engine,gpu:bool)->R<()>{
        if layer>=self.s.layers||x.len()!=self.s.d||out.len()!=self.s.d{return Err("MoE input shape");}
        let mut logits=[0i32;EMAX];
        let len=packed_len(self.count*self.s.d,self.dtype)?;
        let data=unsafe{core::slice::from_raw_parts(self.router.ptr.add(self.offsets[layer]),len)};
        cpu_linear(data,self.dtype,self.scales[layer],x,&mut logits[..self.count]);
        let mut selected=[0usize;TOP];let mut used=[false;EMAX];let mut weights=[0i32;TOP];
        for i in 0..self.k{
            let mut best=None;
            for e in 0..self.count{if !used[e]&&best.is_none_or(|b:usize|logits[e]>logits[b]){best=Some(e);}}
            let e=best.ok_or("MoE no expert")?;used[e]=true;selected[i]=e;
            weights[i]=exp_neg(logits[e].saturating_sub(logits[selected[0]]));
        }
        let total=weights[..self.k].iter().map(|&v|i64::from(v)).sum::<i64>();
        if total<=0{return Err("MoE route normalization");}
        let mut acc=[0i64;DMAX];let mut gate=[0i32;HMAX];let mut up=[0i32;HMAX];let mut y=[0i32;DMAX];
        for i in 0..self.k{
            let e=selected[i];let key=layer*self.count+e;let slot=self.get(layer,e)?;
            self.matrix(slot,key,0,x,&mut gate[..self.s.h],engine,gpu)?;
            self.matrix(slot,key,1,x,&mut up[..self.s.h],engine,gpu)?;
            for j in 0..self.s.h{gate[j]=qmul(silu(gate[j]),up[j]);}
            self.matrix(slot,key,2,&gate[..self.s.h],&mut y[..self.s.d],engine,gpu)?;
            for j in 0..self.s.d{acc[j]+=i64::from(y[j])*i64::from(weights[i]);}
            self.routed+=1;
        }
        for (j,v) in out.iter_mut().enumerate(){*v=clip(acc[j]/total);}
        Ok(())
    }
}
