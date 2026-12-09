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
struct Gpu{handle:u64,work:Region,jobs:usize}
impl Gpu{
    fn new()->R<Self>{
        let work=Region::new(CAP)?;
        let handle=checked(syscall(52,CAP as u64,0,0))? as u64;
        Ok(Self{handle,work,jobs:0})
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
