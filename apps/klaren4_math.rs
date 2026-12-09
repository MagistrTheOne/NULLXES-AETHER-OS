//! User-mode tensor math. CPU exact Q16.16 dot products; optional VirGL
//! FP32 DP4 tiles with CPU reduction. No host model inference.
use super::{Region,R,checked,syscall,clip};
use core::arch::{asm,global_asm,x86_64::{__cpuid,__cpuid_count}};
global_asm!(r#"
.text
.global klr_dot_avx2
klr_dot_avx2:
    xor eax,eax
    vpxor ymm4,ymm4,ymm4
    vpxor ymm5,ymm5,ymm5
.Lklr_dot_loop:
    cmp rdx,8
    jb .Lklr_dot_reduce
    vmovdqu ymm0,ymmword ptr [rdi]
    vmovdqu ymm1,ymmword ptr [rsi]
    vpmuldq ymm2,ymm0,ymm1
    vpsrlq ymm0,ymm0,32
    vpsrlq ymm1,ymm1,32
    vpmuldq ymm3,ymm0,ymm1
    vpaddq ymm4,ymm4,ymm2
    vpaddq ymm5,ymm5,ymm3
    add rdi,32
    add rsi,32
    sub rdx,8
    jmp .Lklr_dot_loop
.Lklr_dot_reduce:
    vpaddq ymm4,ymm4,ymm5
    vextracti128 xmm0,ymm4,1
    vpaddq xmm4,xmm4,xmm0
    vmovq rax,xmm4
    vpextrq rcx,xmm4,1
    add rax,rcx
    vzeroupper
.Lklr_dot_tail:
    test rdx,rdx
    jz .Lklr_dot_done
    movsxd r8,dword ptr [rdi]
    movsxd r9,dword ptr [rsi]
    imul r8,r9
    add rax,r8
    add rdi,4
    add rsi,4
    dec rdx
    jmp .Lklr_dot_tail
.Lklr_dot_done:
    ret
"#);
unsafe extern "C"{fn klr_dot_avx2(a:*const i32,b:*const i32,n:usize)->i64;}
#[allow(unused_unsafe)]
pub(crate) fn avx2_available()->bool{
    let max=unsafe{__cpuid(0)}.eax;
    if max<7{return false;}
    let c=unsafe{__cpuid(1)}.ecx;
    if c&((1<<27)|(1<<28))!=((1<<27)|(1<<28)){return false;}
    let lo:u32;let hi:u32;
    unsafe{asm!("xgetbv",in("ecx")0u32,out("eax")lo,out("edx")hi,options(nostack,nomem,preserves_flags));}
    let _=hi;
    lo&6==6&&unsafe{__cpuid_count(7,0)}.ebx&(1<<5)!=0
}
pub(crate) fn dot(a:&[i32],b:&[i32],avx:bool)->i64{
    assert!(a.len()==b.len());
    let sum=if avx{unsafe{klr_dot_avx2(a.as_ptr(),b.as_ptr(),a.len())}}
        else{a.iter().zip(b).map(|(&x,&y)|i64::from(x)*i64::from(y)).sum()};
    sum>>16
}
fn syscall4(n:u64,a:u64,b:u64,c:u64,d:u64)->i64{
    let mut ret=n;
    unsafe{asm!("int 0x80",inout("rax")ret,in("rdi")a,in("rsi")b,in("rdx")c,in("r10")d,options(nostack));}
    ret as i64
}
fn q_bits(v:i32)->u32{
    if v==0{return 0;}
    let a=v.unsigned_abs();let hi=31-a.leading_zeros();
    let mant=if hi<=23{a<<(23-hi)}else{a>>(hi-23)};
    (if v<0{1<<31}else{0})|((hi+111)<<23)|(mant&0x7fffff)
}
fn bits_q(v:u32)->R<i64>{
    let e=((v>>23)&255)as i32;
    if e==255{return Err("nonfinite GPU dot");}
    if e==0{return Ok(0);}
    let shift=e-134;
    let m=i64::from((v&0x7fffff)|0x800000);
    let q=if shift>=0{
        if shift>30{return Err("GPU dot range");}
        m<<shift
    }else if shift < -24{0}else{(m+(1i64<<(-shift-1)))>>(-shift)};
    Ok(if v>>31!=0{-q}else{q})
}
const CAP:usize=65536;
const RECORD:usize=48;
const MAX_RECORDS:usize=CAP/RECORD;
struct Gpu{handle:u64,work:Region,jobs:usize,resident:bool,cache:[CacheEntry;16],clock:u64,uploads:usize,hits:usize,evictions:usize,fused:usize}
impl Gpu{
    fn new()->R<Self>{
        let work=Region::new(CAP)?;
        let handle=checked(syscall(52,CAP as u64,0,0))? as u64;
        Ok(Self{handle,work,jobs:0,resident:false,cache:[CacheEntry::EMPTY;16],clock:0,uploads:0,hits:0,evictions:0,fused:0})
    }
    fn batch(&mut self,records:usize)->R<()>{
        if records==0||records>MAX_RECORDS{return Err("GPU tile bounds");}
        let n=records*RECORD;
        let data=&mut self.work.bytes()[..n];
        for (i,chunk) in data.chunks(4096).enumerate(){
            if checked(syscall4(62,self.handle,(i*4096)as u64,chunk.as_ptr()as u64,chunk.len()as u64))?!=chunk.len(){return Err("GPU stage short");}
        }
        let job=checked(syscall(61,self.handle,records as u64,0))? as u64;
        let mut first=[0u32;4];let mut done=false;
        for _ in 0..6000{
            match syscall(57,job,first.as_mut_ptr()as u64,16){
                16=>{done=true;break;}
                -11=>{checked(syscall(8,1,0,0))?;}
                _=>return Err("GPU job failed"),
            }
        }
        if !done{let _=syscall(58,job,0,0);return Err("GPU job timeout");}
        for (i,chunk) in data.chunks_mut(4096).enumerate(){
            if checked(syscall4(54,self.handle,(i*4096)as u64,chunk.as_mut_ptr()as u64,chunk.len()as u64))?!=chunk.len(){return Err("GPU read short");}
        }
        self.jobs+=1;Ok(())
    }
    fn matmul(&mut self,a:&[i32],b:&[i32],out:&mut[i32],m:usize,k:usize,n:usize,divisor:i64)->R<()>{
        // Row-major A[m,k], B[k,n], C[m,n]. Output tile spans arbitrary
        // rows/columns; each four-term partial dot runs in one workgroup.
        let parts=k.div_ceil(4);let tile=MAX_RECORDS/parts;
        for first in (0..m*n).step_by(tile){
            let count=tile.min(m*n-first);
            {
                let wire=self.work.bytes();
                for i in 0..count{
                    let p=first+i;let row=p/n;let col=p%n;
                    for q in 0..parts{
                        let off=(i*parts+q)*RECORD;
                        for lane in 0..4{
                            let j=q*4+lane;
                            let (x,y)=if j<k{(a[row*k+j],b[j*n+col])}else{(0,0)};
                            wire[off+lane*4..off+lane*4+4].copy_from_slice(&q_bits(x).to_le_bytes());
                            wire[off+16+lane*4..off+20+lane*4].copy_from_slice(&q_bits(y).to_le_bytes());
                        }
                    }
                }
            }
            self.batch(count*parts)?;
            let wire=self.work.bytes();
            for i in 0..count{
                let mut sum=0i64;
                for q in 0..parts{
                    let off=(i*parts+q)*RECORD+32;
                    let bits=u32::from_le_bytes(wire[off..off+4].try_into().unwrap());
                    let got=bits_q(bits)?;
                    // Compare every partial dot against the Q32.32 integer
                    // reference. Conservative FP32 rounding bound; never
                    // return the CPU reference as the GPU result.
                    let p=first+i;let row=p/n;let col=p%n;
                    let mut raw=0i64;let mut absolute=0i64;
                    for lane in 0..4{
                        let j=q*4+lane;
                        if j<k{
                            let v=i64::from(a[row*k+j])*i64::from(b[j*n+col]);
                            raw+=v;absolute+=v.abs();
                        }
                    }
                    if (got-(raw>>16)).abs()>8+(absolute>>34){return Err("GPU dot numeric mismatch");}
                    sum+=got;
                }
                out[first+i]=clip(sum*65536/divisor);
            }
        }
        Ok(())
    }
}
impl Drop for Gpu{fn drop(&mut self){let _=syscall(59,self.handle,0,0);}}
pub(crate) struct Engine{pub avx:bool,gpu:Option<Gpu>}
impl Engine{
    pub(crate) fn new(gpu:bool)->R<Self>{
        Ok(Self{avx:avx2_available(),gpu:if gpu{Some(Gpu::new()?)}else{None}})
    }
    pub(crate) fn gpu_jobs(&self)->usize{self.gpu.as_ref().map_or(0,|g|g.jobs)}
    pub(crate) fn matmul(&mut self,a:&[i32],b:&[i32],out:&mut[i32],m:usize,k:usize,n:usize)->R<()>{
        self.matmul_scaled(a,b,out,m,k,n,65536)
    }
    pub(crate) fn matmul_scaled(&mut self,a:&[i32],b:&[i32],out:&mut[i32],m:usize,k:usize,n:usize,divisor:i64)->R<()>{
        if divisor<=0||m==0||m>512||k==0||k>256||n==0||n>128||a.len()!=m*k||b.len()!=k*n||out.len()!=m*n{return Err("matrix shape");}
        if let Some(g)=self.gpu.as_mut(){return g.matmul(a,b,out,m,k,n,divisor);}
        let mut col=[0i32;256];
        for j in 0..n{
            for i in 0..k{col[i]=b[i*n+j];}
            for i in 0..m{out[i*n+j]=clip(dot(&a[i*k..(i+1)*k],&col[..k],self.avx)*65536/divisor);}
        }
        Ok(())
    }
    pub(crate) fn linear(&mut self,w:&[i32],x:&[i32],out:&mut[i32])->R<()>{
        let rows=out.len();self.matmul(w,x,out,rows,x.len(),1)
    }
}


// The resident cache uses fixed 16 KiB slots in a separate renderer SSBO.
// Keys name immutable matrices (including expert IDs), plus their row tile.
const SLOT_BYTES:usize=16384;
#[derive(Clone,Copy)]
struct CacheEntry{key:usize,first:usize,stamp:u64,valid:bool}
impl CacheEntry{const EMPTY:Self=Self{key:0,first:0,stamp:0,valid:false};}
fn syscall5(n:u64,a:u64,b:u64,c:u64,d:u64,e:u64)->i64{
    let mut ret=n;
    unsafe{asm!("int 0x80",inout("rax")ret,in("rdi")a,in("rsi")b,in("rdx")c,in("r10")d,in("r8")e,options(nostack));}
    ret as i64
}
fn qvalue(data:&[u8],dtype:u16,i:usize)->i32{
    if dtype==2{i32::from(data[i]as i8)}
    else{let v=(data[i/2]>>(4*(i%2)))&15;if v>=8{i32::from(v)-16}else{i32::from(v)}}
}
impl Gpu{
    fn wait_job(&mut self,job:u64)->R<()>{
        let mut first=[0u32;4];
        for _ in 0..6000{
            match syscall(57,job,first.as_mut_ptr()as u64,16){
                16=>{self.jobs+=1;return Ok(());}
                -11=>{checked(syscall(8,1,0,0))?;}
                _=>return Err("GPU job failed"),
            }
        }
        let _=syscall(58,job,0,0);Err("GPU job timeout")
    }
    fn ensure_resident(&mut self)->R<()>{
        if !self.resident{
            if checked(syscall(63,self.handle,0,0))?!=16*SLOT_BYTES{return Err("resident capacity");}
            self.resident=true;
        }
        Ok(())
    }
    fn packed_linear(&mut self,key:usize,data:&[u8],dtype:u16,scale:i32,x:&[i32],out:&mut[i32])->R<()>{
        let k=x.len();let rows=out.len();
        if !matches!(dtype,2|3)||k==0||k>256||rows==0||rows>512||scale<=0||
            data.len()!=(if dtype==2{rows*k}else{(rows*k).div_ceil(2)}){return Err("packed matrix shape");}
        self.ensure_resident()?;
        let stride=k.div_ceil(if dtype==2{4}else{8})*4;
        let tile=SLOT_BYTES/stride;
        for first in (0..rows).step_by(tile){
            let count=tile.min(rows-first);
            self.clock=self.clock.checked_add(1).ok_or("GPU cache age overflow")?;
            let slot=if let Some(i)=self.cache.iter().position(|e|e.valid&&e.key==key&&e.first==first){
                self.hits+=1;i
            }else{
                let i=self.cache.iter().position(|e|!e.valid).unwrap_or_else(||self.cache.iter().enumerate().min_by_key(|(_,e)|e.stamp).unwrap().0);
                if self.cache[i].valid{self.evictions+=1;}
                // Pad each row to a whole u32; preserve signed packed bits.
                let wire=&mut self.work.bytes()[..count*stride];wire.fill(0);
                for r in 0..count{for c in 0..k{
                    let v=qvalue(data,dtype,(first+r)*k+c);
                    if dtype==2{wire[r*stride+c]=v as u8;}
                    else{wire[r*stride+c/2]|=((v as u8)&15)<<(4*(c%2));}
                }}
                self.cache[i].valid=false;
                for (j,chunk) in wire.chunks(4096).enumerate(){
                    if checked(syscall4(64,self.handle,(i*SLOT_BYTES+j*4096)as u64,chunk.as_ptr()as u64,chunk.len()as u64))?!=chunk.len(){return Err("weight upload short");}
                    self.uploads+=chunk.len();
                }
                self.cache[i]=CacheEntry{key,first,stamp:self.clock,valid:true};i
            };
            self.cache[slot].stamp=self.clock;
            {
                let wire=&mut self.work.bytes()[..k*4];
                for (i,&v) in x.iter().enumerate(){wire[i*4..i*4+4].copy_from_slice(&q_bits(v).to_le_bytes());}
                if checked(syscall4(62,self.handle,16,wire.as_ptr()as u64,wire.len()as u64))?!=wire.len(){return Err("activation stage short");}
            }
            let job=checked(syscall5(65,self.handle,(slot*SLOT_BYTES)as u64,count as u64,k as u64,u64::from(dtype)))? as u64;
            self.wait_job(job)?;
            let wire=&mut self.work.bytes()[..count*4];
            if checked(syscall4(54,self.handle,16384,wire.as_mut_ptr()as u64,wire.len()as u64))?!=wire.len(){return Err("GEMV readback short");}
            for r in 0..count{
                let v=bits_q(u32::from_le_bytes(wire[r*4..r*4+4].try_into().unwrap()))?;
                let mut reference=0i64;let mut absolute=0i64;
                for (j,&z) in x.iter().enumerate(){
                    let p=i64::from(qvalue(data,dtype,(first+r)*k+j))*i64::from(z);
                    reference+=p;absolute+=p.abs();
                }
                // FP32 sequential accumulation error bound, plus rounding
                // back to fixed point. Return only GPU-produced values.
                if (v-reference).abs()>4+(absolute*k as i64>>22){return Err("resident GEMV numeric mismatch");}
                out[first+r]=clip((v*i64::from(scale))>>16);
            }
        }
        Ok(())
    }
}
impl Engine{
    pub(crate) fn packed_linear(&mut self,key:usize,data:&[u8],dtype:u16,scale:i32,x:&[i32],out:&mut[i32])->R<()>{
        self.gpu.as_mut().ok_or("GPU unavailable")?.packed_linear(key,data,dtype,scale,x,out)
    }
    pub(crate) fn residency_stats(&self)->(usize,usize,usize){
        self.gpu.as_ref().map_or((0,0,0),|g|(g.uploads,g.hits,g.evictions))
    }
}


fn exp_ref(delta:i32)->u64{
    if delta<=-32*65536{return 0;}
    let mut x=((1i64<<32)+i64::from(delta.min(0)))as u64;
    for _ in 0..16{x=((u128::from(x)*u128::from(x))>>32)as u64;}x
}
impl Gpu{
    fn fused_attention(&mut self,q:&[i32],keys:&[i32],values:&[i32],stride:usize,base:usize,tokens:usize,out:&mut[i32],scale:i32)->R<()>{
        let h=q.len();
        if h==0||h>128||tokens==0||tokens>256||out.len()!=h||base+h>stride||
            keys.len()<tokens*stride||values.len()<tokens*stride||scale<=0||scale>65536{return Err("fused attention shape");}
        let output=16+4*h*(1+2*tokens);
        if output+4*h>CAP{return Err("fused attention tile capacity");}
        {
            let wire=&mut self.work.bytes()[..output-16];
            let mut at=0;
            for &v in q{wire[at..at+4].copy_from_slice(&q_bits(v).to_le_bytes());at+=4;}
            for src in [keys,values]{
                for i in 0..tokens{for &v in &src[i*stride+base..i*stride+base+h]{
                    wire[at..at+4].copy_from_slice(&q_bits(v).to_le_bytes());at+=4;
                }}
            }
            for (i,chunk) in wire.chunks(4096).enumerate(){
                if checked(syscall4(62,self.handle,(16+i*4096)as u64,chunk.as_ptr()as u64,chunk.len()as u64))?!=chunk.len(){return Err("attention stage short");}
            }
        }
        let job=checked(syscall4(66,self.handle,h as u64,tokens as u64,u64::from(q_bits(scale))))? as u64;
        self.wait_job(job)?;
        let wire=&mut self.work.bytes()[..h*4];
        if checked(syscall4(54,self.handle,output as u64,wire.as_mut_ptr()as u64,wire.len()as u64))?!=wire.len(){return Err("attention readback short");}
        // Reference uses high-precision integer max-subtracted exponential.
        // GPU uses online FP32 softmax; allow documented conservative error.
        let mut scores=[0i32;256];let mut weights=[0u64;256];let mut max=i32::MIN;
        for i in 0..tokens{
            scores[i]=clip((dot(q,&keys[i*stride+base..i*stride+base+h],false)*i64::from(scale))>>16);
            max=max.max(scores[i]);
        }
        let mut sum=0u64;
        for i in 0..tokens{weights[i]=exp_ref(scores[i].saturating_sub(max));sum+=weights[i];}
        if sum==0{return Err("attention reference zero");}
        for j in 0..h{
            let got=bits_q(u32::from_le_bytes(wire[j*4..j*4+4].try_into().unwrap()))?;
            let mut acc=0i128;let mut maxabs=0i64;
            for i in 0..tokens{
                let v=i64::from(values[i*stride+base+j]);maxabs=maxabs.max(v.abs());
                acc+=i128::from(v)*i128::from(weights[i]);
            }
            let want=(acc/i128::from(sum))as i64;
            let tolerance=if tokens==1{2}else{256+maxabs/128};
            if (got-want).abs()>tolerance{return Err("fused attention numeric mismatch");}
            out[j]=clip(got);
        }
        self.fused+=1;Ok(())
    }
}
impl Engine{
    pub(crate) fn fused_attention(&mut self,q:&[i32],keys:&[i32],values:&[i32],stride:usize,base:usize,tokens:usize,out:&mut[i32],scale:i32)->R<()>{
        self.gpu.as_mut().ok_or("GPU unavailable")?.fused_attention(q,keys,values,stride,base,tokens,out,scale)
    }
    pub(crate) fn fused_jobs(&self)->usize{self.gpu.as_ref().map_or(0,|g|g.fused)}
}
