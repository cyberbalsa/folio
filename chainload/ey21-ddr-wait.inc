// SPDX-License-Identifier: GPL-2.0-only
/*
 * Optional EY21 idle experiment. USB AHB and APBH hold ddr_clk and its
 * secondary sys_clk in clock_mx50_yoshime.c. Our USB gadget stays bound
 * for the lifetime of this RAM trial. The common i.MX5 tree has neither
 * dependency. Promote only the three measured RUN gates to RUN+WAIT
 * before peripheral probing. Do not touch PLLs, muxes or dividers.
 */
static void __init ey21_hold_ddr_in_wait(void __iomem *base)
{
	u32 bypass, sys, gate, ddr, ctl55;
	void __iomem *databahn;

	if (!of_machine_is_compatible("amazon,kindle-paperwhite"))
		return;

	bypass = readl(base + 0x90);
	sys = readl(base + 0x94);
	gate = readl(base + 0x80);
	ddr = readl(base + 0x98);
	/* Limit to this reader's PLL-fed SYS and asynchronous DDR route. */
	if ((bypass & 3) != 3 || (sys & ~BIT(29)) != 0x10000044 ||
	    (ddr & ~BIT(31)) != 0x40000003 || !(gate & BIT(30))) {
		pr_warn("EY21 DDR test skipped: unexpected clock route\n");
		return;
	}
	databahn = ioremap(0x14000000, SZ_4K);
	if (!databahn)
		return;
	ctl55 = readl(databahn + 0xdc);
	iounmap(databahn);
	if ((ctl55 & GENMASK(17, 16)) != 0) {
		pr_warn("EY21 DDR test skipped: unexpected sync mode\n");
		return;
	}
	/* Same enable order as the vendor clock dependencies. */
	writel(sys | BIT(29), base + 0x94);
	writel(gate | BIT(31), base + 0x80);
	writel(ddr | BIT(31), base + 0x98);
	pr_info("EY21 WAIT test SYS=%#x CCGR6=%#x DDR=%#x\n",
		readl(base + 0x94), readl(base + 0x80), readl(base + 0x98));
}
