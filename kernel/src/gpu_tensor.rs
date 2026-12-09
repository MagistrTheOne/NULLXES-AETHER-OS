//! Persistent renderer-owned SSBOs and deferred, PID-owned compute jobs.
//! Submission is asynchronous to callers; BSP idle executes one bounded job
//! synchronously through the existing fenced controlq. No AP or user VA DMA.
use super::*;
use crate::{scheduler,usercopy};
#[path="gpu_resident.rs"]
mod resident;
pub(super) use resident::{weight_ptr,WEIGHT_BYTES};
const SLOTS:usize=scheduler::MAX;
const CAP:usize=16*PAGE;
const IO_CHUNK:usize=PAGE;
pub(super) const BACKING_BYTES:usize=SLOTS*CAP;
#[repr(C,align(4096))]
struct TensorBacking([u8;BACKING_BYTES]);
static mut TENSOR_BACKING:TensorBacking=TensorBacking([0;BACKING_BYTES]);
pub(super) fn backing_ptr()->*mut u8{unsafe{ptr::addr_of_mut!(TENSOR_BACKING.0).cast::<u8>()}}
fn page(slot:usize)->*mut u8{unsafe{backing_ptr().add(slot*CAP)}}
const RECORD:usize=48;
const QUEUED:u8=1;
const RUNNING:u8=2;
const DONE:u8=3;
const FAILED_JOB:u8=4;
const I_MAT:u32=1;
const F_MAT:u32=2;
const F_ADD:u32=3;
const F_MUL:u32=4;
const F_BATCH_ADD:u32=5;
const F_BATCH_DOT:u32=6;
const POISON:u32=0x7fc0dead;
const PREFIX:&str="COMP\nPROPERTY CS_FIXED_BLOCK_WIDTH 1\nPROPERTY CS_FIXED_BLOCK_HEIGHT 1\nPROPERTY CS_FIXED_BLOCK_DEPTH 1\nDCL BUFFER[0]\nDCL TEMP[0..3]\nIMM[0] UINT32 {0, 16, 32, 0}\nLOAD TEMP[0], BUFFER[0], IMM[0].xxxx\nLOAD TEMP[1], BUFFER[0], IMM[0].yyyy\n";
const SUFFIX:&str="STORE BUFFER[0].xyzw, IMM[0].zzzz, TEMP[2]\nEND\n\0";
const IMAT:&str="UMUL TEMP[2], TEMP[0].xxzz, TEMP[1].xyxy\nUMUL TEMP[3], TEMP[0].yyww, TEMP[1].zwzw\nUADD TEMP[2], TEMP[2], TEMP[3]\n";
const FMAT:&str="MUL TEMP[2], TEMP[0].xxzz, TEMP[1].xyxy\nMUL TEMP[3], TEMP[0].yyww, TEMP[1].zwzw\nADD TEMP[2], TEMP[2], TEMP[3]\n";
const FADD:&str="ADD TEMP[2], TEMP[0], TEMP[1]\n";
const FMUL:&str="MUL TEMP[2], TEMP[0], TEMP[1]\n";

#[derive(Clone,Copy)]
struct Job{handle:u64,op:u32,records:usize,state:u8,error:i64,result:[u32;4],exact:bool}
impl Job{const EMPTY:Self=Self{handle:0,op:0,records:0,state:0,error:0,result:[0;4],exact:false};}
#[derive(Clone,Copy)]
struct Buffer{handle:u64,pid:u64,bytes:usize,max_grid:u32,shaders:u8,usable:bool,job:Job}
impl Buffer{const EMPTY:Self=Self{handle:0,pid:0,bytes:0,max_grid:0,shaders:0,usable:false,job:Job::EMPTY};}
pub(super) struct Engine{pa:u64,weight_pa:u64,resident:[resident::Resident;SLOTS],buffers:[Buffer;SLOTS],cursor:usize,completed:u64}
impl Engine{
    pub(super) const fn new(pa:u64,weight_pa:u64)->Self{Self{pa,weight_pa,resident:[resident::Resident::EMPTY;SLOTS],buffers:[Buffer::EMPTY;SLOTS],cursor:0,completed:0}}
}
fn res(slot:usize)->u32{0x2000+slot as u32}
fn ctx(slot:usize)->u32{0x2000+slot as u32}
fn shader(op:u32)->u32{0x10+op}
fn valid_op(op:u64)->bool{matches!(op,1..=4)}
fn finite(v:u32)->bool{v&0x7f800000!=0x7f800000}
/// Exact conversion for the bounded integer reference subset. No kernel FP.
fn fp_bits(v:i64)->u32{
    if v==0{return 0;}
    let n=v.unsigned_abs();
    debug_assert!(n<=1<<24);
    let hi=63-n.leading_zeros();
    let fraction=if hi<=23{n<<(23-hi)}else{n>>(hi-23)};
    (if v<0{1<<31}else{0})|((127+hi)<<23)|(fraction as u32&0x7fffff)
}
fn fp_small(v:u32)->Option<i64>{
    if v&0x7fffffff==0{return Some(0);}
    let e=((v>>23)&255)as i32-127;
    if !(0..=11).contains(&e){return None;}
    let m=(v&0x7fffff)|0x800000;
    let shift=23-e;
    if m&((1u32<<shift)-1)!=0{return None;}
    let n=i64::from(m>>shift);
    if n>2048{return None;}
    Some(if v>>31!=0{-n}else{n})
}
fn fp_equal(a:u32,b:u32)->bool{a==b||(a&0x7fffffff==0&&b&0x7fffffff==0)}
fn reference(op:u32,a:[u32;8])->Option<[u32;4]>{
    if op==I_MAT{
        return Some(core::array::from_fn(|i|{
            let r=i/2;let c=i%2;
            a[r*2].wrapping_mul(a[4+c]).wrapping_add(a[r*2+1].wrapping_mul(a[6+c]))
        }));
    }
    let mut x=[0i64;8];for i in 0..8{x[i]=fp_small(a[i])?;}
    Some(core::array::from_fn(|i|{
        let v=match op{
            F_BATCH_DOT=>(0..4).map(|j|x[j]*x[j+4]).sum::<i64>(),
            F_MAT=>{let r=i/2;let c=i%2;x[r*2]*x[4+c]+x[r*2+1]*x[6+c]},
            F_ADD=>x[i]+x[i+4],
            F_MUL=>x[i]*x[i+4],
            _=>unreachable!(),
        };fp_bits(v)
    }))
}
pub(crate) fn shell_fp(word:&str)->Result<u32,i64>{
    if let Some(hex)=word.strip_prefix("0x"){
        let v=u32::from_str_radix(hex,16).map_err(|_|-22i64)?;
        if !finite(v){return Err(-22);}Ok(v)
    }else{
        let v=word.parse::<i64>().map_err(|_|-22i64)?;
        if !(-2048..=2048).contains(&v){return Err(-22);}Ok(fp_bits(v))
    }
}
pub(crate) fn shell_fp_integer(v:u32)->Option<i64>{
    if v&0x7fffffff==0{return Some(0);}
    let e=((v>>23)&255)as i32-127;
    if !(0..=30).contains(&e){return None;}
    let m=u64::from((v&0x7fffff)|0x800000);
    let n=if e>=23{m<<(e-23)}else{
        let shift=23-e;if m&((1u64<<shift)-1)!=0{return None;}m>>shift
    };
    Some(if v>>31!=0{-(n as i64)}else{n as i64})
}

impl Gpu{
    fn tensor_handle(&mut self)->Result<u64,i64>{
        if self.next>=i64::MAX as u64{return Err(-75);}
        let h=self.next;self.next+=1;Ok(h)
    }
    fn tensor_owned(&self,slot:usize,pid:u64,handle:u64)->Result<Buffer,i64>{
        let b=self.tensor.buffers[slot];
        if b.handle==0||b.handle!=handle||b.pid!=pid{return Err(-9);}Ok(b)
    }
    fn tensor_job_owned(&self,slot:usize,pid:u64,handle:u64)->Result<Job,i64>{
        let b=self.tensor.buffers[slot];
        if b.handle==0||b.pid!=pid||b.job.handle==0||b.job.handle!=handle{return Err(-9);}Ok(b.job)
    }
    fn tensor_transfer(&mut self,slot:usize,to_host:bool,bytes:usize)->Result<(),i64>{
        let mut b=[0;48];
        put32(&mut b,12,bytes as u32);put32(&mut b,16,1);put32(&mut b,20,1);
        put32(&mut b,32,res(slot));put32(&mut b,40,bytes as u32);put32(&mut b,44,bytes as u32);
        fence(Ordering::SeqCst);
        self.exchange(if to_host{0x0205}else{0x0206},ctx(slot),&b,OK_NODATA,24).map_err(|_|-5i64)?;
        fence(Ordering::SeqCst);Ok(())
    }
    fn tensor_create(&mut self,slot:usize,pid:u64,bytes:u64)->Result<u64,i64>{
        if !self.online{return Err(-19);}
        if bytes<RECORD as u64||bytes>CAP as u64||bytes%4!=0{return Err(-22);}
        if self.tensor.buffers[slot].handle!=0{return Err(-16);}
        let caps=self.renderer_caps()?;
        if !caps.compute{return Err(-95);}
        let capset=if self.negotiated&CONTEXT_INIT!=0{2}
            else if self.sets[..self.known].iter().all(|c|matches!(c.id,1|2)){0}else{return Err(-95);};
        let h=self.tensor_handle()?;
        let name=b"AETHER-TENSOR";
        let mut context=[0u8;72];put32(&mut context,0,name.len()as u32);put32(&mut context,4,capset);
        context[8..8+name.len()].copy_from_slice(name);
        let mut resource=[0;48];
        for (i,v) in [res(slot),0,FORMAT_R8,SHADER_BUFFER,bytes as u32,1,1,1,0,0,0,0].into_iter().enumerate(){put32(&mut resource,4*i,v);}
        let mut attach=[0;24];put32(&mut attach,0,res(slot));put32(&mut attach,4,1);
        attach[8..16].copy_from_slice(&(self.tensor.pa+(slot*CAP)as u64).to_le_bytes());put32(&mut attach,16,bytes as u32);
        let mut ctxres=[0;8];put32(&mut ctxres,0,res(slot));
        unsafe{ptr::write_bytes(page(slot),0,CAP);}
        // Any partial creation failure quarantines the device, including
        // this reserved DMA span, rather than reusing uncertain ownership.
        let created=(||->Result<(),&'static str>{
            self.exchange(0x0200,ctx(slot),&context,OK_NODATA,24)?;
            self.exchange(0x0204,ctx(slot),&resource,OK_NODATA,24)?;
            self.command(0x0106,&attach,OK_NODATA)?;
            self.exchange(0x0202,ctx(slot),&ctxres,OK_NODATA,24)?;
            Ok(())
        })();
        if created.is_err(){self.quarantine();return Err(-5);}
        if self.tensor_transfer(slot,true,bytes as usize).is_err(){self.quarantine();return Err(-5);}
        self.tensor.buffers[slot]=Buffer{handle:h,pid,bytes:bytes as usize,max_grid:caps.grid[0],shaders:0,usable:true,job:Job::EMPTY};
        debug::write(b"AETHER GPU PERSISTENT TENSOR BUFFER CREATED\n");Ok(h)
    }
    fn tensor_close(&mut self,slot:usize)->Result<u64,i64>{
        if self.tensor.buffers[slot].handle==0{return Err(-9);}
        if self.resident_release(slot).is_err(){self.quarantine();self.tensor.resident[slot]=resident::Resident::EMPTY;self.tensor.buffers[slot]=Buffer::EMPTY;return Err(-5);}
        if self.online{
            let mut r=[0;8];put32(&mut r,0,res(slot));
            let closed=(||->Result<(),&'static str>{
                self.exchange(0x0201,ctx(slot),&[],OK_NODATA,24)?;
                self.command(0x0107,&r,OK_NODATA)?;
                self.command(0x0102,&r,OK_NODATA)?;
                Ok(())
            })();
            if closed.is_err(){self.quarantine();self.tensor.buffers[slot]=Buffer::EMPTY;return Err(-5);}
            unsafe{ptr::write_bytes(page(slot),0,CAP);}
            debug::write(b"AETHER GPU PERSISTENT TENSOR BUFFER RELEASED\n");
        }
        // On failed transport do not touch/reuse device-owned backing.
        self.tensor.buffers[slot]=Buffer::EMPTY;Ok(0)
    }
    pub(super) fn tensor_release(&mut self,slot:usize,pid:u64){
        if self.tensor.buffers[slot].handle!=0&&self.tensor.buffers[slot].pid==pid{let _=self.tensor_close(slot);}
    }
    fn tensor_idle(&self,slot:usize)->Result<(),i64>{
        let b=self.tensor.buffers[slot];
        if !self.online{return Err(-19);}
        if !b.usable{return Err(-5);}
        if b.job.state!=0{return Err(-16);}Ok(())
    }
    fn tensor_upload(&mut self,slot:usize,off:usize,data:&[u8])->Result<u64,i64>{
        self.tensor_idle(slot)?;
        let bytes=self.tensor.buffers[slot].bytes;
        if data.is_empty()||off.checked_add(data.len()).is_none_or(|end|end>bytes){return Err(-22);}
        unsafe{ptr::copy_nonoverlapping(data.as_ptr(),page(slot).add(off),data.len());}
        if self.tensor_transfer(slot,true,bytes).is_err(){self.quarantine();return Err(-5);}
        Ok(data.len()as u64)
    }
    fn tensor_submit(&mut self,slot:usize,op:u64)->Result<u64,i64>{
        self.tensor_idle(slot)?;
        if !valid_op(op){return Err(-22);}
        if op!=u64::from(I_MAT)&&(0..8).any(|i|!finite(read32(page(slot),i*4))){return Err(-22);}
        let h=self.tensor_handle()?;
        self.tensor.buffers[slot].job=Job{handle:h,op:op as u32,records:1,state:QUEUED,..Job::EMPTY};
        debug::write(b"AETHER GPU TENSOR JOB QUEUED\n");Ok(h)
    }
    fn tensor_send(&mut self,slot:usize,e:&Encoder)->Result<(),i64>{
        if e.len==0||e.len%4!=0{return Err(-22);}
        let mut body=[0;2056];put32(&mut body,0,e.len as u32);
        body[8..8+e.len].copy_from_slice(&e.bytes[..e.len]);
        self.exchange(0x0207,ctx(slot),&body[..8+e.len],OK_NODATA,24).map_err(|_|-5i64)?;
        Ok(())
    }
    fn tensor_execute(&mut self,slot:usize,op:u32)->Result<([u32;4],bool),i64>{
        if !self.online{return Err(-19);}
        let b=self.tensor.buffers[slot];
        let input=core::array::from_fn(|i|read32(page(slot),i*4));
        let expected=reference(op,input);
        let mut poisoned=[POISON;4];
        if let Some(v)=expected{for i in 0..4{poisoned[i]=!v[i];}}
        // Separate shader creation submission keeps each command within the
        // reserved 488-byte request body; cache by op within this context.
        let bit=1u8<<op;
        if b.shaders&bit==0{
            let middle=match op{I_MAT=>IMAT,F_MAT=>FMAT,F_ADD=>FADD,F_MUL=>FMUL,_=>return Err(-22)};
            let mut text=[0u8;456];let mut len=0;
            for part in [PREFIX,middle,SUFFIX]{
                if len+part.len()>text.len(){return Err(-90);}
                text[len..len+part.len()].copy_from_slice(part.as_bytes());len+=part.len();
            }
            let mut e=Encoder::new();e.shader_handle(shader(op),&text[..len])?;
            self.tensor_send(slot,&e)?;
            self.tensor.buffers[slot].shaders|=bit;
            debug::write(b"AETHER GPU TENSOR SHADER CACHED\n");
        }
        let mut e=Encoder::new();
        e.cmd(31,0,&[shader(op),COMPUTE_STAGE])?;
        e.cmd(34,0,&[COMPUTE_STAGE,0,0,RECORD as u32,res(slot)])?;
        e.cmd(37,0,&[1,1,1,1,1,1,0,0])?;
        e.cmd(36,0,&[0xfff])?;
        for i in 0..4{write32(page(slot),32+i*4,poisoned[i]);}
        self.tensor_transfer(slot,true,b.bytes)?;
        self.tensor_send(slot,&e)?;
        // Poison only the guest result lanes after submission. Input also
        // undergoes readback, not a CPU-computed result copy.
        for i in 0..4{write32(page(slot),32+i*4,poisoned[i]);}
        self.tensor_transfer(slot,false,b.bytes)?;
        let out=core::array::from_fn(|i|read32(page(slot),32+i*4));
        let input_ok=(0..8).all(|i|read32(page(slot),i*4)==input[i]);
        let verified=if let Some(v)=expected{
            if op==I_MAT{out==v}else{(0..4).all(|i|fp_equal(out[i],v[i]))}
        }else{(0..4).all(|i|finite(out[i])&&out[i]!=poisoned[i])};
        if !input_ok||!verified{
            debug::write(b"AETHER GPU TENSOR READBACK MISMATCH\n");return Err(-5);
        }
        self.compute_verified=true;
        debug::write(match op{
            I_MAT=>b"AETHER GPU UINT32 MATMUL2 READBACK PASS\n",
            F_MAT=>b"AETHER GPU FP32 MATMUL2 READBACK PASS\n",
            F_ADD=>b"AETHER GPU FP32 ADD4 READBACK PASS\n",
            _=>b"AETHER GPU FP32 MUL4 READBACK PASS\n",
        });
        if expected.is_some(){debug::write(b"AETHER GPU TENSOR EXACT REFERENCE PASS\n");}
        Ok((out,expected.is_some()))
    }
    fn tensor_poll_one(&mut self){
        for off in 0..SLOTS{
            let i=(self.tensor.cursor+off)%SLOTS;
            let j=self.tensor.buffers[i].job;
            if j.state!=QUEUED{continue;}
            self.tensor.cursor=(i+1)%SLOTS;
            self.tensor.buffers[i].job.state=RUNNING;
            let result=if j.op==resident::ATTN{self.attention_execute(i)}else if matches!(j.op,resident::Q8|resident::Q4){self.resident_execute(i,j.op)}else if matches!(j.op,F_BATCH_ADD|F_BATCH_DOT){self.tensor_execute_batch(i,j.records,j.op)}else{self.tensor_execute(i,j.op)};
            let b=&mut self.tensor.buffers[i];
            match result{
                Ok((v,exact))=>{
                    b.job.result=v;b.job.exact=exact;b.job.state=DONE;
                    self.tensor.completed=self.tensor.completed.saturating_add(1);
                    debug::write(b"AETHER GPU TENSOR JOB COMPLETED\n");
                }
                Err(e)=>{
                    b.usable=false;b.job.error=e;b.job.state=FAILED_JOB;
                    debug::write(b"AETHER GPU TENSOR JOB FAILED\n");
                }
            }
            break;
        }
    }
}
pub(crate) fn tensor_pending()->bool{
    let _g=IrqGuard::new();
    (unsafe{&*GPU.0.get()}).as_ref().is_some_and(|g|g.tensor.buffers.iter().any(|b|b.job.state==QUEUED))
}
pub(crate) fn tensor_poll(){
    let _g=IrqGuard::new();
    if let Some(g)=(unsafe{&mut*GPU.0.get()}).as_mut(){g.tensor_poll_one();}
}
pub(crate) fn tensor_dispatch(slot:usize,op:u64,a:[u64;6])->u64{
    let _g=IrqGuard::new();
    if slot==0||slot>=SLOTS{return (-13i64)as u64;}
    let pid=scheduler::user_pid(slot);
    if pid==0{return (-13i64)as u64;}
    let result=(||->Result<u64,i64>{
        let g=(unsafe{&mut*GPU.0.get()}).as_mut().ok_or(-19i64)?;
        match op{
            52=>g.tensor_create(slot,pid,a[0]),
            53|54|62=>{
                let b=g.tensor_owned(slot,pid,a[0])?;
                g.tensor_idle(slot)?;
                if a[3]==0||a[3]>IO_CHUNK as u64||a[1].checked_add(a[3]).is_none_or(|end|end>b.bytes as u64){return Err(-22);}
                let off=a[1]as usize;let n=a[3]as usize;
                if op==53||op==62{
                    let mut data=[0u8;IO_CHUNK];if !usercopy::read(a[2],&mut data[..n]){return Err(-14);}
                    if op==53{g.tensor_upload(slot,off,&data[..n])}else{
                        unsafe{ptr::copy_nonoverlapping(data.as_ptr(),page(slot).add(off),n);}
                        Ok(n as u64)
                    }
                }else{
                    // Backing is coherent after the last fenced upload/readback.
                    let mut data=[0u8;IO_CHUNK];
                    for (i,v) in data[..n].iter_mut().enumerate(){*v=unsafe{ptr::read_volatile(page(slot).add(off+i))};}
                    if !usercopy::write(a[2],&data[..n]){return Err(-14);}Ok(n as u64)
                }
            }
            55=>{g.tensor_owned(slot,pid,a[0])?;g.tensor_submit(slot,a[1])}
            56=>Ok(u64::from(g.tensor_job_owned(slot,pid,a[0])?.state)),
            57=>{
                let j=g.tensor_job_owned(slot,pid,a[0])?;
                if j.state==FAILED_JOB{g.tensor.buffers[slot].job=Job::EMPTY;return Err(j.error);}
                if j.state!=DONE{return Err(-11);}
                if a[2]<16{return Err(-90);}
                let mut wire=[0u8;16];for (i,v) in j.result.into_iter().enumerate(){put32(&mut wire,i*4,v);}
                if !usercopy::write(a[1],&wire){return Err(-14);}
                g.tensor.buffers[slot].job=Job::EMPTY;Ok(16)
            }
            58=>{
                let j=g.tensor_job_owned(slot,pid,a[0])?;
                if j.state==RUNNING{return Err(-16);}
                g.tensor.buffers[slot].job=Job::EMPTY;Ok(0)
            }
            60|61=>{g.tensor_owned(slot,pid,a[0])?;g.tensor_batch_submit(slot,a[1],if op==60{F_BATCH_ADD}else{F_BATCH_DOT})}
            63=>{g.tensor_owned(slot,pid,a[0])?;g.resident_open(slot)}
            64=>{g.tensor_owned(slot,pid,a[0])?;g.resident_write(slot,a[1],a[2],a[3])}
            65=>{g.tensor_owned(slot,pid,a[0])?;g.resident_submit(slot,a[1],a[2],a[3],a[4],1)}
            67=>{g.tensor_owned(slot,pid,a[0])?;g.resident_submit(slot,a[1],a[2],a[3],a[4],a[5])}
            66=>{g.tensor_owned(slot,pid,a[0])?;g.attention_submit(slot,a[1],a[2],a[3])}
            59=>{
                let b=g.tensor_owned(slot,pid,a[0])?;
                if b.job.state==QUEUED||b.job.state==RUNNING{return Err(-16);}
                g.tensor_close(slot)
            }
            _=>Err(-38),
        }
    })();
    result.unwrap_or_else(|e|e as u64)
}
pub(crate) fn shell_buffer(open:bool)->Result<u64,i64>{
    let _g=IrqGuard::new();
    let g=(unsafe{&mut*GPU.0.get()}).as_mut().ok_or(-19i64)?;
    if open{g.tensor_create(0,0,CAP as u64)}
    else{if matches!(g.tensor.buffers[0].job.state,QUEUED|RUNNING){return Err(-16);}g.tensor_close(0)}
}
pub(crate) fn shell_submit(op:u32,words:[u32;8])->Result<u64,i64>{
    let _g=IrqGuard::new();
    let g=(unsafe{&mut*GPU.0.get()}).as_mut().ok_or(-19i64)?;
    if g.tensor.buffers[0].handle==0{return Err(-9);}
    if !valid_op(u64::from(op))||(op!=I_MAT&&words.iter().any(|&v|!finite(v))){return Err(-22);}
    let mut wire=[0u8;32];for (i,v) in words.into_iter().enumerate(){put32(&mut wire,i*4,v);}
    g.tensor_upload(0,0,&wire)?;
    g.tensor_submit(0,u64::from(op))
}
pub(crate) struct ShellJob{pub handle:u64,pub op:u32,pub records:usize,pub words:[u32;4],pub exact:bool}
pub(crate) fn shell_job()->Result<Option<ShellJob>,i64>{
    let _g=IrqGuard::new();
    let g=(unsafe{&mut*GPU.0.get()}).as_mut().ok_or(-19i64)?;
    let j=g.tensor.buffers[0].job;
    match j.state{
        0=>Ok(None),
        DONE=>{g.tensor.buffers[0].job=Job::EMPTY;Ok(Some(ShellJob{handle:j.handle,op:j.op,records:j.records,words:j.result,exact:j.exact}))}
        FAILED_JOB=>{g.tensor.buffers[0].job=Job::EMPTY;Err(j.error)}
        _=>Err(-11),
    }
}
pub(crate) fn shell_cancel()->Result<(),i64>{
    let _g=IrqGuard::new();
    let g=(unsafe{&mut*GPU.0.get()}).as_mut().ok_or(-19i64)?;
    if g.tensor.buffers[0].job.state==RUNNING{return Err(-16);}
    g.tensor.buffers[0].job=Job::EMPTY;Ok(())
}
pub(crate) fn shell_tensor_status()->(usize,usize,u64,u64,u8){
    let _g=IrqGuard::new();
    let Some(g)=(unsafe{&*GPU.0.get()}).as_ref()else{return (0,0,0,0,0);};
    let count=g.tensor.buffers.iter().filter(|b|b.handle!=0).count();
    let queued=g.tensor.buffers.iter().filter(|b|b.job.state==QUEUED).count();
    (count,queued,g.tensor.completed,g.tensor.buffers[0].handle,g.tensor.buffers[0].shaders)
}


// Each workgroup operates on one independent 48-byte A/B/C record.
// BLOCK_ID is the workgroup index; no unbounded shader loop or user code.
const BATCH_SHADER:&[u8]=b"COMP\n\
PROPERTY CS_FIXED_BLOCK_WIDTH 1\n\
PROPERTY CS_FIXED_BLOCK_HEIGHT 1\n\
PROPERTY CS_FIXED_BLOCK_DEPTH 1\n\
DCL BUFFER[0]\n\
DCL SV[0], BLOCK_ID\n\
DCL TEMP[0..3]\n\
IMM[0] UINT32 {48,16,32,0}\n\
UMUL TEMP[0], SV[0].xxxx, IMM[0].xxxx\n\
UADD TEMP[1], TEMP[0], IMM[0].yyyy\n\
LOAD TEMP[2], BUFFER[0], TEMP[0].xxxx\n\
LOAD TEMP[3], BUFFER[0], TEMP[1].xxxx\n\
ADD TEMP[2], TEMP[2], TEMP[3]\n\
UADD TEMP[0], TEMP[0], IMM[0].zzzz\n\
STORE BUFFER[0].xyzw, TEMP[0].xxxx, TEMP[2]\n\
END\n\0";
fn batch_input(slot:usize,record:usize)->[u32;8]{core::array::from_fn(|i|read32(page(slot),record*RECORD+i*4))}
fn batch_hash(slot:usize,n:usize)->u64{
    let mut h=0xcbf29ce484222325u64;
    for i in 0..n{for v in batch_input(slot,i){h=(h^u64::from(v)).wrapping_mul(0x100000001b3);}}h
}
impl Gpu{
    fn batch_bounds(&mut self,slot:usize,n:u64)->Result<usize,i64>{
        self.tensor_idle(slot)?;
        if n==0||n>self.tensor.buffers[slot].bytes as u64/RECORD as u64{return Err(-22);}
        // Capabilities are immutable for this live device/context.
        if n>u64::from(self.tensor.buffers[slot].max_grid){return Err(-95);}
        Ok(n as usize)
    }
    fn tensor_batch_submit(&mut self,slot:usize,n:u64,op:u32)->Result<u64,i64>{
        let n=self.batch_bounds(slot,n)?;
        if (0..n).any(|i|batch_input(slot,i).iter().any(|&v|!finite(v))){return Err(-22);}
        let h=self.tensor_handle()?;
        self.tensor.buffers[slot].job=Job{handle:h,op,records:n,state:QUEUED,..Job::EMPTY};
        debug::write(b"AETHER GPU BATCH JOB QUEUED\n");
        debug::write(b"AETHER GPU TENSOR JOB QUEUED\n");Ok(h)
    }
    fn tensor_execute_batch(&mut self,slot:usize,n:usize,op:u32)->Result<([u32;4],bool),i64>{
        if !self.online{return Err(-19);}
        let b=self.tensor.buffers[slot];
        if n==0||n>b.bytes/RECORD{return Err(-22);}
        let bit=1u8<<op;
        if b.shaders&bit==0{
            let mut e=Encoder::new();
            // DP4 has the same wire length as ADD. Fixed code only.
            let mut source=[0u8;BATCH_SHADER.len()];source.copy_from_slice(BATCH_SHADER);
            if op==F_BATCH_DOT{
                let i=source.windows(5).position(|w|w==b"\nADD ").map(|i|i+1).ok_or(-22i64)?;
                source[i..i+3].copy_from_slice(b"DP4");
            }
            e.shader_handle(shader(op),&source)?;
            self.tensor_send(slot,&e)?;
            self.tensor.buffers[slot].shaders|=bit;
            debug::write(b"AETHER GPU TENSOR SHADER CACHED\n");
        }
        let hash=batch_hash(slot,n);
        for i in 0..n{
            let want=reference(if op==F_BATCH_DOT{F_BATCH_DOT}else{F_ADD},batch_input(slot,i));
            for j in 0..4{write32(page(slot),i*RECORD+32+j*4,want.map_or(POISON,|v|!v[j]));}
        }
        // Only the active records are consumed by this shader. Unused
        // backing stays local; explicit immediate writes still upload all.
        self.tensor_transfer(slot,true,n*RECORD)?;
        let mut e=Encoder::new();
        e.cmd(31,0,&[shader(op),COMPUTE_STAGE])?;
        e.cmd(34,0,&[COMPUTE_STAGE,0,0,(n*RECORD)as u32,res(slot)])?;
        e.cmd(37,0,&[1,1,1,n as u32,1,1,0,0])?;
        e.cmd(36,0,&[0xfff])?;
        self.tensor_send(slot,&e)?;
        for i in 0..n{
            let want=reference(if op==F_BATCH_DOT{F_BATCH_DOT}else{F_ADD},batch_input(slot,i));
            for j in 0..4{write32(page(slot),i*RECORD+32+j*4,want.map_or(POISON,|v|!v[j]));}
        }
        self.tensor_transfer(slot,false,n*RECORD)?;
        if batch_hash(slot,n)!=hash{return Err(-5);}
        let mut exact=true;
        for i in 0..n{
            let want=reference(if op==F_BATCH_DOT{F_BATCH_DOT}else{F_ADD},batch_input(slot,i));
            exact&=want.is_some();
            for j in 0..4{
                let got=read32(page(slot),i*RECORD+32+j*4);
                if !finite(got)||want.is_some_and(|v|!fp_equal(got,v[j]))||
                    (op==F_BATCH_DOT&&!fp_equal(got,read32(page(slot),i*RECORD+32))){
                    debug::write(b"AETHER GPU TENSOR READBACK MISMATCH\n");return Err(-5);
                }
            }
        }
        self.compute_verified=true;
        debug::write(if op==F_BATCH_DOT{b"AETHER GPU FP32 BATCH DOT READBACK PASS\n"}else{b"AETHER GPU FP32 BATCH ADD READBACK PASS\n"});
        if exact{debug::write(b"AETHER GPU TENSOR EXACT REFERENCE PASS\n");}
        Ok((core::array::from_fn(|i|read32(page(slot),32+i*4)),exact))
    }
}
/// Shell convenience for operating on a generated vector sequence, with the
/// same bounded persistent resource and queue as user-owned applications.
pub(crate) fn shell_batch(n:u64)->Result<u64,i64>{shell_batch_kind(n,F_BATCH_ADD)}
pub(crate) fn shell_dot_batch(n:u64)->Result<u64,i64>{shell_batch_kind(n,F_BATCH_DOT)}
fn shell_batch_kind(n:u64,op:u32)->Result<u64,i64>{
    let _g=IrqGuard::new();
    let g=(unsafe{&mut*GPU.0.get()}).as_mut().ok_or(-19i64)?;
    if g.tensor.buffers[0].handle==0{return Err(-9);}
    let count=g.batch_bounds(0,n)?;
    for i in 0..count{
        for j in 0..4{
            write32(page(0),i*RECORD+j*4,fp_bits((i%1024+j)as i64));
            write32(page(0),i*RECORD+16+j*4,fp_bits((j+1)as i64));
        }
    }
    g.tensor_batch_submit(0,n,op)
}
