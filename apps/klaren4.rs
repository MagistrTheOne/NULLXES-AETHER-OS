#![no_std]
#![no_main]
// KLAREN Native Runtime V4: resident quantized GEMV, fused attention and optional sharded MoE.
#[path="klaren4_math.rs"]
mod math;
#[path="klaren4_moe.rs"]
mod moe;
use core::{arch::{asm,global_asm},slice};
global_asm!(r#"
.section .text.entry,"ax"
.global _start
_start:
    and rsp,-16
    call klaren_main
    mov edi,eax
    mov eax,2
    int 0x80
    ud2
"#);
const ONE:i32=65536;
const LIMIT:i32=64*ONE;
const BASE_VOCAB:usize=258;
const VMAX:usize=512;
const MERGES:usize=VMAX-BASE_VOCAB;
const BOS:usize=256;
const EOS:usize=257;
const DMAX:usize=128;
const HMAX:usize=256;
const CMAX:usize=256;
const FILE_MAX:usize=2*1024*1024;
type R<T>=Result<T,&'static str>;
fn syscall(n:u64,a:u64,b:u64,c:u64)->i64{
    let mut ret=n;
    unsafe{asm!("int 0x80",inout("rax")ret,in("rdi")a,in("rsi")b,in("rdx")c,options(nostack));}
    ret as i64
}
fn checked(n:i64)->R<usize>{if n<0{Err("syscall failed")}else{Ok(n as usize)}}
struct File(usize);
impl File{
    fn open(path:&[u8],flags:u64)->R<Self>{
        Ok(Self(checked(syscall(9,path.as_ptr()as u64,path.len()as u64,flags))?))
    }
    fn read(&self,out:&mut[u8])->R<usize>{
        checked(syscall(10,self.0 as u64,out.as_mut_ptr()as u64,out.len().min(4096)as u64))
    }
    fn exact(&self,mut out:&mut[u8])->R<()>{
        while !out.is_empty(){let n=self.read(out)?;if n==0||n>out.len(){return Err("truncated file");}out=&mut out[n..];}
        Ok(())
    }
    fn write(&self,mut data:&[u8])->R<()>{
        while !data.is_empty(){
            let n=checked(syscall(11,self.0 as u64,data.as_ptr()as u64,data.len().min(256)as u64))?;
            if n==0||n>data.len(){return Err("short report write");}data=&data[n..];
        }Ok(())
    }
}
impl Drop for File{fn drop(&mut self){let _=syscall(12,self.0 as u64,0,0);}}
struct Region{ptr:*mut u8,bytes:usize}
impl Region{
    fn new(bytes:usize)->R<Self>{
        if bytes==0||bytes>8*1024*1024{return Err("runtime allocation limit");}
        let p=checked(syscall(26,bytes as u64,0,0))?;
        if p==0||p&4095!=0{return Err("bad mmap result");}
        Ok(Self{ptr:p as *mut u8,bytes})
    }
    fn bytes(&mut self)->&mut[u8]{unsafe{slice::from_raw_parts_mut(self.ptr,self.bytes)}}
    fn words(&mut self)->&mut[i32]{assert!(self.bytes%4==0);unsafe{slice::from_raw_parts_mut(self.ptr.cast(),self.bytes/4)}}
}
impl Drop for Region{fn drop(&mut self){let _=syscall(27,self.ptr as u64,self.bytes as u64,0);}}

#[derive(Clone,Copy)]
struct Shape{d:usize,h:usize,layers:usize,ctx:usize,vocab:usize,heads:usize}
impl Shape{
    fn valid(self)->bool{
        (4..=DMAX).contains(&self.d)&&(4..=HMAX).contains(&self.h)&&
        (1..=4).contains(&self.layers)&&(2..=CMAX).contains(&self.ctx)&&
        (BASE_VOCAB..=VMAX).contains(&self.vocab)&&(1..=8).contains(&self.heads)&&
        self.d%self.heads==0&&(self.d/self.heads)%2==0
    }
    fn tensors(self)->usize{4+self.layers*9}
    fn dims(self,i:usize)->(usize,usize){
        if i==0{return (self.vocab,self.d);}
        if i==1{return (self.ctx,self.d/self.heads);}
        if i==self.tensors()-2{return (1,self.d);}
        if i==self.tensors()-1{return (self.vocab,self.d);}
        match (i-2)%9{
            0|5=>(1,self.d),1..=4=>(self.d,self.d),6|7=>(self.h,self.d),_=>(self.d,self.h),
        }
    }
    fn len(self,i:usize)->usize{let (r,c)=self.dims(i);r*c}
}
fn u16at(b:&[u8],i:usize)->u16{u16::from_le_bytes([b[i],b[i+1]])}
fn u32at(b:&[u8],i:usize)->u32{u32::from_le_bytes(b[i..i+4].try_into().unwrap())}
fn crc32_update(mut c:u32,b:&[u8])->u32{
    for &v in b{c^=u32::from(v);for _ in 0..8{c=(c>>1)^(0xedb88320&0u32.wrapping_sub(c&1));}}
    c
}
fn fp16_q(v:u16)->R<i32>{
    let e=((v>>10)&31)as i32;let m=i64::from(v&1023);
    if e==31{return Err("nonfinite FP16 weight");}
    // Half normal: (1024+m)*2^(e-25); subnormal: m*2^-24.
    let (n,shift)=if e==0{(m,-8)}else{(1024+m,e-9)};
    let q=if shift>=0{n<<shift}else{(n+(1i64<<(-shift-1)))>>(-shift)};
    let q=if v&0x8000!=0{-q}else{q};
    if q.abs()>16*i64::from(ONE){return Err("weight magnitude limit");}Ok(q as i32)
}
fn packed_len(n:usize,dtype:u16)->R<usize>{match dtype{1=>Ok(n*2),2=>Ok(n),3=>Ok(n.div_ceil(2)),_=>Err("unsupported weight dtype")}}

struct Tokenizer{pairs:[(u16,u16);MERGES],n:usize,lengths:[u8;VMAX]}
impl Tokenizer{
    fn load(payload:&[u8],n:usize)->R<Self>{
        if n>MERGES||payload.len()<n*4{return Err("BPE table size");}
        let mut t=Self{pairs:[(0,0);MERGES],n,lengths:[0;VMAX]};
        t.lengths[..256].fill(1);
        for i in 0..n{
            let a=u16at(payload,i*4);let b=u16at(payload,i*4+2);let id=BASE_VOCAB+i;
            if a as usize>=id||b as usize>=id||t.lengths[a as usize]==0||t.lengths[b as usize]==0||
                t.pairs[..i].contains(&(a,b)){return Err("BPE invalid merge");}
            let len=u16::from(t.lengths[a as usize])+u16::from(t.lengths[b as usize]);
            if len>64{return Err("BPE token too long");}
            t.pairs[i]=(a,b);t.lengths[id]=len as u8;
        }
        Ok(t)
    }
    fn encode(&self,bytes:&[u8],out:&mut[u16;CMAX])->R<usize>{
        if bytes.len()>out.len(){return Err("prompt byte limit");}
        let mut n=bytes.len();
        for (i,&b) in bytes.iter().enumerate(){out[i]=u16::from(b);}
        for i in 0..self.n{
            let (a,b)=self.pairs[i];let id=(BASE_VOCAB+i)as u16;
            let mut r=0;let mut w=0;
            while r<n{
                if r+1<n&&out[r]==a&&out[r+1]==b{out[w]=id;r+=2;}
                else{out[w]=out[r];r+=1;}w+=1;
            }
            n=w;
        }
        Ok(n)
    }
    fn decode(&self,id:usize,out:&mut[u8;64])->R<usize>{
        if id>=BASE_VOCAB+self.n||self.lengths[id]==0{return Err("BPE special token");}
        let mut stack=[0u16;128];let mut sp=1;let mut n=0;stack[0]=id as u16;
        while sp!=0{
            sp-=1;let t=stack[sp]as usize;
            if t<256{if n>=out.len(){return Err("BPE decode overflow");}out[n]=t as u8;n+=1;}
            else{
                let (a,b)=self.pairs[t-BASE_VOCAB];
                if sp+2>stack.len(){return Err("BPE decode stack");}
                stack[sp]=b;stack[sp+1]=a;sp+=2;
            }
        }
        Ok(n)
    }
}

struct Model{shape:Shape,dtype:u16,weights:Region,offsets:[usize;40],scales:[i32;40],tok:Tokenizer}
fn quant(data:&[u8],dtype:u16,j:usize)->i32{
    if dtype==2{i32::from(data[j]as i8)}
    else{let v=(data[j/2]>>(4*(j%2)))&15;if v>=8{i32::from(v)-16}else{i32::from(v)}}
}
fn decode_weight(data:&[u8],dtype:u16,scale:i32,j:usize)->R<i32>{
    if dtype==1{fp16_q(u16at(data,j*2))}
    else{quant(data,dtype,j).checked_mul(scale).ok_or("quantization overflow")}
}
impl Model{
    fn load()->R<Self>{
        let path:&[u8]=if cfg!(klr_moe){b"/disk/apps/KLRMOE.NXW"}else{b"/disk/apps/KLAREN2.NXW"};
        let file=File::open(path,0)?;
        let mut h=[0;32];file.exact(&mut h)?;
        if &h[..8]!=b"NXKLR002"{return Err("bad NXW2 header");}
        let s=Shape{d:u16at(&h,8)as usize,h:u16at(&h,10)as usize,layers:u16at(&h,12)as usize,
            ctx:u16at(&h,14)as usize,vocab:u16at(&h,16)as usize,heads:u32at(&h,28)as usize};
        if !s.valid(){return Err("model shape unsupported");}
        let dtype=u16at(&h,18);let mut bytes=(s.vocab-BASE_VOCAB)*4;
        for i in 0..s.tensors(){bytes+=4+packed_len(s.len(i),dtype)?;}
        if bytes==0||bytes+32>FILE_MAX||u32at(&h,20)as usize!=bytes{return Err("model payload size");}
        // Retain just the packed payload. Chunked disk reads and incremental
        // CRC; no full-model expanded copy or unvalidated inference.
        let mut weights=Region::new(bytes)?;
        let payload=weights.bytes();let mut crc=!0u32;
        for chunk in payload.chunks_mut(4096){file.exact(chunk)?;crc=crc32_update(crc,chunk);}
        let mut extra=[0;1];if file.read(&mut extra)?!=0{return Err("trailing model bytes");}
        if (!crc)!=u32at(&h,24){return Err("model CRC32 mismatch");}
        let tok=Tokenizer::load(payload,s.vocab-BASE_VOCAB)?;
        let mut at=(s.vocab-BASE_VOCAB)*4;let mut offsets=[0;40];let mut scales=[0;40];
        for i in 0..s.tensors(){
            let n=s.len(i);let scale=u32at(payload,at)as i32;at+=4;
            if dtype==1&&scale!=0||dtype!=1&&(scale<=0||scale>16*ONE){return Err("invalid quantization scale");}
            let len=packed_len(n,dtype)?;let data=&payload[at..at+len];
            offsets[i]=at;scales[i]=scale;at+=len;
            for j in 0..n{
                let q=decode_weight(data,dtype,scale,j)?;
                if !(-16*ONE..=16*ONE).contains(&q){return Err("weight magnitude limit");}
                if i==1&&!(-ONE..=ONE).contains(&q){return Err("RoPE table range");}
            }
        }
        Ok(Self{shape:s,dtype,weights,offsets,scales,tok})
    }
    fn data(&self,i:usize)->&[u8]{
        let len=packed_len(self.shape.len(i),self.dtype).unwrap();
        unsafe{slice::from_raw_parts(self.weights.ptr.add(self.offsets[i]),len)}
    }
    fn unpack(&self,i:usize,first:usize,out:&mut[i32])->R<()>{
        if first.checked_add(out.len()).is_none_or(|n|n>self.shape.len(i)){return Err("tensor range");}
        let data=self.data(i);
        for (j,v) in out.iter_mut().enumerate(){*v=decode_weight(data,self.dtype,self.scales[i],first+j)?;}
        Ok(())
    }
    fn linear(&self,i:usize,x:&[i32],out:&mut[i32],engine:&mut math::Engine,
              scratch:Option<&mut Region>,gpu:bool)->R<()>{
        let (rows,cols)=self.shape.dims(i);
        if rows!=out.len()||cols!=x.len(){return Err("linear shape");}
        if gpu&&matches!(self.dtype,2|3){return engine.packed_linear(i,self.data(i),self.dtype,self.scales[i],x,out);}
        if !gpu&&matches!(self.dtype,2|3){
            // Exact integer accumulation directly from packed signed weights.
            // Apply the shared Q16.16 scale once per row. Loader validated
            // every decoded weight, so bounded dimensions avoid i64 overflow.
            let data=self.data(i);let scale=i64::from(self.scales[i]);
            for (r,v) in out.iter_mut().enumerate(){
                let mut sum=0i64;
                for (j,&z) in x.iter().enumerate(){sum+=i64::from(quant(data,self.dtype,r*cols+j))*i64::from(z);}
                *v=clip((sum*scale)>>16);
            }
            return Ok(());
        }
        let work=scratch.ok_or("linear scratch absent")?.words();
        if work.len()<rows*cols{return Err("linear scratch size");}
        let w=&mut work[..rows*cols];self.unpack(i,0,w)?;
        engine.linear(w,x,out)
    }
}
fn clip(x:i64)->i32{x.clamp(-i64::from(LIMIT),i64::from(LIMIT))as i32}
fn qmul(a:i32,b:i32)->i32{clip((i64::from(a)*i64::from(b))>>16)}
fn residual(x:&mut[i32],y:&[i32]){for (a,&b) in x.iter_mut().zip(y){*a=clip(i64::from(*a)+i64::from(b));}}
fn isqrt(n:u64)->u64{
    if n==0{return 0;}
    let mut x=1u64<<((64-n.leading_zeros()).div_ceil(2));
    loop{let y=(x+n/x)/2;if y>=x{return x;}x=y;}
}
fn rms(x:&[i32],w:&[i32],out:&mut[i32]){
    let mean=x.iter().map(|&v|(i64::from(v)*i64::from(v))as u64).sum::<u64>()/x.len()as u64;
    let root=isqrt(mean+42950).max(1)as i64; // epsilon ~= 1e-5
    for i in 0..x.len(){out[i]=clip(i64::from(x[i])*i64::from(w[i])/root);}
}
fn exp_neg(x:i32)->i32{
    // Stable fixed-point approximation (1+x/256)^256, x in [-16,0].
    if x<=-16*ONE{return 0;}
    let mut y=ONE+x.min(0)/256;
    for _ in 0..8{y=qmul(y,y);}y
}

fn rotate(q:&mut[i32],k:&mut[i32],row:&[i32],head:usize){
    for (q,k) in q.chunks_exact_mut(head).zip(k.chunks_exact_mut(head)){
        for i in (0..head).step_by(2){
            let c=row[i];let s=row[i+1];
            let a=q[i];let b=q[i+1];
            q[i]=clip((i64::from(a)*i64::from(c)-i64::from(b)*i64::from(s))>>16);
            q[i+1]=clip((i64::from(a)*i64::from(s)+i64::from(b)*i64::from(c))>>16);
            let a=k[i];let b=k[i+1];
            k[i]=clip((i64::from(a)*i64::from(c)-i64::from(b)*i64::from(s))>>16);
            k[i+1]=clip((i64::from(a)*i64::from(s)+i64::from(b)*i64::from(c))>>16);
        }
    }
}
fn silu(x:i32)->i32{
    let e=exp_neg(-x.abs());let den=i64::from(ONE+e);
    if x>=0{clip(i64::from(x)*i64::from(ONE)/den)}
    else{clip(i64::from(x)*i64::from(e)/den)}
}
struct Decoder<'a>{m:&'a Model,cache:Region,pos:usize,engine:math::Engine,scratch:Option<Region>,gpu:bool,experts:Option<moe::Experts>}
impl<'a> Decoder<'a>{
    fn new(m:&'a Model,gpu:bool)->R<Self>{
        let s=m.shape;
        let largest=(0..s.tensors()).map(|i|s.len(i)).max().ok_or("empty model")?.max(s.ctx*s.d/s.heads);
        let scratch=if m.dtype==1{Some(Region::new(largest*4)?)}else{None};
        let experts=if cfg!(klr_moe){Some(moe::Experts::load(s,m.dtype)?)}else{None};
        Ok(Self{m,cache:Region::new(2*s.layers*s.ctx*s.d*4)?,pos:0,engine:math::Engine::new(gpu)?,scratch,gpu,experts})
    }
    fn next(&mut self,token:usize)->R<usize>{
        let s=self.m.shape;let p=self.pos;
        if token>=s.vocab||p>=s.ctx{return Err("context exhausted");}
        let mut x=[0;DMAX];let mut norm=[0;DMAX];let mut q=[0;DMAX];let mut k=[0;DMAX];let mut v=[0;DMAX];
        let mut att=[0;DMAX];let mut out=[0;DMAX];let mut gate=[0;HMAX];let mut up=[0;HMAX];let mut scores=[0;CMAX];
        self.m.unpack(0,token*s.d,&mut x[..s.d])?;
        let head=s.d/s.heads;let mut rope=[0;DMAX];self.m.unpack(1,p*head,&mut rope[..head])?;
        let mut norm_weight=[0;DMAX];
        let cache=self.cache.words();let plane=s.ctx*s.d;
        let sqrt_d=isqrt((head as u64)<<32)as i64;
        for l in 0..s.layers{
            let t=2+l*9;let x=&mut x[..s.d];let norm=&mut norm[..s.d];
            self.m.unpack(t,0,&mut norm_weight[..s.d])?;rms(x,&norm_weight[..s.d],norm);
            self.m.linear(t+1,norm,&mut q[..s.d],&mut self.engine,self.scratch.as_mut(),self.gpu)?;
            self.m.linear(t+2,norm,&mut k[..s.d],&mut self.engine,self.scratch.as_mut(),self.gpu)?;
            self.m.linear(t+3,norm,&mut v[..s.d],&mut self.engine,self.scratch.as_mut(),self.gpu)?;
            rotate(&mut q[..s.d],&mut k[..s.d],&rope[..head],head);
            let (keys,values)=cache[l*2*plane..(l+1)*2*plane].split_at_mut(plane);
            keys[p*s.d..(p+1)*s.d].copy_from_slice(&k[..s.d]);
            values[p*s.d..(p+1)*s.d].copy_from_slice(&v[..s.d]);

            for h in 0..s.heads{
                let base=h*head;let end=base+head;
                if self.gpu{
                    let scale=(i64::from(ONE)*i64::from(ONE)/sqrt_d)as i32;
                    self.engine.fused_attention(&q[base..end],keys,values,s.d,base,p+1,&mut att[base..end],scale)?;
                }else{
                    let mut max=i32::MIN;
                    for i in 0..=p{
                        scores[i]=clip(math::dot(&q[base..end],&keys[i*s.d+base..i*s.d+end],self.engine.avx)*i64::from(ONE)/sqrt_d);
                        max=max.max(scores[i]);
                    }
                    let mut sum=0i64;
                    for z in &mut scores[..=p]{*z=exp_neg(z.saturating_sub(max));sum+=i64::from(*z);}
                    if sum==0{return Err("attention normalization");}
                    for j in base..end{
                        let mut acc=0i64;
                        for i in 0..=p{acc+=i64::from(scores[i])*i64::from(values[i*s.d+j]);}
                        att[j]=clip(acc/sum);
                    }
                }
            }
            self.m.linear(t+4,&att[..s.d],&mut out[..s.d],&mut self.engine,self.scratch.as_mut(),self.gpu)?;residual(x,&out[..s.d]);
            self.m.unpack(t+5,0,&mut norm_weight[..s.d])?;rms(x,&norm_weight[..s.d],norm);
            if let Some(experts)=self.experts.as_mut(){
                experts.forward(l,norm,&mut out[..s.d],&mut self.engine,self.gpu)?;
            }else{
                self.m.linear(t+6,norm,&mut gate[..s.h],&mut self.engine,self.scratch.as_mut(),self.gpu)?;
                self.m.linear(t+7,norm,&mut up[..s.h],&mut self.engine,self.scratch.as_mut(),self.gpu)?;
                for i in 0..s.h{gate[i]=qmul(silu(gate[i]),up[i]);}
                self.m.linear(t+8,&gate[..s.h],&mut out[..s.d],&mut self.engine,self.scratch.as_mut(),self.gpu)?;
            }
            residual(x,&out[..s.d]);
        }
        self.m.unpack(s.tensors()-2,0,&mut norm_weight[..s.d])?;
        rms(&x[..s.d],&norm_weight[..s.d],&mut norm[..s.d]);
        let mut logits=[0;VMAX];
        self.m.linear(s.tensors()-1,&norm[..s.d],&mut logits[..s.vocab],&mut self.engine,self.scratch.as_mut(),self.gpu)?;
        let mut best=EOS;let mut best_score=i32::MIN;
        for i in 0..s.vocab{if i==BOS{continue;}if logits[i]>best_score{best=i;best_score=logits[i];}}
        self.pos+=1;Ok(best)
    }
}
fn decimal(mut v:usize,b:&mut[u8;20])->&[u8]{
    let mut i=b.len();loop{i-=1;b[i]=b'0'+(v%10)as u8;v/=10;if v==0{return &b[i..];}}
}
fn number(f:&File,label:&[u8],n:usize)->R<()>{let mut b=[0;20];f.write(label)?;f.write(decimal(n,&mut b))?;f.write(b"\n")}


fn ticks()->usize{syscall(6,0,0,0) as usize}
fn request_path(pid:usize,path:&mut[u8;32])->usize{
    let mut b=[0;20];let digits=decimal(pid,&mut b);
    path[..7].copy_from_slice(b"/tmp/ai");let n=7+digits.len();path[7..n].copy_from_slice(digits);n
}
fn request(pid:usize,buf:&mut[u8;90])->R<usize>{
    let mut path=[0;32];let n=request_path(pid,&mut path);
    loop{
        let fd=syscall(9,path.as_ptr()as u64,n as u64,0);
        if fd == -2{checked(syscall(8,10,0,0))?;continue;}
        let f=File(checked(fd)?);let len=f.read(buf)?;drop(f);
        checked(syscall(17,path.as_ptr()as u64,n as u64,0))?;
        if len<2||len>89||buf[0]>1{return Err("bad AI request");}
        return Ok(len);
    }
}
fn report(pid:usize)->R<File>{
    let mut n=[0;20];let digits=decimal(pid,&mut n);
    let mut path=[0;40];let prefix=b"/tmp/klr";path[..prefix.len()].copy_from_slice(prefix);
    let p=prefix.len()+digits.len();path[prefix.len()..p].copy_from_slice(digits);path[p..p+4].copy_from_slice(b".txt");
    File::open(&path[..p+4],13)
}
fn turn(f:&File,d:&mut Decoder<'_>,input:&[u8],turn_id:usize,load_ticks:usize)->R<()>{
    let m=d.m;let s=m.shape;
    let mut tokens=[0u16;CMAX];let nt=m.tok.encode(input,&mut tokens)?;
    if nt+2>=s.ctx{return Err("BPE prompt exceeds context");}
    let reset=d.pos+nt+3>s.ctx;
    if reset{d.pos=0;}
    f.write(b"NXW2 CRC32 OK\nKLAREN V4 resident session\n")?;
    if let Some(e)=d.experts.as_ref(){f.write(b"MoE manifest CRC32 OK\n")?;number(f,b"experts ",e.expert_count())?;number(f,b"top-k ",e.top_k())?;}
    number(f,b"turn ",turn_id)?;number(f,b"dim ",s.d)?;number(f,b"heads ",s.heads)?;
    number(f,b"packed bytes ",m.weights.bytes)?;
    number(f,b"scratch bytes ",d.scratch.as_ref().map_or(0,|r|r.bytes))?;
    number(f,b"KV bytes ",d.cache.bytes)?;
    let dtype:&[u8]=match m.dtype{1=>b"FP16 weights\n",2=>b"INT8 weights\n",_=>b"INT4 weights\n"};f.write(dtype)?;
    let mode:&[u8]=if d.gpu{if m.dtype==1{b"GPU FP32 + fused attention\n"}else{b"GPU packed GEMV + fused attention\n"}}
        else if m.dtype!=1&&d.engine.avx{b"Packed INT CPU / AVX2 attention\n"}
        else if m.dtype!=1{b"Packed INT CPU / scalar attention\n"}
        else if d.engine.avx{b"FP16 decode / AVX2 CPU\n"}else{b"FP16 decode / scalar CPU\n"};
    f.write(mode)?;
    let context:&[u8]=if turn_id==1{b"Context initialized\n"}else if reset{b"Context reset\n"}else{b"Context retained\n"};
    f.write(context)?;
    number(f,b"BPE prompt tokens ",nt)?;
    let jobs=d.engine.gpu_jobs();let fused=d.engine.fused_jobs();let (uploaded,hits,evicted)=d.engine.residency_stats();let begin=ticks();
    let mut next=d.next(BOS)?;
    for &t in &tokens[..nt]{next=d.next(t as usize)?;}
    let prefill=ticks();
    f.write(b"Generated: ")?;
    let hex=b"0123456789abcdef";let mut generated=0;let mut bytes=0;
    while d.pos+1<s.ctx&&generated<16&&next!=EOS{
        let mut decoded=[0u8;64];let n=m.tok.decode(next,&mut decoded)?;
        if bytes+n>120{break;}
        for &byte in &decoded[..n]{
            if (32..=126).contains(&byte)&&byte!=b'\\'{f.write(&[byte])?;}
            else{f.write(&[b'\\',b'x',hex[(byte>>4)as usize],hex[(byte&15)as usize]])?;}
        }
        bytes+=n;generated+=1;
        next=d.next(next)?;
    }
    let eos=next==EOS;
    // Explicit document boundary, and keep the actual generated token
    // history in the KV cache. No model reload between turns.
    if d.pos<s.ctx{let _=d.next(EOS)?;}
    let finish=ticks();
    f.write(b"\n")?;number(f,b"generated tokens ",generated)?;
    number(f,b"context used ",d.pos)?;
    number(f,b"GPU jobs ",d.engine.gpu_jobs()-jobs)?;
    number(f,b"fused attention jobs ",d.engine.fused_jobs()-fused)?;
    let (u,h,e)=d.engine.residency_stats();
    number(f,b"GPU weight upload bytes ",u-uploaded)?;
    number(f,b"GPU cache hits ",h-hits)?;number(f,b"GPU evictions ",e-evicted)?;
    if let Some(e)=d.experts.as_ref(){
        number(f,b"expert routes total ",e.routed)?;
        number(f,b"expert hits total ",e.hits)?;number(f,b"expert misses total ",e.misses)?;
        number(f,b"expert evictions total ",e.evictions)?;number(f,b"expert disk bytes total ",e.read_bytes)?;
    }
    number(f,b"model load ticks ",load_ticks)?;
    number(f,b"prefill ticks ",prefill.wrapping_sub(begin))?;
    number(f,b"decode ticks ",finish.wrapping_sub(prefill))?;
    f.write(if eos{b"EOS\n"}else{b"bounded stop\n"})?;
    f.write(b"INFERENCE COMPLETE\n")
}
fn session(pid:usize)->R<()>{
    let mut req=[0;90];let mut len=request(pid,&mut req)?;
    let gpu=req[0]==1;let start=ticks();
    let model=Model::load()?;let load_ticks=ticks().wrapping_sub(start);
    let mut d=Decoder::new(&model,gpu)?;let mut turn_id=1usize;
    loop{
        if (req[0]==1)!=gpu{return Err("session backend changed");}
        let f=report(pid)?;
        turn(&f,&mut d,&req[1..len],turn_id,if turn_id==1{load_ticks}else{0})?;
        drop(f);turn_id=turn_id.checked_add(1).ok_or("turn overflow")?;
        len=request(pid,&mut req)?;
    }
}
#[unsafe(no_mangle)]
extern "C" fn klaren_main()->u32{
    let pid=syscall(5,0,0,0);if pid<=0{return 1;}
    match session(pid as usize){Ok(())=>0,Err(e)=>{
        if let Ok(f)=report(pid as usize){let _=f.write(b"ERROR: ");let _=f.write(e.as_bytes());let _=f.write(b"\n");}
        3
    }}
}
#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>)->!{
    unsafe{asm!("int 0x80","ud2",in("rax")2u64,in("rdi")255u64,options(noreturn));}
}
