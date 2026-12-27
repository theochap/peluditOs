.equ EXECUTABLE, (1 << 43)
.equ DESCRIPTOR_TABLE, (1 << 44)
.equ PRESENT, (1 << 47)
.equ LONG_MODE, (1 << 53)

// Offset between the physical addresses and the higher half. Has to match link.ld.
.equ KERNEL_VMA, 0xffffffff80000000

.section .text
.global setup_gdt
setup_gdt:
    lgdt gdt_ptr

    leal gdt_loaded_string, %eax
    call ok

    ret

.section .data
.global gdt_begin
gdt_begin:
    .quad 0
gdt_code:
    .quad EXECUTABLE | DESCRIPTOR_TABLE | PRESENT | LONG_MODE
gdt_end:
gdt_ptr:
    .word gdt_end - gdt_begin - 1
    .quad gdt_begin
// Same table, through its higher half address
gdt_ptr_higher_half:
    .word gdt_end - gdt_begin - 1
    .quad gdt_begin + KERNEL_VMA

.section .rodata
gdt_loaded_string:
    .asciz "GDT loaded!"