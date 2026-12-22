// SPDX-License-Identifier: GPL-2.0-only
/*
 * Measured Celeste PLL1 route for the private clk-imx5.c extension.
 * The provider has fixed output ratios. It never retunes a shared PLL,
 * selects an alternate PLL or changes DRAM and CPU operating points.
 * See clock_mx50_yoshime.c and crm_regs.h in Amazon's 5.6.1.1 sources.
 */
#include <linux/bitfield.h>
#include <linux/clk-provider.h>
#include <linux/init.h>
#include <linux/iopoll.h>
#include <dt-bindings/clock/imx5-clock.h>
#include "clk.h"

#define CCSR			0x0c
#define CCGR6			0x80
#define CCGR7			0x84
#define CSR2			0x8c
#define CLKSEQ_BYPASS		0x90
#define EPDC_PIX		0xa0
#define EPDC_AXI		0xa8
#define ROOT_GATE		GENMASK(31, 30)
#define AXI_AUTO_SLOW		BIT(9)
#define AXI_SLOW_DIV		GENMASK(8, 6)
#define AXI_DIV			GENMASK(5, 0)
#define PIX_PRED		GENMASK(13, 12)
#define PIX_PODF		GENMASK(11, 0)
#define PLL1_STEP		BIT(2)
#define PLL1_RATE		800000000UL

struct epdc_clock {
	struct clk_hw hw;
	void __iomem *base;
	u32 reg;
	u32 busy;
	u32 gate;
	u8 mux_shift;
	u8 divisor;
};

static inline struct epdc_clock *to_epdc_clk(struct clk_hw *hw)
{
	return container_of(hw, struct epdc_clock, hw);
}

static struct epdc_clock axi = {
	.reg = EPDC_AXI, .busy = BIT(4), .gate = GENMASK(17, 16),
	.mux_shift = 4, .divisor = 4,
};

static struct epdc_clock pix = {
	.reg = EPDC_PIX, .busy = BIT(8), .gate = GENMASK(11, 10),
	.mux_shift = 12, .divisor = 20,
};

/* All fields shared with other consumers use the i.MX CCM lock. */
static void epdc_modify(struct epdc_clock *c, u32 reg, u32 clear, u32 set)
{
	u32 value = readl(c->base + reg);

	writel((value & ~clear) | set, c->base + reg);
}

static void epdc_gate_off(struct epdc_clock *c)
{
	u32 clear = ROOT_GATE;

	if (c->reg == EPDC_AXI)
		clear |= AXI_AUTO_SLOW;
	epdc_modify(c, c->reg, clear, 0);
	epdc_modify(c, CCGR6, c->gate, 0);
}

static int epdc_wait(struct epdc_clock *c)
{
	u32 val;

	return readl_poll_timeout(c->base + CSR2, val, !(val & c->busy), 5, 2000);
}

/*
 * Preparing is allowed to sleep and can return a handshake error to the
 * consumer. Prepare also repairs stale divider state inherited at handoff.
 * In particular, never assume the vendor OS configured the display.
 */
static int epdc_prepare(struct clk_hw *hw)
{
	struct epdc_clock *c = to_epdc_clk(hw);
	unsigned long flags;
	u32 mask, value;
	int ret;
	pr_debug("EY21 clock prepare %s begin\n", clk_hw_get_name(hw));

	if (clk_hw_get_rate(clk_hw_get_parent(hw)) != PLL1_RATE ||
	    (readl(c->base + CCSR) & PLL1_STEP))
		return -ERANGE;
	if (c->reg == EPDC_PIX) {
		mask = PIX_PRED | PIX_PODF;
		value = FIELD_PREP(PIX_PRED, 1) | FIELD_PREP(PIX_PODF, c->divisor);
	} else {
		mask = AXI_DIV | AXI_SLOW_DIV;
		value = FIELD_PREP(AXI_DIV, c->divisor) | FIELD_PREP(AXI_SLOW_DIV, 5);
	}

	spin_lock_irqsave(&imx_ccm_lock, flags);
	epdc_gate_off(c);
	spin_unlock_irqrestore(&imx_ccm_lock, flags);
	ret = epdc_wait(c);
	if (ret)
		return ret;
	pr_debug("EY21 clock prepare %s gated\n", clk_hw_get_name(hw));

	spin_lock_irqsave(&imx_ccm_lock, flags);
	epdc_modify(c, CLKSEQ_BYPASS, 3U << c->mux_shift, 2U << c->mux_shift);
	epdc_modify(c, c->reg, mask, value);
	spin_unlock_irqrestore(&imx_ccm_lock, flags);
	ret = epdc_wait(c);
	if (ret)
		return ret;
	if (((readl(c->base + CLKSEQ_BYPASS) >> c->mux_shift) & 3) != 2 ||
	    (readl(c->base + c->reg) & mask) != value)
		return -EIO;
	pr_debug("EY21 clock prepare %s complete\n", clk_hw_get_name(hw));
	return 0;
}

static int epdc_is_enabled(struct clk_hw *hw)
{
	struct epdc_clock *c = to_epdc_clk(hw);

	return (readl(c->base + CCGR6) & c->gate) == c->gate &&
	       (readl(c->base + c->reg) & ROOT_GATE) == ROOT_GATE;
}

static int epdc_enable(struct clk_hw *hw)
{
	struct epdc_clock *c = to_epdc_clk(hw);
	unsigned long flags;
	u32 set = ROOT_GATE;
	int ret = 0;

	if (c->reg == EPDC_AXI)
		set |= AXI_AUTO_SLOW;
	spin_lock_irqsave(&imx_ccm_lock, flags);
	epdc_modify(c, CCGR6, 0, c->gate);
	epdc_modify(c, c->reg, 0, set);
	if (!epdc_is_enabled(hw)) {
		epdc_gate_off(c);
		ret = -EIO;
	}
	spin_unlock_irqrestore(&imx_ccm_lock, flags);
	pr_debug("EY21 clock enable %s result=%d\n", clk_hw_get_name(hw), ret);
	return ret;
}

static void epdc_disable(struct clk_hw *hw)
{
	struct epdc_clock *c = to_epdc_clk(hw);
	unsigned long flags;

	spin_lock_irqsave(&imx_ccm_lock, flags);
	epdc_gate_off(c);
	spin_unlock_irqrestore(&imx_ccm_lock, flags);
}

static unsigned long epdc_rate(struct clk_hw *hw, unsigned long parent_rate)
{
	return parent_rate / to_epdc_clk(hw)->divisor;
}

static const struct clk_ops epdc_ops = {
	.prepare = epdc_prepare,
	.enable = epdc_enable,
	.disable = epdc_disable,
	.is_enabled = epdc_is_enabled,
	.recalc_rate = epdc_rate,
};

static struct clk *__init epdc_register(void __iomem *base, struct epdc_clock *c,
					const char *name)
{
	static const char * const parent[] = { "pll1_sw" };
	const struct clk_init_data init = {
		.name = name, .ops = &epdc_ops,
		.parent_names = parent, .num_parents = ARRAY_SIZE(parent),
	};

	c->base = base;
	c->hw.init = &init;
	return clk_register(NULL, &c->hw);
}

void __init imx50_pw1_epdc_clocks(void __iomem *base, struct clk **clks)
{
	clks[IMX5_CLK_EPDC_APBH] = imx_clk_gate2("epdc_apbh", "ahb", base + CCGR7, 20);
	clks[IMX5_CLK_EPDC_AXI] = epdc_register(base, &axi, "epdc_axi");
	clks[IMX5_CLK_EPDC_PIX] = epdc_register(base, &pix, "epdc_pix");
}
