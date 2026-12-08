//! Default-deny process capabilities, scoped IPC and bounded audit ring.
use core::{arch::asm,cell::UnsafeCell};
use crate::{cpu,debug,scheduler};
const FILE:u8=1;const IPC:u8=2;const LOG:u8=4;const APP:u8=8;const GUI:u8=16;const NET:u8=32;
#[derive(Clone,Copy)]
struct Audit{pid:u64,operation:u64,reason:u8}
struct State{rights:[u8;scheduler::MAX],audit:[Audit;64],next:usize}
struct Global(UnsafeCell<State>);
unsafe impl Sync for Global{}
static S:Global=Global(UnsafeCell::new(State{rights:[0;scheduler::MAX],audit:[Audit{pid:0,operation:0,reason:0};64],next:0}));
fn state()->&'static mut State{assert!(cpu::instructions::read_rflags()&0x200==0);unsafe{&mut *S.0.get()}}
pub(crate) fn initialize(){
    let cr0=unsafe{cpu::instructions::read_cr0()};
    assert!(cr0&(1<<16)!=0); // supervisor write protection
    if cpu::instructions::cpuid(0,0).eax>=7 && cpu::instructions::cpuid(7,0).ebx&(1<<7)!=0{
        let cr4=unsafe{cpu::instructions::read_cr4()}|(1<<20);
        unsafe{asm!("mov cr4, {}",in(reg)cr4,options(nostack,preserves_flags));}
        debug::write(b"AETHER SMEP ENABLED\n");
    }else{debug::write(b"AETHER SMEP NOT SUPPORTED\n");}
    debug::write(b"AETHER SECURITY DEFAULT DENY ONLINE\n");
}
fn record(id:usize,operation:u64,reason:u8){
    let pid=scheduler::user_pid(id);let s=state();
    let i=s.next%s.audit.len();s.audit[i]=Audit{pid,operation,reason};s.next=s.next.wrapping_add(1);
    // Limit serial audit output; ring retains most recent events.
    if s.next<=8{
        let e=s.audit[i];
        let line=[b'0'+(e.pid%10) as u8,b' ',b'0'+(e.operation%10) as u8,b' ',b'0'+e.reason];
        debug::write(b"AETHER SECURITY AUDIT PID/OP/REASON MOD10: ");debug::write(&line);debug::write(b"\n");
    }
}
pub(crate) fn grant(id:usize,worker:bool){state().rights[id]=if worker{FILE|IPC|LOG}else{0};}
pub(crate) fn grant_app(id:usize){state().rights[id]=APP|GUI|NET;}
pub(crate) fn revoke(id:usize){state().rights[id]=0;}
pub(crate) fn authorize(id:usize,number:u64)->bool{
    let rights=state().rights[id];
    let allowed=match number{0|2..=8|15=>true,1=>rights&LOG!=0,9..=12=>rights&(FILE|APP)!=0,13|14=>rights&IPC!=0,16..=19|25..=27|32..=35=>rights&APP!=0,20..=24=>rights&GUI!=0,28..=31=>rights&NET!=0,_=>false};
    if !allowed{record(id,number,1);}allowed
}
pub(crate) fn file_path(id:usize,path:&[u8],flags:u64)->bool{
    let rights=state().rights[id];
    let app=rights&APP!=0&&(
        (path.get(..11).is_some_and(|p|p.eq_ignore_ascii_case(b"/disk/apps/"))&&flags==0)||
        (path.starts_with(b"/tmp/")&&(path!=b"/tmp/shared"||flags==0)));
    let allowed=app||(rights&FILE!=0&&match path{
        b"/tmp/shared"=>true,b"/ipc/stream"=>rights&IPC!=0,
        b"/bin/worker"|b"/bin/fault"=>flags==0,_=>false,
    });
    if !allowed{record(id,9,2);}allowed
}
pub(crate) fn ipc_peer(id:usize,target:usize)->bool{
    let s=state();let allowed=s.rights[id]&IPC!=0&&s.rights[target]&IPC!=0;
    if !allowed{record(id,13,3);}allowed
}
pub(crate) fn fault(id:usize,vector:u64){record(id,vector,4);}
