#![no_std]
#![no_main]
// KLAREN Native Runtime v2: multi-head/RoPE/SwiGLU/BPE, optional GPU linear layers.
#[path="klaren2_math.rs"]
mod math;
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
fn crc32(b:&[u8])->u32{
    let mut c=!0u32;
    for &v in b{c^=u32::from(v);for _ in 0..8{c=(c>>1)^(0xedb88320&0u32.wrapping_sub(c&1));}}
    !c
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
struct Model{shape:Shape,dtype:u16,weights:Region,offsets:[usize;40],tok:Tokenizer}
impl Model{
    fn load()->R<Self>{
        let file=File::open(b"/disk/apps/KLAREN2.NXW",0)?;
        let mut h=[0;32];file.exact(&mut h)?;
        if &h[..8]!=b"NXKLR002"{return Err("bad NXW2 header");}
        let s=Shape{d:u16at(&h,8)as usize,h:u16at(&h,10)as usize,layers:u16at(&h,12)as usize,
            ctx:u16at(&h,14)as usize,vocab:u16at(&h,16)as usize,heads:u32at(&h,28)as usize};
        if !s.valid(){return Err("model shape unsupported");}
        let dtype=u16at(&h,18);let mut total=0;let mut bytes=(s.vocab-BASE_VOCAB)*4;let mut offsets=[0;40];
        for i in 0..s.tensors(){offsets[i]=total;total+=s.len(i);bytes+=4+packed_len(s.len(i),dtype)?;}
        if bytes==0||bytes+32>FILE_MAX||u32at(&h,20)as usize!=bytes{return Err("model payload size");}
        let mut raw=Region::new(bytes)?;let payload=raw.bytes();file.exact(payload)?;
        let mut extra=[0;1];if file.read(&mut extra)?!=0{return Err("trailing model bytes");}
        if crc32(payload)!=u32at(&h,24){return Err("model CRC32 mismatch");}
        let tok=Tokenizer::load(payload,s.vocab-BASE_VOCAB)?;
        let mut weights=Region::new(total*4)?;let dst=weights.words();let mut at=(s.vocab-BASE_VOCAB)*4;
        for i in 0..s.tensors(){
            let n=s.len(i);let scale=u32at(payload,at)as i32;at+=4;
            if dtype==1&&scale!=0||dtype!=1&&(scale<=0||scale>16*ONE){return Err("invalid quantization scale");}
            let len=packed_len(n,dtype)?;let data=&payload[at..at+len];at+=len;
            for j in 0..n{
                let q=match dtype{
                    1=>fp16_q(u16at(data,j*2))?,
                    2=>i32::from(data[j]as i8).checked_mul(scale).ok_or("INT8 overflow")?,
                    3=>{let nib=(data[j/2]>>(4*(j%2)))&15;let signed=if nib>=8{i32::from(nib)-16}else{i32::from(nib)};signed.checked_mul(scale).ok_or("INT4 overflow")?},
                    _=>return Err("unsupported dtype"),
                };
                if !(-16*ONE..=16*ONE).contains(&q){return Err("weight magnitude limit");}
                if i==1&&!(-ONE..=ONE).contains(&q){return Err("RoPE table range");}
                dst[offsets[i]+j]=q;
            }
        }
        Ok(Self{shape:s,dtype,weights,offsets,tok})
    }
    fn tensor(&self,i:usize)->&[i32]{
        let n=self.shape.len(i);
        unsafe{slice::from_raw_parts(self.weights.ptr.cast::<i32>().add(self.offsets[i]),n)}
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
struct Decoder<'a>{m:&'a Model,cache:Region,pos:usize,engine:math::Engine}
impl<'a> Decoder<'a>{
    fn new(m:&'a Model,gpu:bool)->R<Self>{
        let s=m.shape;
        Ok(Self{m,cache:Region::new(2*s.layers*s.ctx*s.d*4)?,pos:0,engine:math::Engine::new(gpu)?})
    }
    fn next(&mut self,token:usize)->R<usize>{
        let s=self.m.shape;let p=self.pos;
        if token>=s.vocab||p>=s.ctx{return Err("context exhausted");}
        let mut x=[0;DMAX];let mut norm=[0;DMAX];let mut q=[0;DMAX];let mut k=[0;DMAX];let mut v=[0;DMAX];
        let mut att=[0;DMAX];let mut out=[0;DMAX];let mut gate=[0;HMAX];let mut up=[0;HMAX];let mut scores=[0;CMAX];
        let emb=self.m.tensor(0);x[..s.d].copy_from_slice(&emb[token*s.d..(token+1)*s.d]);
        let head=s.d/s.heads;let rope=&self.m.tensor(1)[p*head..(p+1)*head];
        let cache=self.cache.words();let plane=s.ctx*s.d;
        let sqrt_d=isqrt((head as u64)<<32)as i64;
        for l in 0..s.layers{
            let t=2+l*9;let x=&mut x[..s.d];let norm=&mut norm[..s.d];
            rms(x,self.m.tensor(t),norm);
            self.engine.linear(self.m.tensor(t+1),norm,&mut q[..s.d])?;
            self.engine.linear(self.m.tensor(t+2),norm,&mut k[..s.d])?;
            self.engine.linear(self.m.tensor(t+3),norm,&mut v[..s.d])?;
            rotate(&mut q[..s.d],&mut k[..s.d],rope,head);
            let (keys,values)=cache[l*2*plane..(l+1)*2*plane].split_at_mut(plane);
            keys[p*s.d..(p+1)*s.d].copy_from_slice(&k[..s.d]);
            values[p*s.d..(p+1)*s.d].copy_from_slice(&v[..s.d]);
            for h in 0..s.heads{
                let base=h*head;let end=base+head;let mut max=i32::MIN;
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
            self.engine.linear(self.m.tensor(t+4),&att[..s.d],&mut out[..s.d])?;residual(x,&out[..s.d]);
            rms(x,self.m.tensor(t+5),norm);
            self.engine.linear(self.m.tensor(t+6),norm,&mut gate[..s.h])?;
            self.engine.linear(self.m.tensor(t+7),norm,&mut up[..s.h])?;
            for i in 0..s.h{gate[i]=qmul(silu(gate[i]),up[i]);}
            self.engine.linear(self.m.tensor(t+8),&gate[..s.h],&mut out[..s.d])?;residual(x,&out[..s.d]);
        }
        rms(&x[..s.d],self.m.tensor(s.tensors()-2),&mut norm[..s.d]);
        let mut logits=[0;VMAX];
        self.engine.linear(self.m.tensor(s.tensors()-1),&norm[..s.d],&mut logits[..s.vocab])?;
        let mut best=EOS;let mut best_score=i32::MIN;
        for i in 0..s.vocab{if i==BOS{continue;}if logits[i]>best_score{best=i;best_score=logits[i];}}
        self.pos+=1;Ok(best)
    }
}
fn decimal(mut v:usize,b:&mut[u8;20])->&[u8]{
    let mut i=b.len();loop{i-=1;b[i]=b'0'+(v%10)as u8;v/=10;if v==0{return &b[i..];}}
}
fn number(f:&File,label:&[u8],n:usize)->R<()>{let mut b=[0;20];f.write(label)?;f.write(decimal(n,&mut b))?;f.write(b"\n")}

fn run(f:&File,pid:usize)->R<()>{
    let mut digits=[0;20];let digits=decimal(pid,&mut digits);
    let mut path=[0;32];path[..7].copy_from_slice(b"/tmp/ai");let n=7+digits.len();path[7..n].copy_from_slice(digits);
    let req=File::open(&path[..n],0)?;
    let mut request=[0;90];let len=req.read(&mut request)?;
    drop(req);
    let _=syscall(17,path.as_ptr()as u64,n as u64,0);
    if len<2||len>89||request[0]>1{return Err("bad AI request");}
    let gpu=request[0]==1;
    let model=Model::load()?;let s=model.shape;
    f.write(b"NXW2 CRC32 OK\nMHA / RoPE / SwiGLU / BPE\n")?;
    number(f,b"dim ",s.d)?;number(f,b"heads ",s.heads)?;number(f,b"layers ",s.layers)?;number(f,b"context ",s.ctx)?;
    number(f,b"vocab ",s.vocab)?;
    let dtype:&[u8]=match model.dtype{1=>b"FP16 weights\n",2=>b"INT8 weights\n",_=>b"INT4 weights\n"};f.write(dtype)?;
    let mut tokens=[0u16;CMAX];let nt=model.tok.encode(&request[1..len],&mut tokens)?;
    if nt+1>=s.ctx{return Err("BPE prompt exceeds context");}
    number(f,b"BPE prompt tokens ",nt)?;
    let mut d=Decoder::new(&model,gpu)?;
        let mode:&[u8]=if gpu{
        if d.engine.avx{b"GPU DP4 / AVX2 attention\n"}else{b"GPU DP4 / scalar attention\n"}
    }else if d.engine.avx{b"CPU AVX2 Q16.16\n"}else{b"CPU scalar Q16.16\n"};
    f.write(mode)?;
    let mut next=d.next(BOS)?;
    for &t in &tokens[..nt]{next=d.next(t as usize)?;}
    f.write(b"Generated: ")?;
    let hex=b"0123456789abcdef";let mut generated=0;let mut bytes=0;
    while d.pos<s.ctx&&generated<16&&next!=EOS{
        let mut decoded=[0u8;64];let n=model.tok.decode(next,&mut decoded)?;
        if bytes+n>160{break;}
        for &byte in &decoded[..n]{
            if (32..=126).contains(&byte)&&byte!=b'\\'{f.write(&[byte])?;}
            else{f.write(&[b'\\',b'x',hex[(byte>>4)as usize],hex[(byte&15)as usize]])?;}
        }
        bytes+=n;generated+=1;
        if generated==16||d.pos+1>=s.ctx{break;}
        next=d.next(next)?;
    }
    f.write(b"\n")?;number(f,b"generated tokens ",generated)?;number(f,b"generated bytes ",bytes)?;
    number(f,b"GPU dot jobs ",d.engine.gpu_jobs())?;
    f.write(if next==EOS{b"EOS\n"}else{b"bounded stop\n"})?;
    f.write(b"INFERENCE COMPLETE\n")
}
#[unsafe(no_mangle)]
extern "C" fn klaren_main()->u32{
    let pid=syscall(5,0,0,0);if pid<=0{return 1;}
    let mut n=[0;20];let digits=decimal(pid as usize,&mut n);
    let mut path=[0;40];let prefix=b"/tmp/klr";path[..prefix.len()].copy_from_slice(prefix);
    let p=prefix.len()+digits.len();path[prefix.len()..p].copy_from_slice(digits);path[p..p+4].copy_from_slice(b".txt");
    let Ok(f)=File::open(&path[..p+4],13)else{return 2;};
    match run(&f,pid as usize){Ok(())=>0,Err(e)=>{let _=f.write(b"\nERROR: ");let _=f.write(e.as_bytes());let _=f.write(b"\n");3}}
}
#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>)->!{
    unsafe{asm!("int 0x80","ud2",in("rax")2u64,in("rdi")255u64,options(noreturn));}
}
