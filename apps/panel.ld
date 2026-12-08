OUTPUT_FORMAT(elf64-x86-64)
OUTPUT_ARCH(i386:x86-64)
ENTRY(_start)
PHDRS { rx PT_LOAD FLAGS(5); }
SECTIONS {
    . = 0x400000000000;
    .text : ALIGN(4096) {
        KEEP(*(.text.entry))
        *(.text .text.*)
        *(.rodata .rodata.*)
    } :rx
    /DISCARD/ : { *(.eh_frame*) *(.comment*) *(.note*) }
}
