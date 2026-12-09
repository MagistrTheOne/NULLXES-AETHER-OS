//! BSP VFS, RAMFS, named pipe and bounded PID mailboxes.
//! Operations run with IF=0. No borrowed kernel state or user pointer is
//! retained across a blocked syscall; the scheduler retries INT 0x80.
use core::{cell::UnsafeCell};
use crate::{debug, memory::vmm, scheduler};
const N: usize = 16;
const FDS: usize = 8;
const FILE_BYTES: usize = 4096;
const IO_MAX: usize = 256;
const DISK_IO_MAX: usize = 4096;
const PIPE_BYTES: usize = 512;
const MSG_BYTES: usize = 128;
const MSG_DEPTH: usize = 4;
const PIPE_READ: usize = 0x100;
const PIPE_WRITE: usize = 0x101;
fn recv_key(id: usize) -> usize { 0x200 + id }
fn send_key(id: usize) -> usize { 0x300 + id }
const EBADF: i64 = -9;
const EFAULT: i64 = -14;
const EINVAL: i64 = -22;
const ENOENT: i64 = -2;
const ENOSPC: i64 = -28;
const EMFILE: i64 = -24;
const EROFS: i64 = -30;
const EPIPE: i64 = -32;
const ESRCH: i64 = -3;
const EMSGSIZE: i64 = -90;

pub(crate) enum Action { Return(u64), Block(usize) }
fn err(code: i64) -> Action { Action::Return(code as u64) }
fn ok(n: usize) -> Action { Action::Return(n as u64) }

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mount { Root, Bin, Tmp, Ipc }
const MOUNTS: [(&[u8], Mount); 4] = [
    (b"/bin/", Mount::Bin), (b"/tmp/", Mount::Tmp),
    (b"/ipc/", Mount::Ipc), (b"/", Mount::Root),
];
fn resolve(path: &[u8]) -> Option<(Mount, &[u8])> {
    for (prefix, mount) in MOUNTS {
        if let Some(name) = path.strip_prefix(prefix) {
            if name.is_empty() || name.len() > 48 || name == b"." || name == b".." ||
                name.iter().any(|&c| c < 0x21 || c > 0x7e) ||
                (mount != Mount::Tmp && name.contains(&b'/')) ||
                name.split(|&c|c==b'/').any(|p|p.is_empty()||p==b"."||p==b"..") { return None; }
            return Some((mount, name));
        }
    }
    None
}
enum Kind { Empty, Rom(&'static [u8]), Ram { len: usize, bytes: [u8; FILE_BYTES] }, Dir, Pipe }
struct Inode { mount: Mount, name: [u8; 48], len: usize, kind: Kind, owner:u64, mode:u16 }
impl Inode {
    const fn empty() -> Self { Self { mount: Mount::Root, name: [0;48], len: 0, kind: Kind::Empty,owner:0,mode:0 } }
}
#[derive(Clone, Copy)]
struct Fd { inode: usize, offset: usize, read: bool, write: bool, disk:Option<crate::diskfs::File> }
#[derive(Clone, Copy)]
struct Message { sender: u64, len: usize, bytes: [u8; MSG_BYTES] }
impl Message { const EMPTY: Self = Self { sender: 0, len: 0, bytes: [0; MSG_BYTES] }; }
struct Mailbox { entries: [Message; MSG_DEPTH], head: usize, len: usize }
impl Mailbox { const fn empty() -> Self { Self { entries: [Message::EMPTY; MSG_DEPTH], head: 0, len: 0 } } }
struct Pipe { bytes: [u8; PIPE_BYTES], head: usize, len: usize, readers: usize, writers: usize }
impl Pipe { const fn empty() -> Self { Self { bytes: [0; PIPE_BYTES], head: 0, len: 0, readers: 0, writers: 0 } } }
struct State {
    nodes: [Inode; N], fds: [[Option<Fd>; FDS]; scheduler::MAX],
    boxes: [Mailbox; scheduler::MAX], pipe: Pipe,
    msg_blocks: u64, pipe_blocks: u64, messages: u64, pipe_reads: u64,
    file_reads: u64, file_writes: u64,
}
struct Global(UnsafeCell<State>);
unsafe impl Sync for Global {}
static STATE: Global = Global(UnsafeCell::new(State {
    nodes: [const { Inode::empty() }; N], fds: [[None; FDS]; scheduler::MAX],
    boxes: [const { Mailbox::empty() }; scheduler::MAX], pipe: Pipe::empty(),
    msg_blocks: 0, pipe_blocks: 0, messages: 0, pipe_reads: 0, file_reads: 0, file_writes: 0,
}));
fn state() -> &'static mut State {
    assert!(crate::cpu::instructions::read_rflags() & 0x200 == 0);
    unsafe { &mut *STATE.0.get() }
}
impl State {
    fn find(&self, mount: Mount, name: &[u8]) -> Option<usize> {
        self.nodes.iter().position(|n| !matches!(n.kind, Kind::Empty) &&
            n.mount == mount && &n.name[..n.len] == name)
    }
    fn insert(&mut self, path: &[u8], kind: Kind) -> Result<usize, i64> {
        let (mount, name) = resolve(path).ok_or(EINVAL)?;
        if self.find(mount, name).is_some() { return Err(EINVAL); }
        let id = self.nodes.iter().position(|n| matches!(n.kind, Kind::Empty)).ok_or(ENOSPC)?;
        let node = &mut self.nodes[id];
        node.mount = mount;
        node.name[..name.len()].copy_from_slice(name);
        node.len = name.len();
        node.kind = kind;
        node.owner=0;node.mode=0o666;
        Ok(id)
    }
    fn open(&mut self, id: usize, path: &[u8], flags: u64) -> Result<usize, i64> {
        // Access 0=read, 1=write, 2=read/write; bit2 create, bit3 truncate.
        if flags & !15 != 0 || flags & 3 == 3 { return Err(EINVAL); }
        let read = flags & 3 != 1;
        let write = flags & 3 != 0;
        if flags & 8 != 0 && !write { return Err(EINVAL); }
        let fd = self.fds[id].iter().position(Option::is_none).ok_or(EMFILE)?;
        if path.starts_with(b"/disk/"){
            if flags!=0{return Err(EROFS);}
            let f=crate::diskfs::lookup(path).map_err(|_|ENOENT)?;
            if f.dir{return Err(-21);}
            self.fds[id][fd]=Some(Fd{inode:0,offset:0,read:true,write:false,disk:Some(f)});
            return Ok(fd);
        }
        let (mount, name) = resolve(path).ok_or(EINVAL)?;
        let pid=scheduler::user_pid(id);
        if mount==Mount::Tmp{self.parents(name,pid,false)?;}
        let inode = match self.find(mount, name) {
            Some(n) => n,
            None if flags & 4 != 0 && mount == Mount::Tmp => {
                self.parents(name,pid,true)?;
                self.create(path,pid,false)?
            }
            None => return Err(ENOENT),
        };
        if !Self::perm(&self.nodes[inode],pid,(if read{4}else{0})|(if write{2}else{0})){return Err(-13);}
        match &mut self.nodes[inode].kind {
            Kind::Dir=>return Err(-21),
            Kind::Rom(_) if write => return Err(EROFS),
            Kind::Ram { len, .. } if flags & 8 != 0 => *len = 0,
            Kind::Pipe => {
                if read && write || flags & 12 != 0 { return Err(EINVAL); }
                if read { self.pipe.readers += 1; }
                if write { self.pipe.writers += 1; }
            }
            _ => {}
        }
        self.fds[id][fd] = Some(Fd { inode, offset: 0, read, write,disk:None });
        Ok(fd)
    }
    fn close(&mut self, id: usize, fd: usize) -> Result<(), i64> {
        let entry = self.fds[id].get_mut(fd).and_then(Option::take).ok_or(EBADF)?;
        if entry.disk.is_none()&&matches!(self.nodes[entry.inode].kind, Kind::Pipe) {
            if entry.read { self.pipe.readers -= 1; }
            if entry.write { self.pipe.writers -= 1; }
            if self.pipe.readers == 0 && self.pipe.writers == 0 {
                self.pipe = Pipe::empty();
            }
            scheduler::wake_all(PIPE_READ);
            scheduler::wake_all(PIPE_WRITE);
        }
        Ok(())
    }
    fn read(&mut self, id: usize, fd: usize, dest: u64, n: usize) -> Action {
        let Some(entry) = self.fds[id].get(fd).copied().flatten() else { return err(EBADF); };
        if !entry.read { return err(EBADF); }
        if n == 0 { return ok(0); }
        if !vmm::user_access(dest, n as u64, true) { return err(EFAULT); }
        if let Some(f)=entry.disk{
            let mut b=[0;DISK_IO_MAX];
            return match crate::diskfs::read_at(f,entry.offset,&mut b[..n]){
                Ok(len)=>{copyout(dest,&b[..len]);self.fds[id][fd].as_mut().unwrap().offset+=len;ok(len)}
                Err(_)=>err(-5),
            };
        }
        match &self.nodes[entry.inode].kind {
            Kind::Rom(bytes) => {
                let len = n.min(bytes.len().saturating_sub(entry.offset));
                if len != 0 { copyout(dest, &bytes[entry.offset..entry.offset+len]); }
                self.fds[id][fd].as_mut().unwrap().offset += len;
                ok(len)
            }
            Kind::Ram { len, bytes } => {
                let count = n.min(len.saturating_sub(entry.offset));
                if count != 0 { copyout(dest, &bytes[entry.offset..entry.offset+count]); self.file_reads += 1; }
                self.fds[id][fd].as_mut().unwrap().offset += count;
                ok(count)
            }
            Kind::Pipe => {
                if self.pipe.len == 0 {
                    if self.pipe.writers == 0 { return ok(0); }
                    self.pipe_blocks += 1;
                    return Action::Block(PIPE_READ);
                }
                let count = n.min(self.pipe.len);
                let mut buf = [0; IO_MAX];
                for byte in &mut buf[..count] {
                    *byte = self.pipe.bytes[self.pipe.head];
                    self.pipe.head = (self.pipe.head + 1) % PIPE_BYTES;
                }
                self.pipe.len -= count;
                copyout(dest, &buf[..count]);
                self.pipe_reads += 1;
                scheduler::wake_all(PIPE_WRITE);
                ok(count)
            }
            Kind::Dir => err(-21),
            Kind::Empty => err(EBADF),
        }
    }
    fn write(&mut self, id: usize, fd: usize, src: u64, n: usize) -> Action {
        let Some(entry) = self.fds[id].get(fd).copied().flatten() else { return err(EBADF); };
        if !entry.write { return err(EBADF); }
        if n == 0 { return ok(0); }
        let mut buf = [0; IO_MAX];
        if !copyin(src, &mut buf[..n]) { return err(EFAULT); }
        match &mut self.nodes[entry.inode].kind {
            Kind::Ram { len, bytes } => {
                let count = n.min(FILE_BYTES.saturating_sub(entry.offset));
                if count == 0 { return err(ENOSPC); }
                if entry.offset > *len { bytes[*len..entry.offset].fill(0); }
                let end = entry.offset + count;
                bytes[entry.offset..end].copy_from_slice(&buf[..count]);
                *len = (*len).max(end);
                self.fds[id][fd].as_mut().unwrap().offset = end;
                self.file_writes += 1;
                ok(count)
            }
            Kind::Pipe => {
                if self.pipe.readers == 0 { return err(EPIPE); }
                if n > PIPE_BYTES - self.pipe.len {
                    self.pipe_blocks += 1;
                    return Action::Block(PIPE_WRITE);
                }
                for (i, &byte) in buf[..n].iter().enumerate() {
                    self.pipe.bytes[(self.pipe.head + self.pipe.len + i) % PIPE_BYTES] = byte;
                }
                self.pipe.len += n;
                scheduler::wake_all(PIPE_READ);
                ok(n)
            }
            Kind::Rom(_) => err(EROFS),
            Kind::Dir => err(-21),
            Kind::Empty => err(EBADF),
        }
    }
    fn send(&mut self, id: usize, pid: u64, src: u64, n: usize) -> Action {
        if n == 0 || n > MSG_BYTES { return err(EMSGSIZE); }
        let Some(target) = scheduler::slot_for_pid(pid) else { return err(ESRCH); };
        if !crate::security::ipc_peer(id, target) { return err(-13); }
        let mut message = Message { sender: scheduler::user_pid(id), len: n, bytes: [0; MSG_BYTES] };
        if !copyin(src, &mut message.bytes[..n]) { return err(EFAULT); }
        let q = &mut self.boxes[target];
        if q.len == MSG_DEPTH {
            if id == target { return err(-11); } // cannot wait for oneself
            self.msg_blocks += 1;
            return Action::Block(send_key(target));
        }
        q.entries[(q.head + q.len) % MSG_DEPTH] = message;
        q.len += 1;
        scheduler::wake_all(recv_key(target));
        ok(n)
    }
    fn recv(&mut self, id: usize, dest: u64, cap: usize, sender: u64) -> Action {
        if cap == 0 || cap > MSG_BYTES { return err(EMSGSIZE); }
        if !vmm::user_access(dest, cap as u64, true) ||
            (sender != 0 && !vmm::user_access(sender, 8, true)) { return err(EFAULT); }
        let q = &mut self.boxes[id];
        if q.len == 0 { self.msg_blocks += 1; return Action::Block(recv_key(id)); }
        let message = q.entries[q.head];
        if message.len > cap { return err(EMSGSIZE); }
        copyout(dest, &message.bytes[..message.len]);
        if sender != 0 { copyout(sender, &message.sender.to_le_bytes()); }
        q.entries[q.head] = Message::EMPTY;
        q.head = (q.head + 1) % MSG_DEPTH;
        q.len -= 1;
        self.messages += 1;
        scheduler::wake_all(send_key(id));
        ok(message.len)
    }
}
fn copyin(src: u64, dest: &mut [u8]) -> bool {
    crate::usercopy::read(src,dest)
}
fn copyout(dest: u64, bytes: &[u8]) {
    // All callers validate the entire destination before mutating any state.
    assert!(crate::usercopy::write(dest,bytes));
}
pub(crate) fn initialize() {
    let s = state();
    s.insert(b"/tmp/shared", Kind::Ram { len: 0, bytes: [0; FILE_BYTES] }).unwrap();
    s.insert(b"/ipc/stream", Kind::Pipe).unwrap();
    debug::write(b"AETHER VFS RAMFS MOUNTS ONLINE\n");
    debug::write(b"AETHER IPC MAILBOX PIPE ONLINE\n");
}
pub(crate) fn install_boot_images(worker: &'static [u8], fault: &'static [u8]) -> Result<(), &'static str> {
    let s = state();
    s.insert(b"/bin/worker", Kind::Rom(worker)).map_err(|_| "worker inode")?;
    s.insert(b"/bin/fault", Kind::Rom(fault)).map_err(|_| "fault inode")?;
    Ok(())
}
pub(crate) fn rom_image(path: &[u8]) -> Option<&'static [u8]> {
    let (mount, name) = resolve(path)?;
    let s = state();
    let index = s.find(mount, name)?;
    match &s.nodes[index].kind { Kind::Rom(bytes) => Some(*bytes), _ => None }
}
pub(crate) fn attach_boot_pipe(id: usize, writer: bool) -> Result<(), &'static str> {
    let fd = state().open(id, b"/ipc/stream", if writer {1} else {0}).map_err(|_| "boot pipe open")?;
    if fd != 0 { return Err("boot pipe FD"); }
    Ok(())
}
pub(crate) fn close_process(id: usize) {
    let s = state();
    for fd in 0..FDS {
        if s.fds[id][fd].is_some() { let _ = s.close(id, fd); }
    }
    s.boxes[id] = Mailbox::empty();
    scheduler::wake_all(send_key(id));
}
pub(crate) fn dispatch(id: usize, number: u64, a: [u64;6]) -> Action {
    let s = state();
    match number {
        9 => {
            if a[1] == 0 || a[1] > 64 { return err(EINVAL); }
            let mut path = [0;64];
            let n = a[1] as usize;
            if !copyin(a[0], &mut path[..n]) { return err(EFAULT); }
            if !crate::security::file_path(id, &path[..n], a[2]) { return err(-13); }
            match s.open(id, &path[..n], a[2]) { Ok(fd) => ok(fd), Err(e) => err(e) }
        }
        10 | 11 => {
            let disk_read=number==10&&s.fds[id].get(a[0]as usize).and_then(|v|*v).is_some_and(|fd|fd.disk.is_some());
            let limit=if disk_read{DISK_IO_MAX}else{IO_MAX};
            if a[2] > limit as u64 { return err(EINVAL); }
            if number == 10 { s.read(id, a[0] as usize, a[1], a[2] as usize) }
            else { s.write(id, a[0] as usize, a[1], a[2] as usize) }
        }
        12 => match s.close(id, a[0] as usize) { Ok(()) => ok(0), Err(e) => err(e) },
        13 => s.send(id, a[0], a[1], a[2] as usize),
        14 => s.recv(id, a[0], a[1] as usize, a[2]),
        25=>{
            let mut p=[0u8;64];
            if a[1]==0||a[1]>64||!copyin(a[0],&mut p[..a[1]as usize])||!vmm::user_access(a[3],64,true){return err(EFAULT);}
            let entry=match s.user_entry(scheduler::user_pid(id),&p[..a[1]as usize],a[2]as usize){Ok(Some(e))=>e,Ok(None)=>return ok(0),Err(e)=>return err(e)};
            let mut b=[0u8;64];b[..4].copy_from_slice(&u32::from(entry.kind).to_le_bytes());b[4..8].copy_from_slice(&(entry.len as u32).to_le_bytes());
            b[8..16].copy_from_slice(&(entry.size as u64).to_le_bytes());b[16..64].copy_from_slice(&entry.name);copyout(a[3],&b);ok(1)
        }
        16..=19=>{
            let mut p=[0u8;64];let mut q=[0u8;64];
            if a[1]==0||a[1]>64||!copyin(a[0],&mut p[..a[1]as usize]){return err(EFAULT);}
            let p=&p[..a[1]as usize];
            if number==18&&(a[3]==0||a[3]>64||!copyin(a[2],&mut q[..a[3]as usize])){return err(EFAULT);}
            let q=&q[..if number==18{a[3]as usize}else{0}];
            match s.mutate(scheduler::user_pid(id),number,p,q,a[2]){Ok(())=>ok(0),Err(e)=>err(e)}
        }
        _ => err(-38),
    }
}
pub(crate) fn finish_boot_exchange() -> Result<(), &'static str> {
    let s = state();
    if s.file_reads == 0 || s.file_writes == 0 { return Err("RAMFS exchange incomplete"); }
    if s.messages == 0 || s.msg_blocks == 0 || s.pipe_reads == 0 {
        return Err("IPC exchange incomplete");
    }
    if s.fds.iter().flatten().any(Option::is_some) || s.boxes.iter().any(|q| q.len != 0) ||
        s.pipe.readers != 0 || s.pipe.writers != 0 || s.pipe.len != 0 {
        return Err("IPC or descriptor leak");
    }
    debug::write(b"AETHER VFS RAMFS FILE IO PASS\n");
    debug::write(b"AETHER IPC MESSAGE BLOCK WAKE PASS\n");
    debug::write(b"AETHER IPC PIPE TRANSFER EOF PASS\n");
    if s.pipe_blocks != 0 { debug::write(b"AETHER IPC PIPE BLOCK WAKE PASS\n"); }
    debug::write(b"AETHER PROCESS FD IPC CLEANUP PASS\n");
    Ok(())
}


/// Read-only trusted desktop snapshot. No borrowed inode data leaves the guard.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct DesktopEntry {
    pub name: [u8;48], pub len: usize, pub size: usize, pub kind: u8,
}
impl DesktopEntry {
    pub const EMPTY: Self = Self { name:[0;48],len:0,size:0,kind:0 };
}
pub(crate) fn desktop_list(mount: usize, out: &mut [DesktopEntry;16]) -> usize {
    let _irq = scheduler::IrqGuard::new();
    let m = match mount { 0=>Mount::Root,1=>Mount::Bin,2=>Mount::Tmp,3=>Mount::Ipc,_=>return 0 };
    let s=state();
    let mut count=0;
    *out=[DesktopEntry::EMPTY;16];
    for n in &s.nodes {
        if n.mount!=m {continue;}
        if n.name[..n.len].contains(&b'/'){continue;}
        let (kind,size)=match &n.kind {
            Kind::Rom(b)=>(1,b.len()),Kind::Ram{len,..}=>(2,*len),Kind::Pipe=>(3,0),Kind::Dir=>(4,0),Kind::Empty=>continue,
        };
        out[count]=DesktopEntry{name:n.name,len:n.len,size,kind};
        count+=1;
    }
    count
}
/// Desktop may read RAMFS only; never consume a pipe or execute an image.
pub(crate) fn desktop_read(path:&[u8],out:&mut [u8])->Option<usize>{
    if path.starts_with(b"/data/"){return crate::datafs::read_file(path,out).ok();}
    if path.starts_with(b"/disk/"){return crate::diskfs::read_at(crate::diskfs::lookup(path).ok()?,0,out).ok();}
    let _irq=scheduler::IrqGuard::new();
    let (mount,name)=resolve(path)?;
    if mount!=Mount::Tmp{return None;}
    let s=state();
    let i=s.find(mount,name)?;
    match &s.nodes[i].kind{
        Kind::Ram{len,bytes}=>{let n=(*len).min(out.len());out[..n].copy_from_slice(&bytes[..n]);Some(n)}
        _=>None,
    }
}


impl State{
    fn perm(n:&Inode,pid:u64,bits:u16)->bool{
        pid==0||if n.owner==pid{(n.mode>>6)&bits==bits}else{n.mode&bits==bits}
    }
    fn parents(&self,name:&[u8],pid:u64,write:bool)->Result<(),i64>{
        let last=name.iter().rposition(|&c|c==b'/');
        for (i,&c) in name.iter().enumerate(){
            if c!=b'/'{continue;}
            let n=self.find(Mount::Tmp,&name[..i]).ok_or(ENOENT)?;
            let node=&self.nodes[n];
            if !matches!(node.kind,Kind::Dir){return Err(-20);}
            let bits=if write&&Some(i)==last{3}else{1};
            if !Self::perm(node,pid,bits){return Err(-13);}
        }Ok(())
    }
    fn create(&mut self,path:&[u8],pid:u64,dir:bool)->Result<usize,i64>{
        let (m,name)=resolve(path).ok_or(EINVAL)?;
        if m!=Mount::Tmp{return Err(EROFS);}
        self.parents(name,pid,true)?;
        if self.find(m,name).is_some(){return Err(-17);}
        let id=self.insert(path,if dir{Kind::Dir}else{Kind::Ram{len:0,bytes:[0;FILE_BYTES]}})?;
        self.nodes[id].owner=pid;self.nodes[id].mode=if dir{0o700}else{0o600};
        Ok(id)
    }
    fn mutate(&mut self,pid:u64,op:u64,path:&[u8],dest:&[u8],mode:u64)->Result<(),i64>{
        if op==16||op==100{return self.create(path,pid,op==16).map(|_|());}
        let (mount,name)=resolve(path).ok_or(EINVAL)?;
        if mount!=Mount::Tmp{return Err(EROFS);}
        if name==b"shared"{return Err(-13);} // protected boot IPC file
        let i=self.find(mount,name).ok_or(ENOENT)?;
        if pid!=0&&self.nodes[i].owner!=pid{return Err(-13);}
        self.parents(name,pid,op!=19)?;
        if op==19{
            if mode&!0o777!=0{return Err(EINVAL);}
            self.nodes[i].mode=mode as u16;return Ok(());
        }
        let dir=matches!(self.nodes[i].kind,Kind::Dir);
        let descendant=|node:&Inode|node.mount==Mount::Tmp&&!matches!(node.kind,Kind::Empty)&&
            node.len>name.len()&&node.name[..name.len()]==*name&&node.name[name.len()]==b'/';
        if op==17{
            if dir&&self.nodes.iter().any(descendant){return Err(-39);}
            if self.fds.iter().flatten().flatten().any(|fd|fd.disk.is_none()&&fd.inode==i){return Err(-16);}
            self.nodes[i]=Inode::empty();return Ok(());
        }
        if op!=18{return Err(EINVAL);}
        let (m,target)=resolve(dest).ok_or(EINVAL)?;
        if m!=Mount::Tmp{return Err(EROFS);}
        if target==name{return Ok(());}
        if self.find(m,target).is_some(){return Err(-17);}
        self.parents(target,pid,true)?;
        if target.starts_with(name)&&target.get(name.len())==Some(&b'/'){return Err(EINVAL);}
        // Preflight entire subtree; existing open descriptors retain inode identity.
        for (j,n) in self.nodes.iter().enumerate(){
            if j!=i&&!descendant(n){continue;}
            let suffix=&n.name[name.len()..n.len];
            if target.len()+suffix.len()>48{return Err(-36);}
            let mut next=[0u8;48];next[..target.len()].copy_from_slice(target);
            next[target.len()..target.len()+suffix.len()].copy_from_slice(suffix);
            if self.find(m,&next[..target.len()+suffix.len()]).is_some(){return Err(-17);}
        }
        for (j,n) in self.nodes.iter_mut().enumerate(){
            if j!=i&&!descendant(n){continue;}
            let suffix=&n.name[name.len()..n.len];let mut next=[0u8;48];
            next[..target.len()].copy_from_slice(target);next[target.len()..target.len()+suffix.len()].copy_from_slice(suffix);
            n.len=target.len()+suffix.len();n.name=next;
        }Ok(())
    }
}
pub(crate) fn desktop_mutate(op:u64,path:&[u8],dest:&[u8],mode:u64)->Result<(),i64>{
    let _g=scheduler::IrqGuard::new();state().mutate(0,op,path,dest,mode)
}
pub(crate) fn list_path(path:&[u8],out:&mut[DesktopEntry;16])->Result<usize,&'static str>{
    *out=[DesktopEntry::EMPTY;16];
    if path==b"/data"||path==b"/data/"{return crate::datafs::list(out);}
    if path==b"/disk"||path.starts_with(b"/disk/"){
        let mut entries=[crate::diskfs::Entry::EMPTY;16];let n=crate::diskfs::list(path,&mut entries)?;
        for (dst,e) in out.iter_mut().zip(&entries[..n]){
            dst.name[..e.len].copy_from_slice(&e.name[..e.len]);dst.len=e.len;dst.size=e.file.size as usize;dst.kind=if e.file.dir{4}else{5};
        }return Ok(n);
    }
    if let Some(m)=[b"/" as &[u8],b"/bin",b"/tmp",b"/ipc"].iter().position(|p|*p==path){return Ok(desktop_list(m,out));}
    let _g=scheduler::IrqGuard::new();let s=state();
    let (m,name)=resolve(path).ok_or("invalid directory path")?;
    if m!=Mount::Tmp{return Err("directory absent");}
    let i=s.find(m,name).ok_or("directory absent")?;
    if !matches!(s.nodes[i].kind,Kind::Dir){return Err("not a directory");}
    let mut count=0;
    for n in &s.nodes{
        if n.mount!=m||matches!(n.kind,Kind::Empty){continue;}
        let Some(tail)=n.name[..n.len].strip_prefix(name).and_then(|p|p.strip_prefix(b"/"))else{continue;};
        if tail.is_empty()||tail.contains(&b'/'){continue;}
        let e=&mut out[count];e.name[..tail.len()].copy_from_slice(tail);e.len=tail.len();
        (e.kind,e.size)=match &n.kind{Kind::Dir=>(4,0),Kind::Ram{len,..}=>(2,*len),_=>(0,0)};
        count+=1;
    }Ok(count)
}


impl State{
    fn user_entry(&self,pid:u64,path:&[u8],index:usize)->Result<Option<DesktopEntry>,i64>{
        if path.eq_ignore_ascii_case(b"/disk/apps")||path.get(..11).is_some_and(|p|p.eq_ignore_ascii_case(b"/disk/apps/")){
            let mut entries=[crate::diskfs::Entry::EMPTY;16];
            let n=crate::diskfs::list(path,&mut entries).map_err(|_|-5i64)?;
            if index>=n{return Ok(None);}
            let e=entries[index];let mut d=DesktopEntry::EMPTY;
            d.name[..e.len].copy_from_slice(&e.name[..e.len]);d.len=e.len;d.size=e.file.size as usize;d.kind=if e.file.dir{4}else{5};return Ok(Some(d));
        }
        let prefix=if path==b"/tmp"{&b""[..]}else{
            let (m,name)=resolve(path).ok_or(EINVAL)?;
            if m!=Mount::Tmp{return Err(-13);}
            self.parents(name,pid,false)?;
            let node=&self.nodes[self.find(m,name).ok_or(ENOENT)?];
            if !matches!(node.kind,Kind::Dir){return Err(-20);}
            if !Self::perm(node,pid,5){return Err(-13);}
            name
        };
        let mut count=0;
        for n in &self.nodes{
            if n.mount!=Mount::Tmp||matches!(n.kind,Kind::Empty){continue;}
            let name=&n.name[..n.len];
            let tail=if prefix.is_empty(){name}else{
                let Some(v)=name.strip_prefix(prefix).and_then(|p|p.strip_prefix(b"/"))else{continue;};v
            };
            if tail.is_empty()||tail.contains(&b'/'){continue;}
            if count!=index{count+=1;continue;}
            let mut e=DesktopEntry::EMPTY;e.name[..tail.len()].copy_from_slice(tail);e.len=tail.len();
            (e.kind,e.size)=match &n.kind{Kind::Dir=>(4,0),Kind::Ram{len,..}=>(2,*len),_=>return Err(EINVAL)};
            return Ok(Some(e));
        }
        Ok(None)
    }
}
pub(crate) fn desktop_write(path:&[u8],data:&[u8])->Result<(),i64>{
    if path.starts_with(b"/data/"){return crate::datafs::create(path,data).map_err(|_|-5i64);}
    let _g=scheduler::IrqGuard::new();
    let (m,name)=resolve(path).ok_or(EINVAL)?;
    if m!=Mount::Tmp{return Err(EROFS);}
    if name==b"shared"{return Err(-13);}
    if data.len()>FILE_BYTES{return Err(ENOSPC);}
    let s=state();let i=s.find(m,name).ok_or(ENOENT)?;
    match &mut s.nodes[i].kind{
        Kind::Ram{len,bytes}=>{bytes.fill(0);bytes[..data.len()].copy_from_slice(data);*len=data.len();Ok(())}
        _=>Err(-21),
    }
}


// Trusted shell calls with interrupts disabled across spawn and publication.
// The prompt is a private RAMFS file, never a global writable mailbox.
fn ai_path(pid:u64,out:&mut[u8;32])->usize{
    let prefix=b"/tmp/ai";
    out[..prefix.len()].copy_from_slice(prefix);
    let mut digits=[0u8;20];let mut n=pid;let mut i=digits.len();
    loop{i-=1;digits[i]=b'0'+(n%10)as u8;n/=10;if n==0{break;}}
    let end=prefix.len()+digits.len()-i;
    out[prefix.len()..end].copy_from_slice(&digits[i..]);end
}
pub(crate) fn stage_ai_prompt(pid:u64,gpu:bool,prompt:&[u8])->Result<(),i64>{
    let _g=scheduler::IrqGuard::new();
    if pid==0||prompt.is_empty()||prompt.len()>88{return Err(EINVAL);}
    let mut path=[0;32];let n=ai_path(pid,&mut path);
    let s=state();let i=s.create(&path[..n],pid,false)?;
    s.nodes[i].mode=0o400;
    if let Kind::Ram{len,bytes}=&mut s.nodes[i].kind{
        bytes[0]=u8::from(gpu);bytes[1..1+prompt.len()].copy_from_slice(prompt);
        *len=1+prompt.len();Ok(())
    }else{Err(EINVAL)}
}
pub(crate) fn release_ai_prompt(pid:u64){
    let _g=scheduler::IrqGuard::new();
    let mut path=[0;32];let n=ai_path(pid,&mut path);
    let s=state();
    if let Some((m,name))=resolve(&path[..n]){
        if let Some(i)=s.find(m,name){
            if s.nodes[i].owner==pid{let _=s.mutate(0,17,&path[..n],b"",0);}
        }
    }
}
