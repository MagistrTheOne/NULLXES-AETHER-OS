//! Static ELF64 ET_EXEC loader, no interpreter, relocations or TLS.
use crate::{memory::vmm::{Mapper, AddressSpace}, user::USER_BASE};
const PAGE: u64 = 4096;
const END: u64 = USER_BASE + 0x20_0000;
const STACK_PAGES:u64=4;
const DISK_STACK_PAGES:u64=16;
pub(crate) struct Loaded { pub space: AddressSpace, pub entry: u64, pub stack: u64 }
fn u16at(b: &[u8], p: usize) -> u16 { u16::from_le_bytes([b[p], b[p+1]]) }
fn u32at(b: &[u8], p: usize) -> u32 { u32::from_le_bytes(b[p..p+4].try_into().unwrap()) }
fn u64at(b: &[u8], p: usize) -> u64 { u64::from_le_bytes(b[p..p+8].try_into().unwrap()) }
#[derive(Clone, Copy)]
struct Segment { offset: u64, va: u64, file: u64, mem: u64, flags: u32 }
const EMPTY: Segment = Segment { offset: 0, va: 0, file: 0, mem: 0, flags: 0 };

pub(crate) fn load(mapper:&mut Mapper,bytes:&[u8])->Result<Loaded,&'static str>{
    load_at(mapper,bytes,END,STACK_PAGES)
}
pub(crate) fn load_disk(mapper:&mut Mapper,bytes:&[u8])->Result<Loaded,&'static str>{
    let mut top=END;
    if crate::cpu::instructions::cpuid(1,0).ecx&(1<<30)!=0{
        for _ in 0..10{
            let value:u64;let ok:u8;
            unsafe{core::arch::asm!("rdrand {v}","setc {ok}",v=out(reg)value,ok=out(reg_byte)ok,options(nostack));}
            if ok!=0{top=END-(value&15)*PAGE;break;}
        }
    }
    load_at(mapper,bytes,top,DISK_STACK_PAGES)
}
fn load_at(mapper:&mut Mapper,bytes:&[u8],stack_top:u64,stack_pages:u64)->Result<Loaded,&'static str>{
    let stack_start=stack_top-stack_pages*PAGE;
    let guard=stack_start-PAGE;
    if bytes.len() < 64 || &bytes[..7] != b"\x7fELF\x02\x01\x01" ||
        u16at(bytes, 16) != 2 || u16at(bytes, 18) != 62 || u32at(bytes, 20) != 1 ||
        u16at(bytes, 52) != 64 || u16at(bytes, 54) != 56 {
        return Err("unsupported ELF64 executable");
    }
    let entry = u64at(bytes, 24);
    let phoff = usize::try_from(u64at(bytes, 32)).map_err(|_| "ELF phoff")?;
    let count = u16at(bytes, 56) as usize;
    if count == 0 || count > 32 || phoff < 64 ||
        phoff.checked_add(count * 56).is_none_or(|end| end > bytes.len()) {
        return Err("invalid ELF program table");
    }
    let mut segments = [EMPTY; 32];
    let mut used = [false; 512];
    let mut n = 0;
    let mut executable_entry = false;
    for i in 0..count {
        let p = phoff + i * 56;
        let kind = u32at(bytes, p);
        let flags = u32at(bytes, p+4);
        if kind == 0 { continue; }
        if kind == 0x6474_e551 && flags == 6 { continue; }
        if kind != 1 { return Err("unsupported ELF segment type"); }
        let seg = Segment { flags, offset: u64at(bytes,p+8), va: u64at(bytes,p+16),
            file: u64at(bytes,p+32), mem: u64at(bytes,p+40) };
        let align = u64at(bytes,p+48);
        let end = seg.va.checked_add(seg.mem).ok_or("ELF VA overflow")?;
        let file_end = seg.offset.checked_add(seg.file).ok_or("ELF file overflow")?;
        if flags & !7 != 0 || flags & 4 == 0 || flags & 3 == 3 ||
            seg.mem == 0 || seg.file > seg.mem || file_end > bytes.len() as u64 ||
            seg.va < USER_BASE || end > guard || seg.va & (PAGE-1) != 0 ||
            seg.offset & (PAGE-1) != 0 || align != PAGE {
            return Err("ELF segment bounds, alignment or W+X");
        }
        for j in 0..seg.mem.div_ceil(PAGE) {
            let index = ((seg.va - USER_BASE) / PAGE + j) as usize;
            if used[index] { return Err("overlapping ELF pages"); }
            used[index] = true;
        }
        if flags & 1 != 0 && entry >= seg.va && entry < seg.va + seg.file { executable_entry = true; }
        segments[n] = seg;
        n += 1;
    }
    if !executable_entry { return Err("ELF entry not in file-backed executable segment"); }
    let mut space = mapper.create_space()?;
    let result = (|| -> Result<(), &'static str> {
        for seg in &segments[..n] {
            for j in 0..seg.mem.div_ceil(PAGE) {
                let delta = j * PAGE;
                let len = seg.file.saturating_sub(delta).min(PAGE) as usize;
                let data = if len == 0 { &[] } else {
                    let start = (seg.offset + delta) as usize;
                    &bytes[start..start+len]
                };
                mapper.populate_permissions(&mut space, seg.va + delta, data, seg.flags & 2 != 0, seg.flags & 1 != 0)?;
            }
        }
        for va in (stack_start..stack_top).step_by(PAGE as usize) {
            mapper.populate(&mut space, va, &[], false)?;
        }
        Ok(())
    })();
    if let Err(e) = result { mapper.destroy_space(space)?; return Err(e); }
    Ok(Loaded { space, entry, stack: stack_top - 16 })
}
