//! Separate persistent packed-weight SSBO, fixed bounded GEMV shaders.
use super::*;
pub(in crate::gpu) const WEIGHT_CAP:usize=256*1024;
pub(in crate::gpu) const WEIGHT_BYTES:usize=SLOTS*WEIGHT_CAP;
const OUT:usize=16384;
pub(super) const Q8:u32=7;
pub(super) const Q4:u32=8;
#[repr(C,align(4096))]
struct Backing([u8;WEIGHT_BYTES]);
static mut WEIGHTS:Backing=Backing([0;WEIGHT_BYTES]);
pub(in crate::gpu) fn weight_ptr()->*mut u8{unsafe{ptr::addr_of_mut!(WEIGHTS.0).cast::<u8>()}}
fn weights(slot:usize)->*mut u8{unsafe{weight_ptr().add(slot*WEIGHT_CAP)}}
fn rid(slot:usize)->u32{0x3000+slot as u32}
#[derive(Clone,Copy)]
pub(super) struct Resident{
    open:bool,shaders:u8,offset:usize,rows:usize,cols:usize,stride:usize,rhs:usize,
}
impl Resident{pub(super) const EMPTY:Self=Self{open:false,shaders:0,offset:0,rows:0,cols:0,stride:0,rhs:0};}
const SOURCE:&str=r#"COMP
PROPERTY CS_FIXED_BLOCK_WIDTH 1
PROPERTY CS_FIXED_BLOCK_HEIGHT 1
PROPERTY CS_FIXED_BLOCK_DEPTH 1
DCL BUFFER[0]
DCL BUFFER[1]
DCL SV[0], BLOCK_ID
DCL TEMP[0..6]
IMM[0] UINT32 {0, 1, 4, 16}
IMM[1] UINT32 {2, 3, 8, 16384}
LOAD TEMP[0], BUFFER[0], IMM[0].xxxx
UDIV TEMP[5].x, SV[0].xxxx, TEMP[0].wwww
UMOD TEMP[5].y, SV[0].xxxx, TEMP[0].wwww
UMUL TEMP[5].x, TEMP[5].xxxx, TEMP[0].yyyy
UADD TEMP[5].x, TEMP[5].xxxx, TEMP[0].xxxx
UMUL TEMP[5].y, TEMP[5].yyyy, TEMP[0].zzzz
UMUL TEMP[5].y, TEMP[5].yyyy, IMM[0].zzzz
UADD TEMP[5].y, TEMP[5].yyyy, IMM[0].wwww
MOV TEMP[1].x, IMM[0].xxxx
MOV TEMP[2].x, IMM[0].xxxx
BGNLOOP
USGE TEMP[3].x, TEMP[1].xxxx, TEMP[0].zzzz
UIF TEMP[3].xxxx
BRK
ENDIF
USHR TEMP[3].x, TEMP[1].xxxx, IMM[1].xxxx
UMUL TEMP[3].x, TEMP[3].xxxx, IMM[0].zzzz
UADD TEMP[3].x, TEMP[3].xxxx, TEMP[5].xxxx
LOAD TEMP[4].x, BUFFER[1], TEMP[3].xxxx
AND TEMP[3].x, TEMP[1].xxxx, IMM[1].yyyy
UMUL TEMP[3].x, TEMP[3].xxxx, IMM[1].zzzz
IBFE TEMP[4].x, TEMP[4].xxxx, TEMP[3].xxxx, IMM[1].zzzz
I2F TEMP[4].x, TEMP[4].xxxx
UMUL TEMP[3].x, TEMP[1].xxxx, IMM[0].zzzz
UADD TEMP[3].x, TEMP[3].xxxx, TEMP[5].yyyy
LOAD TEMP[6].x, BUFFER[0], TEMP[3].xxxx
MUL TEMP[4].x, TEMP[4].xxxx, TEMP[6].xxxx
ADD TEMP[2].x, TEMP[2].xxxx, TEMP[4].xxxx
UADD TEMP[1].x, TEMP[1].xxxx, IMM[0].yyyy
ENDLOOP
UMUL TEMP[3].x, SV[0].xxxx, IMM[0].zzzz
UADD TEMP[3].x, TEMP[3].xxxx, IMM[1].wwww
STORE BUFFER[0].x, TEMP[3].xxxx, TEMP[2].xxxx
END
"#;
impl Gpu{
    // Buffer transfers use both the resource x and the backing byte offset.
    fn resident_range(&mut self,slot:usize,id:u32,to_host:bool,off:usize,n:usize)->Result<(),i64>{
        let mut b=[0;48];
        put32(&mut b,0,off as u32);put32(&mut b,12,n as u32);
        put32(&mut b,16,1);put32(&mut b,20,1);
        b[24..32].copy_from_slice(&(off as u64).to_le_bytes());
        put32(&mut b,32,id);put32(&mut b,40,n as u32);put32(&mut b,44,n as u32);
        fence(Ordering::SeqCst);
        self.exchange(if to_host{0x0205}else{0x0206},ctx(slot),&b,OK_NODATA,24).map_err(|_|-5i64)?;
        fence(Ordering::SeqCst);Ok(())
    }
    pub(super) fn resident_open(&mut self,slot:usize)->Result<u64,i64>{
        self.tensor_idle(slot)?;
        if self.tensor.resident[slot].open{return Err(-16);}
        if self.tensor.buffers[slot].bytes<OUT+4||self.renderer_caps()?.ssbo<2{return Err(-95);}
        let mut r=[0;48];
        for(i,v)in [rid(slot),0,FORMAT_R8,SHADER_BUFFER,WEIGHT_CAP as u32,1,1,1,0,0,0,0].into_iter().enumerate(){put32(&mut r,4*i,v);}
        let mut a=[0;24];put32(&mut a,0,rid(slot));put32(&mut a,4,1);
        a[8..16].copy_from_slice(&(self.tensor.weight_pa+(slot*WEIGHT_CAP)as u64).to_le_bytes());put32(&mut a,16,WEIGHT_CAP as u32);
        let mut cr=[0;8];put32(&mut cr,0,rid(slot));
        unsafe{ptr::write_bytes(weights(slot),0,WEIGHT_CAP);}
        self.exchange(0x0204,ctx(slot),&r,OK_NODATA,24).map_err(|_|-5i64)?;
        self.command(0x0106,&a,OK_NODATA).map_err(|_|-5i64)?;
        self.exchange(0x0202,ctx(slot),&cr,OK_NODATA,24).map_err(|_|-5i64)?;
        self.resident_range(slot,rid(slot),true,0,WEIGHT_CAP)?;
        self.tensor.resident[slot].open=true;
        debug::write(b"AETHER GPU RESIDENT WEIGHT RESOURCE ONLINE\n");Ok(WEIGHT_CAP as u64)
    }
    pub(super) fn resident_release(&mut self,slot:usize)->Result<(),i64>{
        if !self.tensor.resident[slot].open{self.tensor.resident[slot]=Resident::EMPTY;return Ok(());}
        if self.online{
            let mut r=[0;8];put32(&mut r,0,rid(slot));
            self.exchange(0x0203,ctx(slot),&r,OK_NODATA,24).map_err(|_|-5i64)?;
            self.command(0x0107,&r,OK_NODATA).map_err(|_|-5i64)?;
            self.command(0x0102,&r,OK_NODATA).map_err(|_|-5i64)?;
            unsafe{ptr::write_bytes(weights(slot),0,WEIGHT_CAP);}
            debug::write(b"AETHER GPU RESIDENT WEIGHTS RELEASED\n");
        }
        self.tensor.resident[slot]=Resident::EMPTY;Ok(())
    }
    pub(super) fn resident_write(&mut self,slot:usize,off:u64,src:u64,n:u64)->Result<u64,i64>{
        self.tensor_idle(slot)?;
        if !self.tensor.resident[slot].open{return Err(-9);}
        if n==0||n>4096||off%4!=0||n%4!=0||off.checked_add(n).is_none_or(|v|v>WEIGHT_CAP as u64){return Err(-22);}
        let mut data=[0u8;4096];let n=n as usize;let off=off as usize;
        if !usercopy::read(src,&mut data[..n]){return Err(-14);}
        unsafe{ptr::copy_nonoverlapping(data.as_ptr(),weights(slot).add(off),n);}
        self.resident_range(slot,rid(slot),true,off,n)?;
        debug::write(b"AETHER GPU RESIDENT WEIGHT UPLOAD\n");Ok(n as u64)
    }
    pub(super) fn resident_submit(&mut self,slot:usize,off:u64,rows:u64,cols:u64,dtype:u64,rhs:u64)->Result<u64,i64>{
        self.tensor_idle(slot)?;
        if !self.tensor.resident[slot].open{return Err(-9);}
        if !matches!(dtype,2|3)||rows==0||rows>512||cols==0||cols>256||off%4!=0||
           rhs==0||rhs>8||rows*rhs>u64::from(self.tensor.buffers[slot].max_grid)||
           OUT+4*(rows*rhs)as usize>self.tensor.buffers[slot].bytes{return Err(-22);}
        let stride=cols.div_ceil(if dtype==2{4}else{8})*4;
        if off.checked_add(rows*stride).is_none_or(|v|v>WEIGHT_CAP as u64){return Err(-22);}
        for i in 0..(cols*rhs)as usize{
            let v=read32(page(slot),16+i*4);
            if !finite(v)||v&0x7fffffff>0x42800000{return Err(-22);}
        }
        let h=self.tensor_handle()?;let r=&mut self.tensor.resident[slot];
        r.offset=off as usize;r.rows=rows as usize;r.cols=cols as usize;r.stride=stride as usize;r.rhs=rhs as usize;
        self.tensor.buffers[slot].job=Job{handle:h,op:if dtype==2{Q8}else{Q4},records:(rows*rhs)as usize,state:QUEUED,..Job::EMPTY};
        debug::write(b"AETHER GPU RESIDENT GEMV QUEUED\n");Ok(h)
    }
    pub(super) fn resident_execute(&mut self,slot:usize,op:u32)->Result<([u32;4],bool),i64>{
        if !self.online{return Err(-19);}
        let r=self.tensor.resident[slot];
        if !r.open||r.rows==0{return Err(-9);}
        let bit=if op==Q8{1}else{2};
        if r.shaders&bit==0{
            let mut source=[0u8;2048];let n=SOURCE.len();source[..n].copy_from_slice(SOURCE.as_bytes());
            if op==Q4{
                let anchor=b"{2, 3, 8, 16384}";
                let i=source[..n].windows(anchor.len()).position(|v|v==anchor).ok_or(-22i64)?;
                source[i..i+anchor.len()].copy_from_slice(b"{3, 7, 4, 16384}");
            }
            let mut e=Encoder::new();e.shader_handle(shader(op),&source[..n+1])?;
            self.tensor_send(slot,&e)?;
            self.tensor.resident[slot].shaders|=bit;
        }
        for(i,v)in [r.offset,r.stride,r.cols,r.rhs].into_iter().enumerate(){write32(page(slot),i*4,v as u32);}
        let count=r.rows*r.rhs;
        for i in 0..count{write32(page(slot),OUT+i*4,POISON);}
        // Separate resource: no packed-weight upload on this path.
        self.resident_range(slot,res(slot),true,0,16+r.cols*r.rhs*4)?;
        self.resident_range(slot,res(slot),true,OUT,count*4)?;
        let mut e=Encoder::new();
        e.cmd(31,0,&[shader(op),COMPUTE_STAGE])?;
        e.cmd(34,0,&[COMPUTE_STAGE,0,0,self.tensor.buffers[slot].bytes as u32,res(slot),0,WEIGHT_CAP as u32,rid(slot)])?;
        e.cmd(37,0,&[1,1,1,count as u32,1,1,0,0])?;
        e.cmd(36,0,&[0xfff])?;
        self.tensor_send(slot,&e)?;
        self.resident_range(slot,res(slot),false,OUT,count*4)?;
        if (0..count).any(|i|!finite(read32(page(slot),OUT+i*4))){return Err(-5);}
        let first=core::array::from_fn(|i|if i<count{read32(page(slot),OUT+i*4)}else{0});
        debug::write(if op==Q8{b"AETHER GPU RESIDENT INT8 GEMV READBACK\n"}else{b"AETHER GPU RESIDENT INT4 GEMV READBACK\n"});
        Ok((first,false))
    }
}

pub(super) const ATTN:u32=9;
const ATTENTION:&str=r#"COMP
PROPERTY CS_FIXED_BLOCK_WIDTH 1
PROPERTY CS_FIXED_BLOCK_HEIGHT 1
PROPERTY CS_FIXED_BLOCK_DEPTH 1
DCL BUFFER[0]
DCL SV[0], BLOCK_ID
DCL TEMP[0..8]
IMM[0] UINT32 {0,4,16,0}
IMM[1] FLT32 {-64.0,64.0,1.44269504,0.0}
LOAD TEMP[0], BUFFER[0], IMM[0].xxxx
UADD TEMP[1].x, TEMP[0].xxxx, IMM[0].zzzz
UADD TEMP[1].y, TEMP[1].xxxx, TEMP[0].yyyy
UMUL TEMP[1].z, SV[0].xxxx, IMM[0].yyyy
UADD TEMP[1].z, TEMP[1].zzzz, TEMP[1].yyyy
MOV TEMP[2].x, IMM[0].xxxx
MOV TEMP[3], IMM[1].xwww
BGNLOOP
USGE TEMP[4].x, TEMP[2].xxxx, TEMP[0].yyyy
UIF TEMP[4].xxxx
BRK
ENDIF
MOV TEMP[2].y, IMM[0].xxxx
MOV TEMP[5].x, IMM[1].wwww
BGNLOOP
USGE TEMP[4].x, TEMP[2].yyyy, TEMP[0].xxxx
UIF TEMP[4].xxxx
BRK
ENDIF
UADD TEMP[4].x, TEMP[2].yyyy, IMM[0].zzzz
LOAD TEMP[6].x, BUFFER[0], TEMP[4].xxxx
UADD TEMP[4].x, TEMP[1].xxxx, TEMP[2].xxxx
UADD TEMP[4].x, TEMP[4].xxxx, TEMP[2].yyyy
LOAD TEMP[8].x, BUFFER[0], TEMP[4].xxxx
MUL TEMP[6].x, TEMP[6].xxxx, TEMP[8].xxxx
ADD TEMP[5].x, TEMP[5].xxxx, TEMP[6].xxxx
UADD TEMP[2].y, TEMP[2].yyyy, IMM[0].yyyy
ENDLOOP
MUL TEMP[5].x, TEMP[5].xxxx, TEMP[0].zzzz
MAX TEMP[5].x, TEMP[5].xxxx, IMM[1].xxxx
MIN TEMP[5].x, TEMP[5].xxxx, IMM[1].yyyy
MAX TEMP[7].x, TEMP[3].xxxx, TEMP[5].xxxx
ADD TEMP[7].y, TEMP[3].xxxx, -TEMP[7].xxxx
ADD TEMP[7].z, TEMP[5].xxxx, -TEMP[7].xxxx
MUL TEMP[7].y, TEMP[7].yyyy, IMM[1].zzzz
MUL TEMP[7].z, TEMP[7].zzzz, IMM[1].zzzz
EX2 TEMP[7].y, TEMP[7].yyyy
EX2 TEMP[7].z, TEMP[7].zzzz
MUL TEMP[3].y, TEMP[3].yyyy, TEMP[7].yyyy
ADD TEMP[3].y, TEMP[3].yyyy, TEMP[7].zzzz
UADD TEMP[4].x, TEMP[1].zzzz, TEMP[2].xxxx
LOAD TEMP[8].x, BUFFER[0], TEMP[4].xxxx
MUL TEMP[8].x, TEMP[8].xxxx, TEMP[7].zzzz
MUL TEMP[3].z, TEMP[3].zzzz, TEMP[7].yyyy
ADD TEMP[3].z, TEMP[3].zzzz, TEMP[8].xxxx
MOV TEMP[3].x, TEMP[7].xxxx
UADD TEMP[2].x, TEMP[2].xxxx, TEMP[0].xxxx
ENDLOOP
RCP TEMP[4].x, TEMP[3].yyyy
MUL TEMP[3].z, TEMP[3].zzzz, TEMP[4].xxxx
UMUL TEMP[4].x, SV[0].xxxx, IMM[0].yyyy
UADD TEMP[4].x, TEMP[4].xxxx, TEMP[0].wwww
STORE BUFFER[0].x, TEMP[4].xxxx, TEMP[3].zzzz
END
"#;

impl Gpu{
    pub(super) fn attention_submit(&mut self,slot:usize,head:u64,tokens:u64,scale:u64)->Result<u64,i64>{
        self.tensor_idle(slot)?;
        if head==0||head>128||tokens==0||tokens>256||scale>0x3f800000||scale==0||
            head>u64::from(self.tensor.buffers[slot].max_grid){return Err(-22);}
        let h=head as usize;let t=tokens as usize;
        let output=16+4*h*(1+2*t);
        if output+4*h>self.tensor.buffers[slot].bytes{return Err(-22);}
        for i in (16..output).step_by(4){
            let v=read32(page(slot),i);
            if !finite(v)||v&0x7fffffff>0x42800000{return Err(-22);}
        }
        let job=self.tensor_handle()?;
        let r=&mut self.tensor.resident[slot];
        r.rows=h;r.cols=t;r.offset=output;r.stride=scale as usize;
        self.tensor.buffers[slot].job=Job{handle:job,op:ATTN,records:h,state:QUEUED,..Job::EMPTY};
        Ok(job)
    }
    pub(super) fn attention_execute(&mut self,slot:usize)->Result<([u32;4],bool),i64>{
        if !self.online{return Err(-19);}
        let r=self.tensor.resident[slot];let h=r.rows;let t=r.cols;let out=r.offset;
        if self.tensor.resident[slot].shaders&4==0{
            let mut source=[0u8;3072];let n=ATTENTION.len();
            if n+1>source.len(){return Err(-90);}
            source[..n].copy_from_slice(ATTENTION.as_bytes());
            let mut e=Encoder::new();e.shader_handle(shader(ATTN),&source[..n+1])?;
            self.tensor_send(slot,&e)?;
            self.tensor.resident[slot].shaders|=4;
        }
        for(i,v)in [4*h,4*h*t,r.stride,out].into_iter().enumerate(){write32(page(slot),4*i,v as u32);}
        for i in 0..h{write32(page(slot),out+i*4,POISON);}
        self.resident_range(slot,res(slot),true,0,out+h*4)?;
        let mut e=Encoder::new();
        e.cmd(31,0,&[shader(ATTN),COMPUTE_STAGE])?;
        e.cmd(34,0,&[COMPUTE_STAGE,0,0,(out+h*4)as u32,res(slot)])?;
        e.cmd(37,0,&[1,1,1,h as u32,1,1,0,0])?;
        e.cmd(36,0,&[0xfff])?;
        self.tensor_send(slot,&e)?;
        self.resident_range(slot,res(slot),false,out,h*4)?;
        for i in 0..h{
            let v=read32(page(slot),out+i*4);
            if !finite(v)||v&0x7fffffff>0x42800100{return Err(-5);}
        }
        let first=core::array::from_fn(|i|if i<h{read32(page(slot),out+i*4)}else{0});
        debug::write(b"AETHER GPU FUSED ATTENTION READBACK\n");Ok((first,false))
    }
}
