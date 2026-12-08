//! Bounded reusable kernel heap. BSP and interrupt-guard serialized.
//! A 16-byte allocation bitmap is supervisor-only, never stored in user data.
use core::{alloc::{GlobalAlloc,Layout},cell::UnsafeCell};
use super::vmm::{HEAP_START,HEAP_PAGES};
const UNIT:usize=16;
const UNITS:usize=HEAP_PAGES*4096/UNIT;
const WORDS:usize=UNITS.div_ceil(64);
struct Heap(UnsafeCell<[u64;WORDS]>);
unsafe impl Sync for Heap{}
#[global_allocator]
static HEAP:Heap=Heap(UnsafeCell::new([0;WORDS]));
fn marked(map:&[u64;WORDS],i:usize)->bool{map[i/64]&(1u64<<(i%64))!=0}
fn mark(map:&mut[u64;WORDS],i:usize,on:bool){
    if on{map[i/64]|=1u64<<(i%64);}else{map[i/64]&=!(1u64<<(i%64));}
}
unsafe impl GlobalAlloc for Heap{
    unsafe fn alloc(&self,layout:Layout)->*mut u8{
        let _irq=crate::scheduler::IrqGuard::new();
        let map=unsafe{&mut*self.0.get()};
        let n=layout.size().max(1).div_ceil(UNIT);
        if n>UNITS{return core::ptr::null_mut();}
        let mut i=0;
        while i<=UNITS-n{
            let address=HEAP_START as usize+i*UNIT;
            let Some(aligned)=address.checked_add(layout.align()-1).map(|p|p&!(layout.align()-1))else{break;};
            i=(aligned-HEAP_START as usize)/UNIT;
            if i>UNITS-n{break;}
            if let Some(busy)=(i..i+n).find(|&j|marked(map,j)){i=busy+1;continue;}
            for j in i..i+n{mark(map,j,true);}
            return (HEAP_START as usize+i*UNIT)as*mut u8;
        }
        core::ptr::null_mut()
    }
    unsafe fn dealloc(&self,p:*mut u8,layout:Layout){
        let _irq=crate::scheduler::IrqGuard::new();
        let address=p as usize;let base=HEAP_START as usize;
        assert!(address>=base&&address%UNIT==0);
        let i=(address-base)/UNIT;let n=layout.size().max(1).div_ceil(UNIT);
        let map=unsafe{&mut*self.0.get()};
        assert!(i.checked_add(n).is_some_and(|end|end<=UNITS)&&(i..i+n).all(|j|marked(map,j)));
        unsafe{core::ptr::write_bytes(p,0,n*UNIT);}
        for j in i..i+n{mark(map,j,false);}
    }
}
/// Diagnostic allocation via the same kernel allocator.
pub(crate) unsafe fn allocate_probe(layout:Layout)->*mut u8{
    unsafe{GlobalAlloc::alloc(&HEAP,layout)}
}
