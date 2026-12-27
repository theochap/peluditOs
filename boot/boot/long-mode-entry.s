// Offset between the physical addresses and the higher half. Has to match link.ld.
.equ KERNEL_VMA, 0xffffffff80000000

# 64-bit code section
.code64
.section .text
long_mode_entry:
    # Clear segment registers for 64-bit mode
    mov $0, %ax
    mov %ax, %ds
    mov %ax, %es
    mov %ax, %fs
    mov %ax, %gs
    mov %ax, %ss

    # We're still running at a low, identity mapped, address. The same code is also mapped in the higher half, so jump there.
    movabsq $(higher_half_entry + KERNEL_VMA), %rax
    jmp *%rax

higher_half_entry:
    # Use the higher half addresses of the stack and of the GDT
    movabsq $(__BOOT_STACK_TOP + KERNEL_VMA), %rsp
    lgdt gdt_ptr_higher_half(%rip)

    # Nothing uses the identity mapping anymore: remove it, and reload cr3 to flush the TLB.
    movq $0, p4_table(%rip)
    movq %cr3, %rax
    movq %rax, %cr3

    # Call kmain with the physical address of the multiboot information
    movl multiboot_info_ptr(%rip), %edi
    movabsq $kmain, %rax
    call *%rax

    # If kmain returns (it shouldn't), halt
    .halt:
    hlt
    jmp .halt
