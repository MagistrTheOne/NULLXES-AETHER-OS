//! Bounded two-CPU compute dispatcher. AP only executes built-in integer
//! kernels on copied supervisor buffers; never touches a user CR3 or pointer.
use core::{cell::UnsafeCell,sync::atomic::{AtomicU64,Ordering}};
use crate::{ap,debug,scheduler::{self,IrqGuard},smp::Lock,usercopy};

const INPUT:usize=1024;
const OUTPUT:usize=256;
const FREE:u8=0;
const QUEUED:u8=1;
const RUNNING:u8=2;
const DONE:u8=3;
const FAILED:u8=4;
const BSP:u8=0;
const AP:u8=1;
const AUTO:u8=2;
const DOT:u8=1;
const MATMUL:u8=2;

#[derive(Clone,Copy)]
struct Job{
    handle:u64,pid:u64,state:u8,affinity:u8,cpu:u8,op:u8,n:usize,
    input:[u8;INPUT],output:[i64;OUTPUT],
}
impl Job{
    const EMPTY:Self=Self{handle:0,pid:0,state:FREE,affinity:0,cpu:0,op:0,n:0,input:[0;INPUT],output:[0;OUTPUT]};
    fn outputs(&self)->usize{if self.op==DOT{1}else{self.n*self.n}}
}
struct Queue{jobs:[Job;scheduler::MAX],next:u64,cursor:usize}
struct Global(UnsafeCell<Queue>);
unsafe impl Sync for Global{}
static Q:Global=Global(UnsafeCell::new(Queue{jobs:[Job::EMPTY;scheduler::MAX],next:1,cursor:0}));
static LOCK:Lock=Lock::new();
static COMPLETED:[AtomicU64;2]=[const{AtomicU64::new(0)};2];
static REPORTED:[AtomicU64;2]=[const{AtomicU64::new(0)};2];
static LAST_KICK:AtomicU64=AtomicU64::new(u64::MAX);
fn with<R>(f:impl FnOnce(&mut Queue)->R)->R{
    let _guard=LOCK.lock();
    // Only the lock owner may touch the non-atomic queue.
    f(unsafe{&mut*Q.0.get()})
}
fn shape(op:u64,n:u64)->Result<(usize,usize),i64>{
    match (op,n){
        (1,1..=256)=>Ok((n as usize*4,1)),
        (2,1..=16)=>Ok((n as usize*n as usize*4,n as usize*n as usize)),
        _=>Err(-22),
    }
}
fn submit(slot:usize,pid:u64,op:u64,affinity:u64,n:u64,input:&[u8])->Result<u64,i64>{
    let (bytes,_)=shape(op,n)?;
    if slot>=scheduler::MAX||affinity>2||input.len()!=bytes{return Err(-22);}
    if affinity==u64::from(AP)&&!ap::worker_available(){return Err(-19);}
    let handle=with(|q|{
        if q.jobs[slot].state!=FREE{return Err(-16);}
        if q.next>=i64::MAX as u64{return Err(-75);}
        let handle=q.next;q.next+=1;
        let j=&mut q.jobs[slot];
        *j=Job{handle,pid,state:QUEUED,affinity:affinity as u8,op:op as u8,n:n as usize,..Job::EMPTY};
        j.input[..bytes].copy_from_slice(input);
        Ok(handle)
    })?;
    if affinity!=u64::from(BSP)&&ap::worker_available(){let _=ap::kick_worker();}
    Ok(handle)
}
fn sample(bytes:&[u8],index:usize)->i64{
    let at=index*2;i64::from(i16::from_le_bytes([bytes[at],bytes[at+1]]))
}
/// Called only on that CPU. At most one short, bounded kernel per call.
/// Queue lock is released before arithmetic. Cancellation or slot reuse is
/// safe because publication compares the immutable, never-reused handle.
pub(crate) fn run_one(cpu:u8)->bool{
    if cpu>AP||(cpu==AP&&!ap::worker_available()){return false;}
    let selected=with(|q|{
        for off in 0..q.jobs.len(){
            let slot=(q.cursor+off)%q.jobs.len();
            let j=&mut q.jobs[slot];
            if j.state==QUEUED&&(j.affinity==cpu||j.affinity==AUTO){
                j.state=RUNNING;j.cpu=cpu;
                let copy=*j;
                q.cursor=(slot+1)%q.jobs.len();
                return Some((slot,copy));
            }
        }None
    });
    let Some((slot,j))=selected else{return false;};
    let mut result=[0i64;OUTPUT];
    if j.op==DOT{
        for i in 0..j.n{result[0]+=sample(&j.input,i)*sample(&j.input,j.n+i);}
    }else if j.op==MATMUL{
        let n=j.n;let offset=n*n;
        for r in 0..n{for c in 0..n{
            let mut sum=0;
            for k in 0..n{sum+=sample(&j.input,r*n+k)*sample(&j.input,offset+k*n+c);}
            result[r*n+c]=sum;
        }}
    }
    let published=with(|q|{
        let live=&mut q.jobs[slot];
        if live.handle!=j.handle||live.pid!=j.pid||live.state!=RUNNING||live.cpu!=cpu{return false;}
        live.output[..j.outputs()].copy_from_slice(&result[..j.outputs()]);
        live.input.fill(0);live.state=DONE;true
    });
    if published{COMPLETED[cpu as usize].fetch_add(1,Ordering::Relaxed);}
    true
}
fn owned(j:&Job,pid:u64,handle:u64)->bool{j.state!=FREE&&j.pid==pid&&j.handle==handle}
fn cancel(slot:usize,pid:u64,handle:u64)->Result<u64,i64>{
    with(|q|{let j=&mut q.jobs[slot];if !owned(j,pid,handle){return Err(-9);}*j=Job::EMPTY;Ok(0)})
}
pub(crate) fn release(slot:usize){
    with(|q|q.jobs[slot]=Job::EMPTY);
}
fn status(slot:usize,pid:u64,handle:u64)->Result<u64,i64>{
    with(|q|{let j=&q.jobs[slot];if !owned(j,pid,handle){Err(-9)}else{Ok(u64::from(j.state))}})
}
fn fetch_result(slot:usize,pid:u64,handle:u64)->Result<Job,i64>{
    with(|q|{
        let j=&q.jobs[slot];
        if !owned(j,pid,handle){return Err(-9);}
        match j.state{DONE=>Ok(*j),FAILED=>Err(-5),_=>Err(-11)}
    })
}
pub(crate) fn dispatch(slot:usize,op:u64,a:[u64;6])->u64{
    let _guard=IrqGuard::new();
    let pid=scheduler::user_pid(slot);
    if slot==0||pid==0{return (-13i64)as u64;}
    let result=(||->Result<u64,i64>{
        match op{
            32=>{
                let (bytes,_)=shape(a[0],a[2])?;
                if a[4]!=bytes as u64{return Err(-22);}
                let mut data=[0u8;INPUT];
                if !usercopy::read(a[3],&mut data[..bytes]){return Err(-14);}
                submit(slot,pid,a[0],a[1],a[2],&data[..bytes])
            }
            33=>{
                let j=match fetch_result(slot,pid,a[0]){
                    Ok(j)=>j,Err(-5)=>{cancel(slot,pid,a[0])?;return Err(-5);}
                    Err(e)=>return Err(e),
                };
                let bytes=j.outputs()*8;
                if a[2]<bytes as u64{return Err(-90);}
                let mut data=[0u8;OUTPUT*8];
                for (i,&v) in j.output[..j.outputs()].iter().enumerate(){data[i*8..i*8+8].copy_from_slice(&v.to_le_bytes());}
                if !usercopy::write(a[1],&data[..bytes]){return Err(-14);}
                cancel(slot,pid,a[0])?;Ok(bytes as u64)
            }
            34=>cancel(slot,pid,a[0]),
            35=>status(slot,pid,a[0]),
            _=>Err(-38),
        }
    })();
    result.unwrap_or_else(|e|e as u64)
}
/// BSP idle service. AP does not enter this function. Fail closed if its
/// runtime stops; queued AUTO jobs may still execute on the BSP.
pub(crate) fn poll(){
    let available=ap::worker_available();
    let pending=with(|q|{
        let mut pending=false;
        for j in &mut q.jobs{
            if !available&&((j.state==QUEUED&&j.affinity==AP)||(j.state==RUNNING&&j.cpu==AP)){
                j.input.fill(0);j.output.fill(0);j.state=FAILED;
            }
            pending|=j.state==QUEUED&&j.affinity!=BSP;
        }pending
    });
    let now=crate::timer::ticks();
    if available&&pending&&LAST_KICK.swap(now,Ordering::Relaxed)!=now{let _=ap::kick_worker();}
    let _=run_one(BSP);
    for cpu in 0..2{
        let n=COMPLETED[cpu].load(Ordering::Relaxed);
        if REPORTED[cpu].swap(n,Ordering::Relaxed)!=n{
            debug::write(if cpu==0{b"AETHER BSP COMPUTE JOB COMPLETED\n"}else{b"AETHER AP COMPUTE JOB COMPLETED\n"});
        }
    }
}
pub(crate) fn initialize(){debug::write(b"AETHER MULTICORE COMPUTE DISPATCH ONLINE\n");}
pub(crate) fn cpu_status()->(bool,u64,u64){
    (ap::worker_available(),COMPLETED[0].load(Ordering::Relaxed),COMPLETED[1].load(Ordering::Relaxed))
}
/// Trusted shell calculator, using the same scheduler and buffer ownership.
pub(crate) fn shell_dot(affinity:u64,values:&[i16])->Result<u64,i64>{
    if values.is_empty()||values.len()>512||values.len()%2!=0{return Err(-22);}
    let mut data=[0u8;INPUT];
    for (i,v) in values.iter().enumerate(){data[i*2..i*2+2].copy_from_slice(&v.to_le_bytes());}
    submit(0,0,u64::from(DOT),affinity,(values.len()/2)as u64,&data[..values.len()*2])
}
pub(crate) fn shell_matrix(affinity:u64,n:u64,values:&[i16])->Result<u64,i64>{
    if !(1..=4).contains(&n)||values.len()!=2*(n*n)as usize{return Err(-22);}
    let mut data=[0u8;64];
    for (i,v) in values.iter().enumerate(){data[i*2..i*2+2].copy_from_slice(&v.to_le_bytes());}
    submit(0,0,u64::from(MATMUL),affinity,n,&data[..values.len()*2])
}
pub(crate) struct ShellResult{pub handle:u64,pub cpu:u8,pub n:usize,pub values:[i64;16]}
pub(crate) fn shell_result()->Result<Option<ShellResult>,i64>{
    with(|q|{
        let j=&mut q.jobs[0];
        match j.state{
            FREE=>Ok(None),
            DONE=>{
                let mut v=ShellResult{handle:j.handle,cpu:j.cpu,n:if j.op==DOT{1}else{j.n},values:[0;16]};
                let count=v.n*v.n;
                v.values[..count].copy_from_slice(&j.output[..count]);*j=Job::EMPTY;Ok(Some(v))
            }
            FAILED=>{*j=Job::EMPTY;Err(-5)}
            _=>Err(-11),
        }
    })
}
pub(crate) fn shell_cancel(){release(0);}
