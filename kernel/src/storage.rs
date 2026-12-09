//! Read-only SATA AHCI block driver for the Q35 compatibility platform.
//! One port, one command slot, one 512-byte DMA buffer, bounded polling.
//! Firmware boot disk contents are never modified. No DMA buffer is freed.
use core::{cell::UnsafeCell, ptr, sync::atomic::{fence, Ordering}};
use crate::{debug, memory::vmm::Mapper, pci::{self, Bar}, scheduler::IrqGuard};
const WINDOW: u64 = 0x5000_0000;
const PAGE: u64 = 4096;
const FIS: usize = 0x400;
const TABLE: usize = 0x500;
const DATA: usize = 0x800;
const SECTOR: usize = 512;
const LIMIT: usize = 2_000_000;
const PORT_ERRORS: u32 = (1<<30)|(1<<29)|(1<<28)|(1<<27)|(1<<26)|(1<<24);
#[repr(C, align(4096))]
struct Dma([u8; 4096]);
static mut DMA: Dma = Dma([0;4096]);
struct Disk { port: u64, dma: u64, sectors: u64, online: bool }
struct Global(UnsafeCell<Option<Disk>>);
// Single BSP, all commands serialized with IF=0.
unsafe impl Sync for Global {}
static DISK: Global = Global(UnsafeCell::new(None));
// Boot media is read-only for the guest. The host must not modify the backing
// image while QEMU is running. Direct-mapped sector cache, no dirty entries.
#[derive(Clone,Copy)]
struct CacheEntry{lba:u64,bytes:[u8;SECTOR]}
struct Cache(UnsafeCell<[CacheEntry;64]>);unsafe impl Sync for Cache{}
static CACHE:Cache=Cache(UnsafeCell::new([CacheEntry{lba:u64::MAX,bytes:[0;SECTOR]};64]));

fn reg(base: u64, offset: u64) -> u32 {
    unsafe { ptr::read_volatile((base+offset) as *const u32) }
}
fn set(base: u64, offset: u64, value: u32) {
    unsafe { ptr::write_volatile((base+offset) as *mut u32, value); }
}
fn until(mut predicate: impl FnMut() -> bool) -> bool {
    for _ in 0..LIMIT {
        if predicate() { return true; }
        core::hint::spin_loop();
    }
    false
}
fn dma_ptr() -> *mut u8 { unsafe { ptr::addr_of_mut!(DMA.0).cast::<u8>() } }
fn zero(offset: usize, bytes: usize) {
    for i in offset..offset+bytes { unsafe { ptr::write_volatile(dma_ptr().add(i), 0); } }
}
fn byte(offset: usize, value: u8) {
    unsafe { ptr::write_volatile(dma_ptr().add(offset), value); }
}
fn word(offset: usize, value: u32) {
    unsafe { ptr::write_volatile(dma_ptr().add(offset).cast::<u32>(), value); }
}
fn loadword(offset: usize) -> u32 {
    unsafe { ptr::read_volatile(dma_ptr().add(offset).cast::<u32>()) }
}
fn put_address(base: u64, off: u64, value: u64) {
    set(base, off, value as u32); set(base, off+4, (value>>32) as u32);
}
fn stop(port: u64) -> Result<(), &'static str> {
    set(port, 0x18, reg(port,0x18)&!1); // ST
    if !until(|| reg(port,0x18)&(1<<15)==0) { return Err("AHCI CR timeout"); }
    set(port, 0x18, reg(port,0x18)&!(1<<4)); // FRE
    if !until(|| reg(port,0x18)&(1<<14)==0) { return Err("AHCI FR timeout"); }
    Ok(())
}
impl Disk {
    fn command(&mut self, opcode: u8, lba: u64, output: &mut [u8;SECTOR]) -> Result<(), &'static str> {
        if !self.online { return Err("AHCI offline"); }
        let p = self.port;
        if reg(p,0x38) != 0 || reg(p,0x34) != 0 ||
            !until(|| reg(p,0x20)&0x88 == 0) {
            self.online = false;
            return Err("AHCI port busy");
        }
        // Clear only slot zero, command table and DMA payload. Received FIS
        // is owned by hardware while FRE is set.
        zero(0,32); zero(TABLE,256); zero(DATA,SECTOR);
        word(0, 5 | (1<<16)); // CFL=5 dwords; W=0; PRDTL=1
        let table = self.dma + TABLE as u64;
        word(8, table as u32); word(12, (table>>32) as u32);
        let data = self.dma + DATA as u64;
        word(TABLE+0x80, data as u32); word(TABLE+0x84, (data>>32) as u32);
        word(TABLE+0x8c, (SECTOR-1) as u32);
        // Host-to-device Register FIS.
        byte(TABLE,0x27); byte(TABLE+1,0x80); byte(TABLE+2,opcode);
        if opcode == 0x25 { // READ DMA EXT, exactly one logical sector
            byte(TABLE+4,lba as u8); byte(TABLE+5,(lba>>8) as u8);
            byte(TABLE+6,(lba>>16) as u8); byte(TABLE+7,0x40);
            byte(TABLE+8,(lba>>24) as u8); byte(TABLE+9,(lba>>32) as u8);
            byte(TABLE+10,(lba>>40) as u8); byte(TABLE+12,1);
        }
        set(p,0x10,u32::MAX); // PxIS W1C
        set(p,0x30,u32::MAX); // PxSERR W1C
        fence(Ordering::SeqCst);
        set(p,0x38,1);
        let completed = until(|| reg(p,0x38)&1 == 0 || reg(p,0x10)&PORT_ERRORS != 0);
        fence(Ordering::SeqCst);
        if !completed || reg(p,0x38)&1 != 0 || reg(p,0x10)&PORT_ERRORS != 0 ||
            reg(p,0x20)&0x21 != 0 || loadword(4) != SECTOR as u32 {
            // A timed-out device may still own DMA; never reuse that page.
            self.online = false;
            return Err("AHCI command failed or short DMA");
        }
        for (i,b) in output.iter_mut().enumerate() {
            *b = unsafe { ptr::read_volatile(dma_ptr().add(DATA+i)) };
        }
        set(p,0x10,u32::MAX);
        Ok(())
    }
    fn identify(&mut self) -> Result<(), &'static str> {
        let mut data = [0;SECTOR];
        self.command(0xec,0,&mut data)?;
        let w = |i: usize| u16::from_le_bytes([data[2*i],data[2*i+1]]);
        if w(83)&(1<<10) == 0 { return Err("ATA LBA48 unavailable"); }
        if w(106)&0xc000 == 0x4000 && w(106)&(1<<12) != 0 &&
            (u32::from(w(117)) | (u32::from(w(118))<<16)) != 256 {
            return Err("unsupported ATA logical sector size");
        }
        self.sectors = u64::from(w(100)) | (u64::from(w(101))<<16) |
            (u64::from(w(102))<<32) | (u64::from(w(103))<<48);
        if self.sectors == 0 || self.sectors > 1u64<<48 { return Err("invalid ATA capacity"); }
        Ok(())
    }
}
fn attach(mapper: &mut Mapper, dev: pci::Device) -> Result<Disk, &'static str> {
    let Some(Bar::Memory(bar)) = dev.bars()[5] else { return Err("AHCI BAR5 absent"); };
    if bar & 3 != 0 { return Err("unaligned AHCI BAR"); }
    let offset = bar & (PAGE-1);
    // Map the register span (global registers + up to 32 port blocks).
    for i in 0..(offset+0x1100).div_ceil(PAGE) {
        mapper.map_mmio(WINDOW+i*PAGE,(bar&!(PAGE-1))+i*PAGE)?;
    }
    dev.enable_memory_busmaster();
    let hba = WINDOW+offset;
    if reg(hba,0x24)&1 != 0 { // CAP2.BOH: BIOS/OS ownership
        set(hba,0x28,reg(hba,0x28)|2);
        if !until(|| reg(hba,0x28)&0x11 == 0) { return Err("AHCI BIOS ownership timeout"); }
    }
    set(hba,4,(reg(hba,4)|(1<<31))&!3); // AHCI enable, no reset/interrupts
    let implemented = reg(hba,0x0c);
    let max_port = (reg(hba,0)&31)+1;
    let mut selected = None;
    for i in 0..max_port {
        if implemented & (1u32<<i) == 0 { continue; }
        let port = hba+0x100+u64::from(i)*0x80;
        let status = reg(port,0x28);
        if status & 15 == 3 && (status>>8)&15 == 1 && reg(port,0x24)==0x0000_0101 {
            selected = Some(port); break;
        }
    }
    let port = selected.ok_or("no active SATA ATA disk")?;
    set(port,0x14,0); // PxIE
    if reg(port,0x38) != 0 || reg(port,0x34) != 0 { return Err("firmware commands active"); }
    stop(port)?;
    let dma = mapper.physical(dma_ptr() as u64).ok_or("DMA page translation")?;
    if dma & (PAGE-1) != 0 || dma >= 1u64<<32 { return Err("DMA page outside DMA32"); }
    zero(0,4096);
    put_address(port,0,dma); put_address(port,8,dma+FIS as u64);
    set(port,0x10,u32::MAX); set(port,0x30,u32::MAX);
    set(port,0x18,reg(port,0x18)|(1<<4)); // FRE
    set(port,0x18,reg(port,0x18)|1); // ST
    let mut disk = Disk { port, dma, sectors: 0, online: true };
    disk.identify()?;
    Ok(disk)
}
/// Kernel block API. One logical sector, serialized polled read.
pub(crate) fn read_sector(lba: u64, output: &mut [u8;SECTOR]) -> Result<(), &'static str> {
    let _guard = IrqGuard::new();
    let disk = unsafe { &mut *DISK.0.get() }.as_mut().ok_or("no block device")?;
    if lba >= disk.sectors { return Err("LBA out of range"); }
    if !disk.online{return Err("AHCI offline");}
    let cache=unsafe{&mut *CACHE.0.get()};let at=(lba%cache.len()as u64)as usize;
    if cache[at].lba==lba{*output=cache[at].bytes;return Ok(());}
    disk.command(0x25,lba,output)?;
    cache[at]=CacheEntry{lba,bytes:*output};Ok(())
}
fn number(mut n: u64) {
    let mut buf = [0u8;20]; let mut i = buf.len();
    loop { i-=1; buf[i]=b'0'+(n%10) as u8; n/=10; if n==0 { break; } }
    debug::write(&buf[i..]);
}
pub(crate) fn initialize(mapper: &mut Mapper) {
    let _guard = IrqGuard::new();
    let Some(device) = pci::enumerate() else {
        debug::write(b"AETHER AHCI UNAVAILABLE: no controller\n"); return;
    };
    match attach(mapper,device) {
        Ok(disk) => {
            debug::write(b"AETHER AHCI ATA IDENTIFY PASS\n");
            debug::write(b"AETHER BLOCK DEVICE SECTORS: "); number(disk.sectors); debug::write(b"\n");
            unsafe { *DISK.0.get() = Some(disk); }
            let mut sector = [0u8;SECTOR];
            match read_sector(0,&mut sector) {
                Ok(()) => {
                    // Consume the DMA data without assuming a particular disk layout.
                    let checksum = sector.iter().fold(0u64, |sum,&b| sum+u64::from(b));
                    debug::write(b"AETHER BLOCK LBA0 BYTE SUM: "); number(checksum); debug::write(b"\n");
                    debug::write(b"AETHER AHCI BLOCK READ PASS\n");
                }
                Err(e) => { debug::write(b"AETHER AHCI READ UNAVAILABLE: "); debug::write(e.as_bytes()); debug::write(b"\n"); }
            }
        }
        Err(e) => { debug::write(b"AETHER AHCI UNAVAILABLE: "); debug::write(e.as_bytes()); debug::write(b"\n"); }
    }
}

pub(crate) fn capacity()->Option<u64>{
    let _guard=IrqGuard::new();
    unsafe{(&*DISK.0.get()).as_ref().filter(|d|d.online).map(|d|d.sectors)}
}
