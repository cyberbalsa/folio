/* SPDX-License-Identifier: GPL-2.0-only */
/* Copied into one allocated linear-map page. No module references survive. */
.syntax unified
.arm
.text
.align 5
.global pw1_transition_start, pw1_transition_end
pw1_transition_start:
    mov r4, r0
    /* Keep the task stack: ARM current_thread_info derives from SP. */
    mov r0, #0
    ldr r3, [r4, #0]       /* stock identity-map setup */
    blx r3
    ldr r3, [r4, #4]       /* stock Cortex-A8 cache shutdown */
    blx r3
    ldr r3, [r4, #8]       /* flush stack/page-table writes */
    blx r3
    ldr r8, [r4, #20]      /* physical first source page */
    ldr r9, [r4, #24]      /* fixed entry */
    ldr r3, [r4, #12]      /* physical address of this page */
    add r3, r3, #(physical - pw1_transition_start)
    bx r3
physical:
    mrc p15, 0, r0, c1, c0, 0
    bic r0, r0, #1
    bic r0, r0, #4
    bic r0, r0, #0x1000
    dsb
    mcr p15, 0, r0, c1, c0, 0
    isb
    mov r0, #0
    mcr p15, 0, r0, c8, c7, 0
    mcr p15, 0, r0, c7, c5, 0
    dsb
    isb
next_page:
    cmp r8, #0
    beq launch
    ldmia r8, {r5-r7}      /* next, destination, byte count */
    add r8, r8, #16
copy_byte:
    ldrb r0, [r8], #1
    strb r0, [r6], #1
    subs r7, r7, #1
    bne copy_byte
    mov r8, r5
    b next_page
launch:
    dsb
    mov r0, #0
    mvn r1, #0
    mov r2, #0             /* self-contained zImage has appended DTB */
    bx r9
pw1_transition_end:
.section .note.GNU-stack,"",%progbits
