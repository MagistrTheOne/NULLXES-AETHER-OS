//! STAGE 03.4: bounded x86_64 four-level virtual memory manager.
//! The STAGE 03.2 loader identity-maps its 384-page page-table arena.
//! This BSP-only mapper reuses that arena and never reclaims its pages.
use core::{arch::asm, ptr, sync::atomic::{AtomicU64, Ordering}};
static ARENA_ROOT: AtomicU64 = AtomicU64::new(0);
use crate::{cpu::instructions::read_cr3, memory};

const PAGE: u64 = 4096;
const ARENA: usize = 384;
const P: u64 = 1;
const RW: u64 = 2;
const HUGE: u64 = 1 << 7;
const NX: u64 = 1 << 63;
const ADDR: u64 = 0x000f_ffff_ffff_f000;
const DYNAMIC:u64=1<<9;
const SHARED:u64=1<<10;
const FILE_MAP:u64=1<<11;
// A single 1 GiB user PD; leaf PT pages allocated only as mappings need them.
const USER_PTS:usize=512;
const USER_PAGES:usize=USER_PTS*512;
const BUFFER_FIRST:usize=512;
const MAX_ANON:usize=65536; // 256 MiB private resident quota
const MAX_REQUEST:usize=8192; // at most 32 MiB eager zeroing per syscall
const MAX_FILE_REQUEST:u64=64*1024;
const MAX_SHARED:usize=1024;
pub(crate) const USER_BYTES:u64=USER_PAGES as u64*PAGE;
pub(crate) const HEAP_START: u64 = 0x4000_0000;
pub(crate) const HEAP_PAGES: usize = 256;

pub(crate) struct Mapper { root: u64, used: [bool; ARENA] }

fn slot(va: u64, shift: u32) -> usize { ((va >> shift) & 511) as usize }

impl Mapper {
    fn inside(&self, pa: u64) -> bool {
        pa >= self.root && pa < self.root + ARENA as u64 * PAGE && pa & (PAGE - 1) == 0
    }
    // SAFETY: caller guarantees the table belongs to the identity-mapped arena.
    unsafe fn read(table: u64, i: usize) -> u64 {
        unsafe { ptr::read_volatile((table as *const u64).add(i)) }
    }
    // SAFETY: caller guarantees exclusive ownership of a mapped table.
    unsafe fn write(table: u64, i: usize, value: u64) {
        unsafe { ptr::write_volatile((table as *mut u64).add(i), value) }
    }
    // SAFETY: called on BSP, with loader-owned identity-mapped page tables.
    pub(crate) unsafe fn initialize() -> Result<Self, &'static str> {
        let root = unsafe { read_cr3() } & ADDR;
        if root == 0 || root.checked_add(ARENA as u64 * PAGE).is_none() {
            return Err("invalid CR3 arena");
        }
        let mut mapper = Self { root, used: [false; ARENA] };
        unsafe { mapper.mark(root, 4)? };
        ARENA_ROOT.store(root, Ordering::Relaxed);
        Ok(mapper)
    }
    unsafe fn mark(&mut self, table: u64, level: u8) -> Result<(), &'static str> {
        if !self.inside(table) { return Err("foreign page table"); }
        let n = ((table - self.root) / PAGE) as usize;
        if self.used[n] { return Ok(()); }
        self.used[n] = true;
        if level == 1 { return Ok(()); }
        for i in 0..512 {
            let value = unsafe { Self::read(table, i) };
            if value & P == 0 { continue; }
            if value & HUGE != 0 { return Err("huge page unsupported"); }
            unsafe { self.mark(value & ADDR, level - 1)? };
        }
        Ok(())
    }
    fn new_table(&mut self) -> Result<u64, &'static str> {
        let n = (1..ARENA).find(|&n| !self.used[n]).ok_or("table arena exhausted")?;
        self.used[n] = true;
        let pa = self.root + n as u64 * PAGE;
        // SAFETY: the loader identity-maps the entire arena, including unused pages.
        unsafe { ptr::write_bytes(pa as *mut u8, 0, PAGE as usize) };
        Ok(pa)
    }
    pub(crate) fn map_page(&mut self, va: u64, pa: u64) -> Result<(), &'static str> {
        self.map_kernel_leaf(va, pa, RW | NX)
    }
    /// Map supervisor-only uncached MMIO. Must precede process root cloning.
    pub(crate) fn map_mmio(&mut self, va: u64, pa: u64) -> Result<(), &'static str> {
        let lo: u32;
        let hi: u32;
        unsafe { asm!("rdmsr", in("ecx") 0x277u32, out("eax") lo, out("edx") hi,
            options(nomem, nostack, preserves_flags)); }
        let pat = u64::from(lo) | (u64::from(hi) << 32);
        let index = (0..8).find(|&i| (pat >> (8*i)) & 0xff == 0).ok_or("no UC PAT entry")? as u64;
        let cache = ((index & 1) << 3) | ((index & 2) << 3) | ((index & 4) << 5);
        self.map_kernel_leaf(va, pa, RW | NX | cache)
    }
    pub(crate) fn physical(&self, va: u64) -> Option<u64> {
        let mut table = self.root;
        for shift in [39, 30, 21, 12] {
            if !self.inside(table) { return None; }
            let entry = unsafe { Self::read(table, slot(va, shift)) };
            if entry & P == 0 || (shift != 12 && entry & HUGE != 0) { return None; }
            table = entry & ADDR;
        }
        Some(table | (va & (PAGE-1)))
    }
    fn map_kernel_leaf(&mut self, va: u64, pa: u64, flags: u64) -> Result<(), &'static str> {
        if va < PAGE || va >= (1u64 << 47) || va & (PAGE - 1) != 0
            || pa == 0 || pa >= (1u64 << 52) || pa & (PAGE - 1) != 0 {
            return Err("invalid mapping");
        }
        let mut table = self.root;
        for shift in [39, 30, 21] {
            let i = slot(va, shift);
            let mut value = unsafe { Self::read(table, i) };
            if value & P == 0 {
                let child = self.new_table()?;
                value = child | P | RW;
                unsafe { Self::write(table, i, value) };
            } else if value & HUGE != 0 { return Err("huge page conflict"); }
            table = value & ADDR;
            if !self.inside(table) { return Err("foreign page table"); }
        }
        let i = slot(va, 12);
        if unsafe { Self::read(table, i) } & P != 0 { return Err("already mapped"); }
        unsafe {
            Self::write(table, i, pa | P | flags);
            asm!("invlpg [{}]", in(reg) va, options(nostack, preserves_flags));
        }
        Ok(())
    }
    // Only unmap addresses owned by the VMM heap, not loader mappings.
    #[allow(dead_code)]
    pub(crate) fn unmap_heap_page(&mut self, va: u64) -> Result<u64, &'static str> {
        if va < HEAP_START || va >= HEAP_START + HEAP_PAGES as u64 * PAGE
            || va & (PAGE - 1) != 0 { return Err("not a heap page"); }
        let mut table = self.root;
        for shift in [39, 30, 21] {
            let value = unsafe { Self::read(table, slot(va, shift)) };
            if value & P == 0 || value & HUGE != 0 { return Err("not mapped"); }
            table = value & ADDR;
            if !self.inside(table) { return Err("foreign page table"); }
        }
        let i = slot(va, 12);
        let value = unsafe { Self::read(table, i) };
        if value & P == 0 { return Err("not mapped"); }
        unsafe {
            Self::write(table, i, 0);
            asm!("invlpg [{}]", in(reg) va, options(nostack, preserves_flags));
        }
        Ok(value & ADDR)
    }

    /// Called only for a dedicated loader-backed stack guard page before
    /// any persistent process roots are created. Do not free its loader frame.
    pub(crate) fn protect_stack_guard(&mut self,va:u64)->Result<(),&'static str>{
        if va&4095!=0||va<PAGE||va>=1u64<<47||
            (unsafe{read_cr3()}&ADDR)!=self.root||crate::cpu::instructions::read_rflags()&0x200!=0{
            return Err("invalid stack guard contract");
        }
        let mut table=self.root;
        for shift in [39,30,21]{
            let entry=unsafe{Self::read(table,slot(va,shift))};
            if entry&P==0||entry&(HUGE|4)!=0{return Err("invalid stack guard ancestor");}
            table=entry&ADDR;if !self.inside(table){return Err("foreign stack table");}
        }
        let i=slot(va,12);let entry=unsafe{Self::read(table,i)};
        if entry&(P|RW|NX)!=P|RW|NX||entry&4!=0{return Err("invalid stack guard leaf");}
        unsafe{Self::write(table,i,0);asm!("invlpg [{}]",in(reg)va,options(nostack,preserves_flags));}
        Ok(())
    }
    /// Seal the dedicated low AP trampoline page before the first SIPI.
    /// No writable/executable alias is installed. Keep it reserved forever.
    pub(crate) fn seal_ap_code(&mut self,va:u64)->Result<(),&'static str>{
        if va<PAGE||va>0xfe000||va&4095!=0||
            (unsafe{read_cr3()}&ADDR)!=self.root||crate::cpu::instructions::read_rflags()&0x200!=0{
            return Err("AP code page contract");
        }
        let mut table=self.root;
        for shift in [39,30,21]{
            let entry=unsafe{Self::read(table,slot(va,shift))};
            if entry&P==0||entry&(HUGE|4)!=0{return Err("AP code ancestor");}
            table=entry&ADDR;if !self.inside(table){return Err("AP code table");}
        }
        let i=slot(va,12);let entry=unsafe{Self::read(table,i)};
        if entry&ADDR!=va||entry&(P|RW|NX|4)!=(P|RW|NX){return Err("AP code leaf");}
        unsafe{Self::write(table,i,entry&!(RW|NX));asm!("invlpg [{}]",in(reg)va,options(nostack,preserves_flags));}
        Ok(())
    }
    /// Called only after AP has reached permanent Rust code and tables.
    /// Caller must obtain an AP TLB acknowledgement before reporting success.
    pub(crate) fn retire_ap_code(&mut self,va:u64)->Result<(),&'static str>{
        if va<PAGE||va>0xfe000||va&4095!=0||
            (unsafe{read_cr3()}&ADDR)!=self.root||crate::cpu::instructions::read_rflags()&0x200!=0{
            return Err("AP retirement contract");
        }
        let mut table=self.root;
        for shift in [39,30,21]{
            let entry=unsafe{Self::read(table,slot(va,shift))};
            if entry&P==0||entry&(HUGE|4)!=0{return Err("AP retire ancestor");}
            table=entry&ADDR;if !self.inside(table){return Err("AP retire table");}
        }
        let i=slot(va,12);let entry=unsafe{Self::read(table,i)};
        if entry&ADDR!=va||entry&(P|RW|NX|4)!=P{return Err("AP retire leaf");}
        unsafe{Self::write(table,i,entry|NX);asm!("invlpg [{}]",in(reg)va,options(nostack,preserves_flags));}
        Ok(())
    }
    pub(crate) fn map_heap(&mut self) -> Result<(), &'static str> {
        for i in 0..HEAP_PAGES {
            let pa = memory::allocate_frame().ok_or("out of physical frames")?;
            if let Err(reason) = self.map_page(HEAP_START + i as u64 * PAGE, pa) {
                let _ = memory::free_frame(pa);
                return Err(reason);
            }
        }
        Ok(())
    }
}


/// Validate every page of a bounded user range against the active page tables.
/// Only the reserved user region is accepted. All levels must be present and
/// user-accessible, and writable for copyout. No huge pages. BSP/IF=0 only,
/// with no concurrent page-table mutations or SMAP in this bootstrap.
pub(crate) fn user_access(address: u64, length: u64, writable: bool) -> bool {
    if length == 0 { return true; }
    let Some(end) = address.checked_add(length - 1) else { return false; };
    let base = crate::user::USER_BASE;
    if address < base || end >= base + USER_BYTES { return false; }
    let root = unsafe { read_cr3() } & ADDR;
    let arena = ARENA_ROOT.load(Ordering::Relaxed);
    if arena == 0 { return false; }
    let need = P | 4 | if writable { RW } else { 0 };
    let mut va = address & !(PAGE - 1);
    loop {
        let mut table = root;
        for shift in [39, 30, 21, 12] {
            if table < arena || table >= arena + ARENA as u64 * PAGE { return false; }
            let entry = unsafe { Mapper::read(table, slot(va, shift)) };
            if entry & need != need || (shift != 12 && entry & HUGE != 0) { return false; }
            table = entry & ADDR;
        }
        if va >= end & !(PAGE - 1) { return true; }
        va += PAGE;
    }
}

/// An address space owns its private root and bounded user page tables from
/// the identity-mapped arena, plus PMM-owned leaf frames. Kernel mappings
/// are borrowed, never reclaimed by this object. No cloning of ownership.
pub(crate) struct AddressSpace {
    root: u64,
    tables: [u64; 3+USER_PTS],
    kernel_root: u64,
}
impl AddressSpace {
    pub(crate) fn root(&self) -> u64 { self.root }
    fn require_kernel(&self) -> Result<(), &'static str> {
        if unsafe { read_cr3() } & ADDR != self.kernel_root ||
            crate::cpu::instructions::read_rflags() & 0x200 != 0 {
            return Err("address space mutation requires kernel CR3 and IF=0");
        }
        Ok(())
    }
    /// Execute a synchronous kernel closure under this address space.
    /// Shared supervisor mappings keep kernel code, stack and arena reachable.
    /// Caller must not enable interrupts or retain user pointers after return.
    pub(crate) unsafe fn with_active<R>(&self, f: impl FnOnce() -> R) -> Result<R, &'static str> {
        self.require_kernel()?;
        let _restore = RootGuard(self.kernel_root);
        unsafe { load_root(self.root); }
        Ok(f())
    }
}
struct RootGuard(u64);
impl Drop for RootGuard {
    fn drop(&mut self) { unsafe { load_root(self.0); } }
}
pub(crate) unsafe fn load_root(root: u64) {
    // PCID and global pages are disabled by loader contract.
    unsafe { asm!("mov cr3, {}", in(reg) root, options(nostack, preserves_flags)); }
}
impl Mapper {
    pub(crate) fn create_space(&mut self) -> Result<AddressSpace, &'static str> {
        if unsafe { read_cr3() } & ADDR != self.root ||
            crate::cpu::instructions::read_rflags() & 0x200 != 0 {
            return Err("create requires kernel root and IF=0");
        }
        let user_slot = slot(crate::user::USER_BASE, 39);
        if unsafe { Self::read(self.root, user_slot) } & P != 0 {
            return Err("kernel root has user branch");
        }
        for i in 0..512 {
            let entry = unsafe { Self::read(self.root, i) };
            if entry & (P | 4) == P | 4 { return Err("unexpected shared user branch"); }
        }
        let mut tables = [0; 3+USER_PTS];
        for n in 0..4 {
            match self.new_table() {
                Ok(pa) => tables[n] = pa,
                Err(e) => {
                    for &pa in &tables[..n] { self.release_table(pa); }
                    return Err(e);
                }
            }
        }
        unsafe {
            ptr::copy_nonoverlapping(self.root as *const u64, tables[0] as *mut u64, 512);
            Self::write(tables[0], user_slot, tables[1] | P | RW | 4);
            Self::write(tables[1], slot(crate::user::USER_BASE, 30), tables[2] | P | RW | 4);
            Self::write(tables[2],slot(crate::user::USER_BASE,21),tables[3]|P|RW|4);
        }
        Ok(AddressSpace { root: tables[0], tables, kernel_root: self.root })
    }
    fn release_table(&mut self, pa: u64) {
        let n = ((pa - self.root) / PAGE) as usize;
        assert!(n > 0 && n < ARENA && self.used[n]);
        unsafe { ptr::write_bytes(pa as *mut u8, 0, PAGE as usize); }
        self.used[n] = false;
    }
    pub(crate) fn populate(&mut self, space: &mut AddressSpace, va: u64,
                           data: &[u8], executable: bool) -> Result<(), &'static str> {
        self.populate_permissions(space, va, data, !executable, executable)
    }
    pub(crate) fn populate_permissions(&mut self, space: &mut AddressSpace, va: u64,
        data: &[u8], writable: bool, executable: bool) -> Result<(), &'static str> {
        space.require_kernel()?;
        if writable && executable { return Err("W+X mapping"); }
        if space.kernel_root != self.root || va < crate::user::USER_BASE ||
            va >= crate::user::USER_BASE + 0x20_0000 || va & (PAGE-1) != 0 ||
            data.len() > PAGE as usize { return Err("invalid private mapping"); }
        let i = slot(va, 12);
        if space.entry(i)&P!=0 { return Err("private VA already mapped"); }
        let pa = memory::allocate_user_frame().ok_or("private frame exhausted")?;
        unsafe { Self::write(space.tables[3], i, pa | P | RW | 4 | NX); }
        // Temporarily activate the new root to zero and populate its leaf.
        // No users execute until the staging page has been sealed.
        unsafe {
            space.with_active(|| {
                crate::usercopy::zero_raw(va as *mut u8, PAGE as usize);
                if !data.is_empty(){crate::usercopy::copy_raw(data.as_ptr(), va as *mut u8, data.len());}
                if !writable {
                    Self::write(space.tables[3], i, pa | P | 4 | if executable { 0 } else { NX });
                    asm!("invlpg [{}]", in(reg) va, options(nostack, preserves_flags));
                }
            })?;
        }
        Ok(())
    }
    /// Consume ownership; never free active roots or shared kernel mappings.
    pub(crate) fn destroy_space(&mut self, space: AddressSpace) -> Result<(), &'static str> {
        space.require_kernel()?;
        if space.kernel_root != self.root { return Err("foreign address space"); }
        // Current CR3 is kernel root, so private translations are flushed.
        for p in 0..USER_PTS {
            if space.tables[3+p]==0{continue;}
            for i in p*512..(p+1)*512{
                let entry=space.entry(i);
                if entry&P!=0{
                    space.set_entry(i,0);let pa=entry&ADDR;
                    if entry&SHARED!=0{crate::shared::release_mapping(pa)?;}else{memory::free_frame(pa)?;}
                }
            }
        }
        for &pa in space.tables.iter().rev(){if pa!=0{self.release_table(pa);}}
        Ok(())
    }
    pub(crate) fn arena_used(&self) -> usize { self.used.iter().filter(|&&v| v).count() }
}


impl AddressSpace{
    fn active(&self)->bool{
        (unsafe{read_cr3()}&ADDR)==self.root&&crate::cpu::instructions::read_rflags()&0x200==0
    }
    fn entry(&self,i:usize)->u64{
        assert!(i<USER_PAGES);
        let pt=self.tables[3+i/512];if pt==0{0}else{unsafe{Mapper::read(pt,i%512)}}
    }
    fn set_entry(&self,i:usize,value:u64){
        assert!(i<USER_PAGES);
        let pt=self.tables[3+i/512];assert!(pt!=0);unsafe{Mapper::write(pt,i%512,value);}
    }
    fn va(i:usize)->u64{crate::user::USER_BASE+i as u64*PAGE}
    fn invalidate(i:usize){
        unsafe{asm!("invlpg [{}]",in(reg)Self::va(i),options(nostack,preserves_flags));}
    }
    fn count(&self,kind:u64)->usize{
        let mut n=0;
        for p in 1..USER_PTS{
            let pt=self.tables[3+p];if pt==0{continue;}
            for i in 0..512{let e=unsafe{Mapper::read(pt,i)};if e&P!=0&&e&kind!=0{n+=1;}}
        }n
    }
    fn find_run(&self,n:usize)->Option<usize>{
        if n==0||n>USER_PAGES-BUFFER_FIRST{return None;}
        let mut run=0;
        for p in 1..USER_PTS{
            if self.tables[3+p]==0{
                if run+512>=n{return Some(p*512-run);}
                run+=512;continue;
            }
            for i in p*512..(p+1)*512{
                if self.entry(i)&P==0{run+=1;if run==n{return Some(i+1-n);}}
                else{run=0;}
            }
        }None
    }
    fn reclaim_empty(&mut self,mapper:&mut Mapper,first:usize,n:usize){
        if n==0{return;}
        for p in (first/512).max(1)..=(first+n-1)/512{
            let pt=self.tables[3+p];if pt==0{continue;}
            if (0..512).any(|i|unsafe{Mapper::read(pt,i)}&P!=0){continue;}
            unsafe{Mapper::write(self.tables[2],slot(crate::user::USER_BASE,21)+p,0);}
            Self::invalidate(p*512);
            self.tables[3+p]=0;mapper.release_table(pt);
        }
    }
    fn ensure_range(&mut self,mapper:&mut Mapper,first:usize,n:usize)->Result<(),i64>{
        if !self.active()||mapper.root!=self.kernel_root{return Err(-13);}
        if n==0||first<BUFFER_FIRST||first.checked_add(n).is_none_or(|v|v>USER_PAGES){return Err(-22);}
        for p in first/512..=(first+n-1)/512{
            if self.tables[3+p]!=0{continue;}
            let pt=match mapper.new_table(){Ok(v)=>v,Err(_)=>{self.reclaim_empty(mapper,first,n);return Err(-12);}};
            self.tables[3+p]=pt;
            unsafe{Mapper::write(self.tables[2],slot(crate::user::USER_BASE,21)+p,pt|P|RW|4);}
            Self::invalidate(p*512);
        }Ok(())
    }
    /// Registry owns each frame; all aliases remain RW/NX. Preflight every
    /// mapping before installing any PTE. No frame is freed by detach itself.
    pub(crate) fn attach_shared(&mut self,mapper:&mut Mapper,frames:&[u64],zero:bool)->Result<u64,i64>{
        if !self.active(){return Err(-13);}
        let n=frames.len();
        if n==0||n>256||frames.iter().any(|&p|p==0||p&4095!=0||p&!ADDR!=0){return Err(-22);}
        if self.count(SHARED)+n>MAX_SHARED{return Err(-12);}
        for i in BUFFER_FIRST..USER_PAGES{
            let e=self.entry(i);
            if e&(P|SHARED)==P|SHARED&&frames.contains(&(e&ADDR)){return Err(-17);}
        }
        let first=self.find_run(n).ok_or(-12i64)?;self.ensure_range(mapper,first,n)?;
        for (off,&pa) in frames.iter().enumerate(){
            let i=first+off;
            self.set_entry(i,pa|P|RW|4|NX|SHARED);Self::invalidate(i);
            if zero{unsafe{crate::usercopy::zero_raw(Self::va(i)as *mut u8,PAGE as usize);}}
        }
        Ok(Self::va(first))
    }
    pub(crate) fn detach_shared(&mut self,mapper:&mut Mapper,frames:&[u64])->Result<(),i64>{
        if !self.active(){return Err(-13);}
        if frames.is_empty()||frames.len()>256{return Err(-22);}
        let first=(BUFFER_FIRST..USER_PAGES).find(|&i|self.entry(i)&(ADDR|P|SHARED)==frames[0]|P|SHARED).ok_or(-9i64)?;
        if first+frames.len()>USER_PAGES{return Err(-9);}
        for (off,&pa) in frames.iter().enumerate(){
            if self.entry(first+off)&(ADDR|P|SHARED)!=pa|P|SHARED{return Err(-9);}
        }
        for i in first..first+frames.len(){self.set_entry(i,0);Self::invalidate(i);}
        self.reclaim_empty(mapper,first,frames.len());Ok(())
    }
    /// Eager anonymous mappings, physically scattered but virtually contiguous.
    /// The low 2 MiB remains reserved for the existing ELF and stack ABI.
    pub(crate) fn mmap(&mut self,mapper:&mut Mapper,bytes:u64)->Result<u64,i64>{
        if !self.active(){return Err(-13);}
        if bytes==0||bytes>MAX_REQUEST as u64*PAGE{return Err(-22);}
        let n=bytes.div_ceil(PAGE)as usize;
        if self.count(DYNAMIC|FILE_MAP)+n>MAX_ANON{return Err(-12);}
        let first=self.find_run(n).ok_or(-12i64)?;self.ensure_range(mapper,first,n)?;
        for i in first..first+n{
            let Some(pa)=memory::allocate_user_frame()else{
                self.release_dynamic(first,i-first);self.reclaim_empty(mapper,first,n);return Err(-12);
            };
            self.set_entry(i,pa|P|RW|4|NX|DYNAMIC);Self::invalidate(i);
            unsafe{crate::usercopy::zero_raw(Self::va(i)as *mut u8,PAGE as usize);}
        }
        Ok(Self::va(first))
    }
    /// Eager, private, read-only snapshot of a bounded file range. This is
    /// not demand paging; no filesystem work occurs in a page fault handler.
    pub(crate) fn map_file(&mut self,mapper:&mut Mapper,file:crate::diskfs::File,offset:u64,bytes:u64)->Result<u64,i64>{
        if !self.active(){return Err(-13);}
        if file.dir||bytes==0||bytes>MAX_FILE_REQUEST||offset.checked_add(bytes).is_none_or(|v|v>u64::from(file.size)){return Err(-22);}
        let n=bytes.div_ceil(PAGE)as usize;
        if self.count(DYNAMIC|FILE_MAP)+n>MAX_ANON{return Err(-12);}
        let first=self.find_run(n).ok_or(-12i64)?;self.ensure_range(mapper,first,n)?;
        let mut buf=[0u8;PAGE as usize];
        for i in first..first+n{
            let delta=(i-first)as u64*PAGE;let len=(bytes-delta).min(PAGE)as usize;
            if !matches!(crate::diskfs::read_at(file,(offset+delta)as usize,&mut buf[..len]),Ok(got) if got==len){
                self.release_dynamic(first,i-first);self.reclaim_empty(mapper,first,n);return Err(-5);
            }
            let Some(pa)=memory::allocate_user_frame()else{
                self.release_dynamic(first,i-first);self.reclaim_empty(mapper,first,n);return Err(-12);
            };
            let va=Self::va(i);self.set_entry(i,pa|P|RW|4|NX|FILE_MAP);Self::invalidate(i);
            unsafe{crate::usercopy::zero_raw(va as *mut u8,PAGE as usize);crate::usercopy::copy_raw(buf.as_ptr(),va as *mut u8,len);}
            self.set_entry(i,pa|P|4|NX|FILE_MAP);Self::invalidate(i);
        }
        Ok(Self::va(first))
    }
    fn release_dynamic(&mut self,first:usize,n:usize){
        for i in first..first+n{
            let entry=self.entry(i);let pa=entry&ADDR;
            if entry&FILE_MAP!=0{self.set_entry(i,entry|RW);Self::invalidate(i);}
            unsafe{crate::usercopy::zero_raw(Self::va(i)as *mut u8,PAGE as usize);}
            self.set_entry(i,0);Self::invalidate(i);
            memory::free_frame(pa).expect("dynamic frame ownership");
        }
    }
    pub(crate) fn munmap(&mut self,mapper:&mut Mapper,va:u64,bytes:u64)->Result<u64,i64>{
        if !self.active(){return Err(-13);}
        if va&4095!=0||bytes==0||bytes>MAX_REQUEST as u64*PAGE||va<crate::user::USER_BASE{return Err(-22);}
        let first=((va-crate::user::USER_BASE)/PAGE)as usize;
        let n=bytes.div_ceil(PAGE)as usize;
        if first<BUFFER_FIRST||first.checked_add(n).is_none_or(|end|end>USER_PAGES)||
            !(first..first+n).all(|i|{let e=self.entry(i);e&P!=0&&e&SHARED==0&&e&(DYNAMIC|FILE_MAP)!=0}){return Err(-22);}
        self.release_dynamic(first,n);self.reclaim_empty(mapper,first,n);Ok(0)
    }

}
