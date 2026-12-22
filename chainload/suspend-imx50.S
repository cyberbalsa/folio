/* SPDX-License-Identifier: GPL-2.0-or-later */
/*
 * Low-level i.MX508 STOP-mode suspend routine executed from OCRAM.
 * Grounded in Amazon/Freescale linux-2.6.31 arch/arm/mach-mx5/mx50_suspend.S.
 */

#include <linux/linkage.h>
#include <asm/assembler.h>

/* Offsets of members of struct imx50_cpu_suspend_info */
#define SUSPEND_INFO_MX50_DATABAHN_V_OFFSET	0x0
#define SUSPEND_INFO_MX50_CCM_V_OFFSET		0x4
#define SUSPEND_INFO_MX50_PLL1_V_OFFSET		0x8

#define ARM_CTRL_DCACHE		(1 << 2)
#define ARM_CTRL_ICACHE		(1 << 12)
#define ARM_AUXCR_L2EN		(1 << 1)

#define DATABAHN_CTL_REG0	0x00
#define DATABAHN_CTL_REG19	0x4c
#define DATABAHN_CTL_REG20	0x50
#define DATABAHN_CTL_REG63	0xfc
#define DATABAHN_CTL_REG79	0x13c
#define DATABAHN_PHY_REG25	0x264

#define MXC_CCM_CCSR		0x0c

#define MXC_PLL_DP_CTL		0x00
#define MXC_PLL_DP_CONFIG	0x04
#define MXC_PLL_DP_OP		0x08
#define MXC_PLL_DP_MFD		0x0c
#define MXC_PLL_DP_MFN		0x10
#define MXC_PLL_DP_HFS_OP	0x1c
#define MXC_PLL_DP_HFS_MFD	0x20
#define MXC_PLL_DP_HFS_MFN	0x24

	.text
	.align 3

/*
 * void imx50_suspend(void __iomem *ocram_vbase)
 *
 * On entry:
 *   r0: virtual address of struct imx50_cpu_suspend_info in OCRAM.
 *   IRQs are disabled and all dirty kernel data has been flushed.
 *
 * Stack (in DDR) is saved before entering LPDDR2 self-refresh and
 * restored only after DDR has exited self-refresh and caches are back on.
 */
SYM_FUNC_START(imx50_suspend)
	stmfd	sp!, {r4-r12, lr}

	/* Load mapped peripheral base addresses from struct imx50_cpu_suspend_info */
	ldr	r6, [r0, #SUSPEND_INFO_MX50_DATABAHN_V_OFFSET]
	ldr	r8, [r0, #SUSPEND_INFO_MX50_CCM_V_OFFSET]
	ldr	r12, [r0, #SUSPEND_INFO_MX50_PLL1_V_OFFSET]

	/* Prime TLBs for Databahn, CCM, and PLL1 before DDR self-refresh */
	ldr	r0, [r6]
	ldr	r0, [r8]
	ldr	r0, [r12]

	/* If Databahn is in LPM4, exit that mode first (CTL_REG20 +0x50) */
	ldr	r0, [r6, #DATABAHN_CTL_REG20]
	bic	r0, r0, #0x1f
	str	r0, [r6, #DATABAHN_CTL_REG20]

	/* Ensure all write buffers are flushed */
	dsb

	/* Disable L1 I/D caches */
	mrc	p15, 0, r0, c1, c0, 0
	bic	r0, r0, #ARM_CTRL_ICACHE
	bic	r0, r0, #ARM_CTRL_DCACHE
	mcr	p15, 0, r0, c1, c0, 0
	isb

	/* Clean and invalidate L1 and L2 data/unified caches by set/way */
	mrc	p15, 1, r0, c0, c0, 1		@ Read CLIDR
	ands	r3, r0, #0x07000000		@ Isolate LoC
	mov	r3, r3, lsr #23			@ Cache level value * 2
	beq	finished_clean
	mov	r10, #0
loop1_clean:
	add	r2, r10, r10, lsr #1		@ Work out cache level
	mov	r1, r0, lsr r2			@ Bottom 3 bits = cache type
	and	r1, r1, #7
	cmp	r1, #2
	blt	skip_clean			@ No cache or I-cache only
	mcr	p15, 2, r10, c0, c0, 0		@ Write CSSELR
	isb
	mrc	p15, 1, r1, c0, c0, 0		@ Read CCSIDR
	and	r2, r1, #7			@ Line length field
	add	r2, r2, #4			@ Line length offset (log2 16B)
	ldr	r4, =0x3ff
	ands	r4, r4, r1, lsr #3		@ Max way number
	clz	r5, r4				@ Bit pos of way increment
	ldr	r7, =0x7fff
	ands	r7, r7, r1, lsr #13		@ Max set/index number
loop2_clean:
	mov	r9, r4
loop3_clean:
	orr	r11, r10, r9, lsl r5
	orr	r11, r11, r7, lsl r2
	mcr	p15, 0, r11, c7, c14, 2		@ Clean & invalidate by set/way
	subs	r9, r9, #1
	bge	loop3_clean
	subs	r7, r7, #1
	bge	loop2_clean
skip_clean:
	add	r10, r10, #2
	cmp	r3, r10
	bgt	loop1_clean
finished_clean:
	dsb

	/* Disable Cortex-A8 integrated L2 cache (ACTLR.L2EN) */
	mrc	p15, 0, r0, c1, c0, 1
	bic	r0, r0, #ARM_AUXCR_L2EN
	mcr	p15, 0, r0, c1, c0, 1
	dsb
	isb

	/* Wait for Databahn idle (CTL_REG79 +0x13c bit 8 == 0) */
wait_databahn_idle:
	ldr	r0, [r6, #DATABAHN_CTL_REG79]
	tst	r0, #0x100
	bne	wait_databahn_idle

	/* Enter LPDDR2 self-refresh (CTL_REG19 +0x4c bit 0 = 1) */
	ldr	r0, [r6, #DATABAHN_CTL_REG19]
	orr	r0, r0, #0x1
	str	r0, [r6, #DATABAHN_CTL_REG19]

	/* Wait for CKE_STATUS == 0 (CTL_REG63 +0xfc bit 16 == 0) */
loop_cke0:
	ldr	r0, [r6, #DATABAHN_CTL_REG63]
	tst	r0, #0x10000
	bne	loop_cke0

	/* Stop Databahn controller (CTL_REG0 +0x00 bit 0 = 0) */
	ldr	r0, [r6, #DATABAHN_CTL_REG0]
	bic	r0, r0, #0x1
	str	r0, [r6, #DATABAHN_CTL_REG0]

	/*
	 * i.MX50 PLL1 lock erratum workaround (entry):
	 * 1. Source step_clk from 24 MHz osc (CCM_CCSR[8:7] = 0).
	 * 2. Switch ARM clock to step_clk (CCM_CCSR bit 2 = 1).
	 * 3. Clear PLL1 DP_CONFIG AREN (bit 1 = 0).
	 * 4. Program PLL1 for ~864 MHz (OP=0x80, MFN=180, MFD=179).
	 * 5. Manually restart PLL1 (DP_CTL = 0x1236: PLM=1, restart & enable).
	 */
	ldr	r1, [r8, #MXC_CCM_CCSR]
	bic	r1, r1, #(0x3 << 7)
	str	r1, [r8, #MXC_CCM_CCSR]

	ldr	r1, [r8, #MXC_CCM_CCSR]
	orr	r1, r1, #0x4
	str	r1, [r8, #MXC_CCM_CCSR]

	ldr	r1, [r12, #MXC_PLL_DP_CONFIG]
	bic	r1, r1, #0x2
	str	r1, [r12, #MXC_PLL_DP_CONFIG]

	mov	r1, #0x80
	str	r1, [r12, #MXC_PLL_DP_OP]
	str	r1, [r12, #MXC_PLL_DP_HFS_OP]

	mov	r1, #180
	str	r1, [r12, #MXC_PLL_DP_MFN]
	str	r1, [r12, #MXC_PLL_DP_HFS_MFN]

	mov	r1, #179
	str	r1, [r12, #MXC_PLL_DP_MFD]
	str	r1, [r12, #MXC_PLL_DP_HFS_MFD]

	ldr	r1, =0x00001236
	str	r1, [r12, #MXC_PLL_DP_CTL]

	/* Enter i.MX50 STOP mode */
	dsb
	isb
	wfi
	nop
	nop
	nop
	nop

	/*
	 * i.MX50 PLL1 lock erratum workaround (exit):
	 * 1. Wait for PLL1 lock (DP_CTL bit 0 == 1) at 864 MHz.
	 * 2. Update MFN/HFS_MFN = 60 (800 MHz).
	 * 3. Assert DP_CONFIG LDREQ (bit 0) and poll until clear.
	 * 4. Delay ~4 us (~100 iterations at 24 MHz) past instability window.
	 * 5. Switch ARM clock back to PLL1 (CCM_CCSR bit 2 = 0).
	 */
1:
	ldr	r1, [r12, #MXC_PLL_DP_CTL]
	tst	r1, #0x1
	beq	1b

	mov	r1, #60
	str	r1, [r12, #MXC_PLL_DP_MFN]
	str	r1, [r12, #MXC_PLL_DP_HFS_MFN]

	ldr	r1, [r12, #MXC_PLL_DP_CONFIG]
	orr	r1, r1, #0x1
	str	r1, [r12, #MXC_PLL_DP_CONFIG]

2:
	ldr	r1, [r12, #MXC_PLL_DP_CONFIG]
	tst	r1, #0x1
	bne	2b

	mov	r1, #100
3:
	subs	r1, r1, #1
	bge	3b

	ldr	r1, [r8, #MXC_CCM_CCSR]
	bic	r1, r1, #0x4
	str	r1, [r8, #MXC_CCM_CCSR]

	/* Start Databahn controller (CTL_REG0 bit 0 = 1) */
	ldr	r0, [r6, #DATABAHN_CTL_REG0]
	orr	r0, r0, #0x1
	str	r0, [r6, #DATABAHN_CTL_REG0]

	/* Wait for PHY ready (PHY_REG25 +0x264 bits [31:1] != 0) */
loop_phy:
	ldr	r0, [r6, #DATABAHN_PHY_REG25]
	bic	r0, r0, #0x1
	cmp	r0, #0
	beq	loop_phy

	/* Exit LPDDR2 self-refresh (CTL_REG19 bit 0 = 0) */
	ldr	r0, [r6, #DATABAHN_CTL_REG19]
	bic	r0, r0, #0x1
	str	r0, [r6, #DATABAHN_CTL_REG19]

	/* Wait for CKE_STATUS == 1 (CTL_REG63 +0xfc bit 16 == 1) */
loop_cke1:
	ldr	r0, [r6, #DATABAHN_CTL_REG63]
	tst	r0, #0x10000
	beq	loop_cke1

	/* Invalidate L1 instruction cache */
	mov	r0, #0
	mcr	p15, 0, r0, c7, c5, 0

	/* Invalidate L1 and L2 data/unified caches by set/way */
	mrc	p15, 1, r0, c0, c0, 1		@ Read CLIDR
	ands	r3, r0, #0x07000000
	mov	r3, r3, lsr #23
	beq	finished_invalidate
	mov	r10, #0
loop1_invalidate:
	add	r2, r10, r10, lsr #1
	mov	r1, r0, lsr r2
	and	r1, r1, #7
	cmp	r1, #2
	blt	skip_invalidate
	mcr	p15, 2, r10, c0, c0, 0		@ Write CSSELR
	isb
	mrc	p15, 1, r1, c0, c0, 0		@ Read CCSIDR
	and	r2, r1, #7
	add	r2, r2, #4
	ldr	r4, =0x3ff
	ands	r4, r4, r1, lsr #3
	clz	r5, r4
	ldr	r7, =0x7fff
	ands	r7, r7, r1, lsr #13
loop2_invalidate:
	mov	r9, r4
loop3_invalidate:
	orr	r11, r10, r9, lsl r5
	orr	r11, r11, r7, lsl r2
	mcr	p15, 0, r11, c7, c6, 2		@ Invalidate by set/way
	subs	r9, r9, #1
	bge	loop3_invalidate
	subs	r7, r7, #1
	bge	loop2_invalidate
skip_invalidate:
	add	r10, r10, #2
	cmp	r3, r10
	bgt	loop1_invalidate
finished_invalidate:
	dsb

	/* Re-enable Cortex-A8 integrated L2 cache */
	mrc	p15, 0, r0, c1, c0, 1
	orr	r0, r0, #ARM_AUXCR_L2EN
	mcr	p15, 0, r0, c1, c0, 1

	/* Re-enable L1 I/D caches */
	mrc	p15, 0, r0, c1, c0, 0
	orr	r0, r0, #ARM_CTRL_ICACHE
	orr	r0, r0, #ARM_CTRL_DCACHE
	mcr	p15, 0, r0, c1, c0, 0
	dsb
	isb

	ldmfd	sp!, {r4-r12, pc}
SYM_FUNC_END(imx50_suspend)

	/* Keep literal pool inside [imx50_suspend, imx50_suspend_sz) for fncpy(). */
	.ltorg

SYM_DATA_START(imx50_suspend_sz)
	.word	. - imx50_suspend
SYM_DATA_END(imx50_suspend_sz)
