OUTPUT_FORMAT(elf64-x86-64)
OUTPUT_ARCH(i386:x86-64)
ENTRY(_start)
PHDRS { rx PT_LOAD FLAGS(5); }
SECTIONS {
    . = 0x400000000000;
    .text : ALIGN(4096) {
        KEEP(*(.text.entry))
        *(.text .text.* .ltext .ltext.*)
        *(.rodata .rodata.* .lrodata .lrodata.*)
        *(.data.rel.ro .data.rel.ro.* .ldata.rel.ro .ldata.rel.ro.*)
        *(.got .got.* .lgot .lgot.*)
        *(.gcc_except_table*)
    } :rx
    .mutable : { *(.data .data.* .ldata .ldata.* .bss .bss.* .lbss .lbss.* COMMON) } :rx
    ASSERT(SIZEOF(.mutable) == 0, "KLAREN runtime must allocate mutable state via mmap")
    /DISCARD/ : { *(.eh_frame*) *(.comment*) *(.note*) }
}
