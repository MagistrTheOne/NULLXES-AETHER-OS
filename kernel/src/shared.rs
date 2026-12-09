//! BSP-only shared-memory registry. Up to 256 zero-initialized pages per object.
//! The AP never enters user roots. Closing revokes future attaches, while
//! existing mappings remain valid until detach or process reaping.
use core::cell::UnsafeCell;
use crate::{memory::{self,vmm::{AddressSpace,Mapper}},scheduler,usercopy};
const CAP:usize=8;
const PAGES:usize=256;
#[derive(Clone,Copy)]
struct Object{handle:u64,owner:u64,peer:u64,frames:[u64;PAGES],n:usize,refs:usize,closed:bool}
impl Object{const EMPTY:Self=Self{handle:0,owner:0,peer:0,frames:[0;PAGES],n:0,refs:0,closed:false};}
struct Registry{objects:[Object;CAP],next:u64}
struct Global(UnsafeCell<Registry>);
unsafe impl Sync for Global{}
static S:Global=Global(UnsafeCell::new(Registry{objects:[Object::EMPTY;CAP],next:1}));
fn state()->&'static mut Registry{
    assert!(crate::cpu::instructions::read_rflags()&0x200==0);
    // Only BSP process/syscall service uses this registry.
    unsafe{&mut*S.0.get()}
}
fn collect(o:&mut Object)->Result<(),&'static str>{
    if o.closed&&o.refs==0{for &pa in &o.frames[..o.n]{memory::free_frame(pa)?;}*o=Object::EMPTY;}
    Ok(())
}
pub(crate) fn release_mapping(pa:u64)->Result<(),&'static str>{
    let s=state();let o=s.objects.iter_mut().find(|o|o.handle!=0&&o.frames[..o.n].contains(&pa)).ok_or("shared frame absent")?;
    o.refs=o.refs.checked_sub(1).ok_or("shared ref underflow")?;
    collect(o)
}
pub(crate) fn owner_exit(pid:u64)->Result<(),&'static str>{
    let s=state();
    for o in &mut s.objects{
        if o.handle==0{continue;}
        if o.peer==pid{o.peer=0;}
        if o.owner==pid{o.closed=true;o.peer=0;collect(o)?;}
    }Ok(())
}
pub(crate) fn initialize(){crate::debug::write(b"AETHER SHARED MEMORY REGISTRY ONLINE\n");}
pub(crate) fn status()->(usize,usize,usize){
    let _g=scheduler::IrqGuard::new();
    let s=state();
    (s.objects.iter().filter(|o|o.handle!=0).count(),s.objects.iter().map(|o|o.n).sum(),s.objects.iter().map(|o|o.refs).sum())
}
fn create(pid:u64,space:&mut AddressSpace,mapper:&mut Mapper,out:u64,bytes:u64)->Result<u64,i64>{
    if bytes==0||bytes> PAGES as u64*4096{return Err(-22);}
    let n=bytes.div_ceil(4096)as usize;
    if !memory::vmm::user_access(out,8,true){return Err(-14);}
    let s=state();
    let i=s.objects.iter().position(|o|o.handle==0).ok_or(-28i64)?;
    if s.next>=i64::MAX as u64{return Err(-75);}
    let mut frames=[0;PAGES];
    for i in 0..n{
        let Some(pa)=memory::allocate_user_frame()else{
            for &p in &frames[..i]{memory::free_frame(p).expect("shared allocation rollback");}
            return Err(-12);
        };
        frames[i]=pa;
    }
    let va=match space.attach_shared(mapper,&frames[..n],true){
        Ok(v)=>v,Err(e)=>{for &p in &frames[..n]{memory::free_frame(p).expect("shared mapping rollback");}return Err(e);}
    };
    let handle=s.next;s.next+=1;
    if !usercopy::write(out,&handle.to_le_bytes()){
        space.detach_shared(mapper,&frames[..n]).expect("shared copyout rollback");
        for &p in &frames[..n]{memory::free_frame(p).expect("shared allocation rollback");}
        return Err(-14);
    }
    s.objects[i]=Object{handle,owner:pid,peer:0,frames,n,refs:n,closed:false};
    crate::debug::write(b"AETHER USER SHM CREATE MAPPED\n");
    if n>1{crate::debug::write(b"AETHER USER MULTIPAGE SHM MAPPED\n");}Ok(va)
}
pub(crate) fn call(pid:u64,space:&mut AddressSpace,mapper:&mut Mapper,op:u64,a:[u64;6])->Result<u64,i64>{
    if op==36{return create(pid,space,mapper,a[0],4096);}
    if op==41{return create(pid,space,mapper,a[0],a[1]);}
    let s=state();
    let o=s.objects.iter_mut().find(|o|o.handle!=0&&o.handle==a[0]).ok_or(-9i64)?;
    match op{
        37=>{
            if o.owner!=pid||o.closed{return Err(-13);}
            if a[1]!=0&&(a[1]==pid||scheduler::slot_for_pid(a[1]).is_none()){return Err(-3);}
            o.peer=a[1];
            crate::debug::write(b"AETHER USER SHM GRANT UPDATED\n");Ok(0)
        }
        38=>{
            if o.closed||(o.owner!=pid&&o.peer!=pid){return Err(-13);}
            if o.refs>=o.n*scheduler::MAX{return Err(-28);}
            let va=space.attach_shared(mapper,&o.frames[..o.n],false)?;o.refs+=o.n;
            crate::debug::write(b"AETHER USER SHM ATTACHED\n");Ok(va)
        }
        39=>{
            // A revoked peer may still detach its existing mapping.
            // AddressSpace checks the actual physical page is shared here.
            space.detach_shared(mapper,&o.frames[..o.n])?;
            o.refs=o.refs.checked_sub(o.n).expect("shared ref ownership");
            collect(o).expect("shared frame release");
            crate::debug::write(b"AETHER USER SHM DETACHED\n");Ok(0)
        }
        40=>{
            if o.owner!=pid||o.closed{return Err(-13);}
            o.closed=true;o.peer=0;collect(o).expect("shared close release");
            crate::debug::write(b"AETHER USER SHM CLOSED\n");Ok(0)
        }
        _=>Err(-38),
    }
}
