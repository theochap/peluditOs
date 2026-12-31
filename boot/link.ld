OUTPUT_FORMAT(elf64-x86-64)
ENTRY(_start)

KERNEL_LMA = 2M;                      /* physical load address     */
KERNEL_VMA = 0xffffffff80000000;      /* higher-half base          */
PAGE_SIZE  = 0x1000;                  /* 4 KiB                     */

SECTIONS
{
    . = KERNEL_LMA;

    /* The multiboot header has to be in the first 32 KiB of the file, so it goes first */
    .multiboot2_header : { KEEP(*(.multiboot2_header)) }

    /* ----------------------------------------------------------------- */
    /*  1. Early bootstrap (assembly only, identity mapped)              */
    /*     All of it comes from libboot.a, which is built by build.rs    */
    /* ----------------------------------------------------------------- */
    .text.boot   : { *libboot.a:*(.text .text.*) }
    .rodata.boot : { *libboot.a:*(.rodata .rodata.*) }
    .data.boot   : { *libboot.a:*(.data .data.*) }
    .bss.boot    : { *libboot.a:*(.bss .bss.*) }

    . = ALIGN(PAGE_SIZE);
    __boot_end = .;

    /* ----------------------------------------------------------------- */
    /*  2. Higher-half kernel                                            */
    /*     Linked at KERNEL_VMA + physical address, loaded right after   */
    /*     the bootstrap code                                            */
    /* ----------------------------------------------------------------- */
    . += KERNEL_VMA;

    .text ALIGN(PAGE_SIZE) : AT(ADDR(.text) - KERNEL_VMA)
    {
        __text_start = .;
        *(.text .text.*)
    }

    /* The kernel can't change anything from here to `.data`: `src/memory.rs` makes the pages read-only */
    .rodata ALIGN(PAGE_SIZE) : AT(ADDR(.rodata) - KERNEL_VMA)
    {
        __rodata_start = .;
        *(.rodata .rodata.*)
    }

    .eh_frame : AT(ADDR(.eh_frame) - KERNEL_VMA) { *(.eh_frame .eh_frame.*) }

    .got ALIGN(PAGE_SIZE) : AT(ADDR(.got) - KERNEL_VMA) { *(.got .got.*) }

    .data ALIGN(PAGE_SIZE) : AT(ADDR(.data) - KERNEL_VMA)
    {
        __data_start = .;
        *(.data .data.*)
    }

    .bss ALIGN(PAGE_SIZE) : AT(ADDR(.bss) - KERNEL_VMA)
    {
        *(COMMON)
        *(.bss .bss.*)
    }

    . = ALIGN(PAGE_SIZE);
    __kernel_end = .;
}

/* The bootstrap code only identity maps the first 4 MiB of memory */
ASSERT(__boot_end <= 4M, "the bootstrap code has to fit in the identity mapped memory")
ASSERT(_start < 4M, "_start has to be identity mapped")
ASSERT(kmain >= KERNEL_VMA, "the kernel has to be linked in the higher half")
/* `BOOT_MAPPED_MEMORY` and `BOOTSTRAP_MEMORY` in `src/memory.rs` */
ASSERT(__kernel_end - KERNEL_VMA + 64K <= 1024M, "the kernel is too big, it has to fit in the first GiB of memory with the first page tables")
