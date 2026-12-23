// Entered by the firmware on core 0 at EL2, MMU and caches off. Goes to EL1 and calls main.

.section .text.boot, "ax"
.global _start
_start:
    mov     x19, x0                     // device tree
    mrs     x0, mpidr_el1
    tst     x0, #3
    b.ne    park
    mrs     x0, CurrentEL
    lsr     x0, x0, #2
    cmp     x0, #1
    b.eq    el1
    cmp     x0, #2
    b.ne    park

    mov     x0, #3                      // EL1 may use the counter and the physical timer
    msr     cnthctl_el2, x0
    msr     cntvoff_el2, xzr
    mov     x0, #0x33ff                 // no FP/SIMD traps
    msr     cptr_el2, x0
    mov     x0, #(1 << 31)              // EL1 is AArch64
    msr     hcr_el2, x0
    ldr     x0, =0x30d00800             // MMU and caches off, reserved bits as required
    msr     sctlr_el1, x0
    mov     x0, #0x3c5                  // EL1 with SP_EL1, interrupts masked
    msr     spsr_el2, x0
    adr     x0, el1
    msr     elr_el2, x0
    eret

el1:
    mov     x0, #(3 << 20)              // FP/SIMD: the compiler uses it
    msr     cpacr_el1, x0
    ldr     x0, =vectors
    msr     vbar_el1, x0
    isb
    ldr     x0, =__stack_top
    mov     sp, x0
    ldr     x0, =__bss_start
    ldr     x1, =__bss_end
1:  cmp     x0, x1
    b.hs    2f
    stp     xzr, xzr, [x0], #16
    b       1b
2:  mov     x0, x19
    bl      main

park:
    wfe
    b       park

// All exceptions are fatal so far: report which and stop.
.macro vector kind
    .balign 0x80
    mov     x0, #\kind
    b       fatal
.endm

.section .text.vectors, "ax"
.balign 0x800
vectors:
    .irp kind, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15
    vector \kind
    .endr
fatal:
    ldr     x1, =__stack_top            // the old stack may be the problem
    mov     sp, x1
    mrs     x1, esr_el1
    mrs     x2, elr_el1
    mrs     x3, far_el1
    bl      exception
