//! PCI configuration mechanism #1, read-only discovery of functions and BARs.
//! No BAR sizing writes, no bridge reconfiguration or hotplug.
use crate::{debug, drivers::{inl, outl, outw}};
#[derive(Clone, Copy)]
pub(crate) struct Device {
    bus: u8, slot: u8, function: u8,
    pub vendor: u16, pub device: u16,
    pub class: u8, pub subclass: u8, pub interface: u8,
    header: u8,
}
#[derive(Clone, Copy)]
pub(crate) enum Bar { Io(u32), Memory(u64) }
fn address(bus: u8, slot: u8, function: u8, offset: u8) -> u32 {
    0x8000_0000 | (u32::from(bus)<<16) | (u32::from(slot)<<11) |
        (u32::from(function)<<8) | u32::from(offset & 0xfc)
}
fn read(bus: u8, slot: u8, function: u8, offset: u8) -> u32 {
    outl(0xcf8, address(bus, slot, function, offset));
    inl(0xcfc)
}
fn probe(bus: u8, slot: u8, function: u8) -> Option<Device> {
    let id = read(bus, slot, function, 0);
    if id as u16 == 0xffff || id as u16 == 0 { return None; }
    let class = read(bus, slot, function, 8);
    Some(Device { bus, slot, function, vendor: id as u16, device: (id>>16) as u16,
        class: (class>>24) as u8, subclass: (class>>16) as u8,
        interface: (class>>8) as u8, header: (read(bus, slot, function, 12)>>16) as u8 })
}
impl Device {
    pub(crate) fn config(&self, offset: u8) -> u32 { read(self.bus, self.slot, self.function, offset) }
    pub(crate) fn bars(&self) -> [Option<Bar>; 6] {
        let mut result = [None; 6];
        let count = match self.header & 0x7f { 0 => 6, 1 => 2, _ => 0 };
        let mut index = 0;
        while index < count {
            let raw = self.config(0x10 + index as u8 * 4);
            if raw == 0 || raw == u32::MAX { index += 1; continue; }
            if raw & 1 != 0 {
                let base = raw & !3;
                if base != 0 { result[index] = Some(Bar::Io(base)); }
            } else {
                let low = u64::from(raw & !15);
                match (raw >> 1) & 3 {
                    0 => if low != 0 { result[index] = Some(Bar::Memory(low)); },
                    2 if index + 1 < count => {
                        let base = low | (u64::from(self.config(0x10 + (index+1) as u8 * 4))<<32);
                        if base != 0 { result[index] = Some(Bar::Memory(base)); }
                        index += 1;
                    }
                    _ => {}
                }
            }
            index += 1;
        }
        result
    }
    pub(crate) fn disable_intx(&self) {
        let command = self.config(4) as u16;
        outl(0xcf8, address(self.bus, self.slot, self.function, 4));
        outw(0xcfc, command | (1 << 10));
    }
    /// Only command low half is written; PCI status contains W1C bits.
    pub(crate) fn enable_memory_busmaster(&self) {
        let command = self.config(4) as u16;
        outl(0xcf8, address(self.bus, self.slot, self.function, 4));
        outw(0xcfc, command | 6);
    }
}
fn hex(value: u64, digits: usize) {
    let mut buf = [b'0'; 16];
    for (i, byte) in buf[..digits].iter_mut().enumerate() {
        *byte = b"0123456789abcdef"[((value >> ((digits-i-1)*4)) & 15) as usize];
    }
    debug::write(&buf[..digits]);
}
pub(crate) fn enumerate() -> Option<Device> {
    let _guard = crate::scheduler::IrqGuard::new();
    let mut ahci = None;
    let mut count = 0u64;
    for bus in 0..=255u8 {
        for slot in 0..32u8 {
            let Some(first) = probe(bus, slot, 0) else { continue; };
            for function in 0..if first.header & 0x80 != 0 {8} else {1} {
                let dev = if function == 0 { first } else {
                    let Some(dev) = probe(bus, slot, function) else { continue; };
                    dev
                };
                count += 1;
                debug::write(b"AETHER PCI ");
                hex(u64::from(bus),2); debug::write(b":"); hex(u64::from(slot),2);
                debug::write(b"."); hex(u64::from(function),1); debug::write(b" ID ");
                hex(u64::from(dev.vendor),4); debug::write(b":"); hex(u64::from(dev.device),4);
                debug::write(b" CLASS ");
                hex(u64::from(dev.class),2); hex(u64::from(dev.subclass),2); hex(u64::from(dev.interface),2);
                debug::write(b"\n");
                for (index, bar) in dev.bars().iter().enumerate() {
                    if let Some(bar) = bar {
                        debug::write(b"AETHER PCI BAR"); hex(index as u64,1);
                        match bar {
                            Bar::Io(base) => { debug::write(b" IO "); hex(u64::from(*base),8); }
                            Bar::Memory(base) => { debug::write(b" MEM "); hex(*base,16); }
                        }
                        debug::write(b"\n");
                    }
                }
                if ahci.is_none() && (dev.class,dev.subclass,dev.interface) == (1,6,1) &&
                    matches!(dev.bars()[5], Some(Bar::Memory(_))) { ahci = Some(dev); }
            }
        }
    }
    debug::write(b"AETHER PCI FUNCTIONS: 0x"); hex(count,4); debug::write(b"\n");
    if count != 0 { debug::write(b"AETHER PCI ENUMERATION PASS\n"); }
    ahci
}


/// Look up one exact PCI function identity without touching BAR assignments.
pub(crate) fn find(vendor: u16, device: u16) -> Option<Device> {
    let _guard = crate::scheduler::IrqGuard::new();
    for bus in 0..=255u8 {
        for slot in 0..32u8 {
            let Some(first) = probe(bus,slot,0) else { continue; };
            for function in 0..if first.header & 0x80 != 0 {8} else {1} {
                let dev = if function==0 {first} else {
                    let Some(d)=probe(bus,slot,function) else {continue;}; d
                };
                if dev.vendor==vendor && dev.device==device {return Some(dev);}
            }
        }
    }
    None
}

/// Optional class discovery without changing BAR assignments.
pub(crate) fn find_class(class:u8,subclass:u8,interface:u8)->Option<Device>{
    let _g=crate::scheduler::IrqGuard::new();
    for bus in 0..=255u8{for slot in 0..32u8{
        let Some(first)=probe(bus,slot,0)else{continue;};
        for function in 0..if first.header&0x80!=0{8}else{1}{
            let dev=if function==0{first}else{let Some(d)=probe(bus,slot,function)else{continue;};d};
            if (dev.class,dev.subclass,dev.interface)==(class,subclass,interface){return Some(dev);}
        }
    }}None
}
