//! Parse firmware ACPI before ExitBootServices. Only a bounded numeric
//! topology snapshot survives the handoff; no firmware pointer is dereferenced
//! by the kernel. UEFI x86_64 physical-address boot environment required.
use crate::{boot_protocol::{AetherBootInfo,VALID_ACPI_TOPOLOGY},handoff::MemoryMap};
use uefi::{boot::MemoryType,system,table::cfg::ConfigTableEntry};

const MAX_TABLE:usize=65536;
fn u32at(b:&[u8],o:usize)->u32{u32::from_le_bytes(b[o..o+4].try_into().unwrap())}
fn u64at(b:&[u8],o:usize)->u64{u64::from_le_bytes(b[o..o+8].try_into().unwrap())}
fn sum(b:&[u8])->u8{b.iter().fold(0u8,|a,&v|a.wrapping_add(v))}
fn region(map:&MemoryMap,addr:u64,len:usize)->Result<&[u8],&'static str>{
    let end=addr.checked_add(len as u64).ok_or("ACPI address overflow")?;
    if addr==0||len==0||len>MAX_TABLE||end>1u64<<47{return Err("ACPI range");}
    if !map.descriptors().any(|d|
        matches!(d.ty,MemoryType::ACPI_RECLAIM|MemoryType::ACPI_NON_VOLATILE|MemoryType::BOOT_SERVICES_DATA|MemoryType::RUNTIME_SERVICES_DATA)
        && addr>=d.phys_start
        &&d.page_count.checked_mul(4096).and_then(|n|d.phys_start.checked_add(n)).is_some_and(|x|end<=x)){
        return Err("ACPI outside firmware memory");
    }
    // Firmware owns the initialized table and boot services are still active.
    Ok(unsafe{core::slice::from_raw_parts(addr as *const u8,len)})
}
fn table(map:&MemoryMap,addr:u64)->Result<&[u8],&'static str>{
    let h=region(map,addr,36)?;
    let len=u32at(h,4)as usize;
    if !(36..=MAX_TABLE).contains(&len){return Err("ACPI SDT length");}
    let b=region(map,addr,len)?;
    if sum(b)!=0{return Err("ACPI SDT checksum");}
    Ok(b)
}
fn cpu(info:&mut AetherBootInfo,id:u32,uid:u32,flags:u32)->Result<(),&'static str>{
    if flags&3==0{return Ok(());}
    let n=info.acpi_cpu_count as usize;
    if n==info.acpi_cpus.len(){return Err("ACPI CPU capacity");}
    if info.acpi_cpus[..n].iter().any(|r|r[0]==id){return Err("ACPI duplicate CPU");}
    info.acpi_cpus[n]=[id,uid,flags];info.acpi_cpu_count+=1;Ok(())
}
fn madt(info:&mut AetherBootInfo,b:&[u8])->Result<(),&'static str>{
    if b.len()<44||&b[..4]!=b"APIC"{return Err("MADT header");}
    info.acpi_lapic=u64::from(u32at(b,36));info.acpi_flags=u32at(b,40);
    let mut at=44;let mut override_seen=false;
    while at<b.len(){
        if b.len()-at<2{return Err("MADT record header");}
        let len=b[at+1]as usize;
        if len<2||len>b.len()-at{return Err("MADT record length");}
        let r=&b[at..at+len];at+=len;
        match r[0]{
            0=>{if len!=8{return Err("MADT LAPIC record");}cpu(info,u32::from(r[3]),u32::from(r[2]),u32at(r,4))?;}
            9=>{if len!=16{return Err("MADT x2APIC record");}cpu(info,u32at(r,4),u32at(r,12),u32at(r,8))?;}
            1=>{
                if len!=12{return Err("MADT IOAPIC record");}
                let n=info.acpi_ioapic_count as usize;let id=u32::from(r[2]);let base=u32at(r,4);let gsi=u32at(r,8);
                if n==info.acpi_ioapics.len()||base==0||base&4095!=0||
                    info.acpi_ioapics[..n].iter().any(|v|v[0]==id||v[1]==base||v[2]==gsi){return Err("MADT IOAPIC bounds");}
                info.acpi_ioapics[n]=[id,base,gsi];info.acpi_ioapic_count+=1;
            }
            2=>{
                if len!=10||r[2]!=0||r[3]>=16{return Err("MADT ISA override");}
                let n=info.acpi_iso_count as usize;let irq=u32::from(r[3]);let flags=u16::from_le_bytes([r[8],r[9]])as u32;
                if n==info.acpi_isos.len()||flags&!15!=0||flags&3==2||(flags>>2)&3==2||
                    info.acpi_isos[..n].iter().any(|v|v[0]==irq){return Err("MADT override bounds");}
                info.acpi_isos[n]=[irq,u32at(r,4),flags];info.acpi_iso_count+=1;
            }
            5=>{
                if len!=12||override_seen{return Err("MADT LAPIC address override");}
                info.acpi_lapic=u64at(r,4);override_seen=true;
            }
            _=>{} // Other architecture-specific records retained in firmware.
        }
    }
    if info.acpi_cpu_count==0||info.acpi_lapic==0||info.acpi_lapic&4095!=0||info.acpi_lapic>=1u64<<52{return Err("MADT topology");}
    Ok(())
}
pub(crate) fn discover(map:&MemoryMap,info:&mut AetherBootInfo)->Result<(),&'static str>{
    let rsdp=system::with_config_table(|entries|{
        entries.iter().find(|e|e.guid==ConfigTableEntry::ACPI2_GUID)
            .or_else(||entries.iter().find(|e|e.guid==ConfigTableEntry::ACPI_GUID))
            .map(|e|e.address as u64)
    }).ok_or("ACPI RSDP absent")?;
    let r=region(map,rsdp,20)?;
    if &r[..8]!=b"RSD PTR "||sum(r)!=0{return Err("ACPI RSDP checksum/signature");}
    let (root,width,signature)=if r[15]>=2{
        let h=region(map,rsdp,36)?;let len=u32at(h,20)as usize;
        if !(36..=4096).contains(&len)||sum(region(map,rsdp,len)?)!=0{return Err("ACPI extended RSDP checksum");}
        let xsdt=u64at(h,24);
        if xsdt!=0{(xsdt,8,b"XSDT")}else{(u64::from(u32at(h,16)),4,b"RSDT")}
    }else{(u64::from(u32at(r,16)),4,b"RSDT")};
    let root_table=table(map,root)?;
    if &root_table[..4]!=signature||(root_table.len()-36)%width!=0||(root_table.len()-36)/width>256{return Err("ACPI root layout");}
    let mut selected=None;
    for entry in root_table[36..].chunks_exact(width){
        let addr=if width==8{u64at(entry,0)}else{u64::from(u32at(entry,0))};
        let Ok(h)=region(map,addr,36)else{continue;};
        if &h[..4]!=b"APIC"{continue;}
        if selected.is_some(){return Err("ACPI duplicate MADT");}
        selected=Some(addr);
    }
    let addr=selected.ok_or("ACPI MADT absent")?;
    let mut next=*info;
    madt(&mut next,table(map,addr)?)?;
    next.acpi_rsdp=rsdp;next.acpi_madt=addr;
    next.validity|=VALID_ACPI_TOPOLOGY;*info=next;
    Ok(())
}
