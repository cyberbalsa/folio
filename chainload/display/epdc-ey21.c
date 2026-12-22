// SPDX-License-Identifier: GPL-2.0
/*
 * Amazon Kindle Paperwhite EY21 i.MX50 EPDC framebuffer driver.
 * Adapted from AKoo7/kindle-d01200-mainline-port a480fed0318b7c8f6f06552545fc40ae727a4bf4.
 *
 * Ported from the Amazon GPL release 5.3.2.1 linux-2.6.31 driver
 * drivers/video/mxc/mxc_epdc_fb.c (Copyright Freescale Semiconductor and
 * Amazon Technologies).  The original driver used the i.MX PxP DMA engine to
 * convert and rotate the 8-bit framebuffer into the EPDC update buffer.  This
 * port performs that conversion in software and drives the EPDC
 * synchronously, since mainline Linux has neither an EPDC driver nor a PxP
 * dmaengine API. This EY21 adaptation uses the device's private waveform and
 * VCOM calibration, live PMIC temperature, and Celeste panel timing.
 */

#include <linux/module.h>
#include <linux/kernel.h>
#include <linux/platform_device.h>
#include <linux/pm.h>
#include <linux/of.h>
#include <linux/of_address.h>
#include <linux/io.h>
#include <linux/clk.h>
#include <linux/delay.h>
#include <linux/jiffies.h>
#include <linux/mutex.h>
#include <linux/workqueue.h>
#include <linux/regulator/consumer.h>
#include <linux/firmware.h>
#include <linux/dma-mapping.h>
#include <linux/vmalloc.h>
#include <linux/mm.h>
#include <linux/slab.h>
#include <linux/uaccess.h>
#include <linux/fb.h>
#include <linux/i2c.h>
#include <linux/gpio/consumer.h>
#include <linux/regmap.h>
#include <linux/regulator/tps65185-ey21.h>
#include <linux/pinctrl/consumer.h>
#include "mxcfb.h"

#include "epdc_regs.h"

void __iomem *epdc_base;

#define DRIVER_NAME		"mxc_epdc_fb"
#define EPDC_WAVEFORM_FW	"pw1/panel.wrf"

#define PANEL_W			1024
#define PANEL_H			758
#define FB_W			758
#define FB_H			1024
#define FB_VIRT_W		ALIGN(FB_W, 32)
#define FB_VIRT_H		(ALIGN(FB_H, 128) * FB_NUM_SCREENS)
#define FB_NUM_SCREENS		4

#define EPDC_MAX_PIX_SIZE	PAGE_ALIGN(FB_VIRT_W * ALIGN(FB_H, 128))
#define EPDC_MAP_SIZE		(EPDC_MAX_PIX_SIZE * FB_NUM_SCREENS)
#define EPDC_WB_SIZE		(PANEL_W * PANEL_H * 2)
#define EPDC_TEMP_CACHE_MS	15000
#define EPDC_PWRDOWN_MAX_MS	10000
/* VCOM must come from the device-specific calibration property. */

#define EPDC_IRQ_WB		EPDC_IRQ_WB_CMPLT_IRQ
#define EY21_IRQS (BIT(0) | EPDC_IRQ_WB | EPDC_IRQ_TCE_UNDERRUN_IRQ | \
		   EPDC_IRQ_FRAME_END_IRQ | EPDC_IRQ_BUS_ERROR_IRQ | EPDC_IRQ_LUT_COL_IRQ)

struct waveform_data_header {
	unsigned int wi0;
	unsigned int wi1;
	unsigned int wi2;
	unsigned int wi3;
	unsigned int wi4;
	unsigned int wi5;
	unsigned int wi6;
	unsigned int xwia:24;
	unsigned int cs1:8;
	unsigned int wmta:24;
	unsigned int fvsn:8;
	unsigned int luts:8;
	unsigned int mc:8;
	unsigned int trc:8;
	unsigned int reserved0_0:8;
	unsigned int eb:8;
	unsigned int sb:8;
	unsigned int reserved0_1:8;
	unsigned int reserved0_2:8;
	unsigned int reserved0_3:8;
	unsigned int reserved0_4:8;
	unsigned int reserved0_5:8;
	unsigned int cs2:8;
};

struct epdc_fb {
	struct device *dev;
	struct fb_info *info;
	struct mutex lock;
	struct clk_bulk_data clocks[3];
	struct pinctrl *pins;
	struct pinctrl_state *active, *idle;
	struct gpio_desc *gate_start, *source_enable;
	struct regmap *temperature;
	u32 vcom_uv;

	struct regulator *vposneg;
	struct regulator *vcom;

	void *fb_mem;
	dma_addr_t wf_phys;
	void *wf_virt;
	size_t wf_size;
	dma_addr_t wb_phys;
	void *wb_virt;
	dma_addr_t upd_phys;
	void *upd_virt;

	bool powered;
	bool hw_ready;
	struct delayed_work powerdown_work;
	unsigned long powerdown_deadline;
	bool powerdown_armed;
	unsigned int updates_since_init;
	/* Independent cleaning cadence for frequently edited 32x32 cells. */
	u16 hits[DIV_ROUND_UP(PANEL_H, 32)][DIV_ROUND_UP(PANEL_W, 32)];
	bool use_cmap;
	u8 lut_map[256];

	s8 temp_bounds[256];
	unsigned int temp_entries;
	unsigned int temp_index;
	int temp_cached;
	unsigned long temp_jiffies;
	bool temp_valid;
	unsigned int mode_count;

	struct mxcfb_waveform_modes wv_modes;
	u32 pseudo_palette[16];

	unsigned int fb_offset;
	int blank;
	int pause;
};

/* Privileged bring-up checkpoints. Nonzero values return EAGAIN after a
 * bounded stage with clocks/rails released; zero permits a real refresh. */
static unsigned int bringup_step;
static unsigned int clean_every;
static unsigned int pwrdown_delay = 1000;
module_param(clean_every, uint, 0600);
MODULE_PARM_DESC(clean_every, "Full images between panel initializations (0 disables periodic cleaning)");
module_param(bringup_step, uint, 0600);
MODULE_PARM_DESC(bringup_step, "0=refresh, 1=lock, 2=clocks, 3=reset, 4=rails, 5=log, 6=APBH, 7=AXI");
module_param(pwrdown_delay, uint, 0644);
MODULE_PARM_DESC(pwrdown_delay, "Delay in ms before powering down EPDC rails (0=immediate, max 10000)");

static const struct mxcfb_waveform_modes default_wv_modes = {
	.mode_init	= 0,
	.mode_du	= 1,
	.mode_gc4	= 2,
	.mode_gc8	= 2,
	.mode_gc16	= 2,
	.mode_gc16_fast	= 3,
	.mode_gc32	= 2,
	.mode_gl16	= 5,
	.mode_gl16_fast	= 6,
	.mode_a2	= 4,
	.mode_du4	= 7,
};

static unsigned int epdc_temp_index_for(struct epdc_fb *fb, int temp_c);
static int epdc_read_temperature(struct epdc_fb *fb, int *temp)
{
	int ret;

	if (fb->temp_valid &&
	    time_before(jiffies, fb->temp_jiffies + msecs_to_jiffies(EPDC_TEMP_CACHE_MS))) {
		*temp = fb->temp_cached;
		return 0;
	}
	ret = ey21_read_temperature(fb->temperature, temp);
	if (ret)
		return ret;
	fb->temp_cached = *temp;
	fb->temp_jiffies = jiffies;
	fb->temp_valid = true;
	fb->temp_index = epdc_temp_index_for(fb, *temp);
	return 0;
}

static inline void epdc_set_temp(u32 temp)
{
	writel(temp, EPDC_TEMP);
}

static inline bool epdc_is_lut_active(u32 lut_num)
{
	return !!(readl(EPDC_STATUS_LUTS) & (1u << lut_num));
}

static void epdc_submit_update_regs(u32 lut_num, u32 waveform_mode,
				    u32 update_mode, bool use_fixed,
				    u8 fixed_pixel)
{
	u32 reg_val = 0;

	if (use_fixed) {
		reg_val = ((fixed_pixel << EPDC_UPD_FIXED_FIXNP_OFFSET) &
			   EPDC_UPD_FIXED_FIXNP_MASK) |
			  EPDC_UPD_FIXED_FIXNP_EN;
		writel(reg_val, EPDC_UPD_FIXED);
		reg_val = EPDC_UPD_CTRL_USE_FIXED;
	} else {
		writel(0, EPDC_UPD_FIXED);
	}

	reg_val |= ((lut_num << EPDC_UPD_CTRL_LUT_SEL_OFFSET) &
		    EPDC_UPD_CTRL_LUT_SEL_MASK) |
		   ((waveform_mode << EPDC_UPD_CTRL_WAVEFORM_MODE_OFFSET) &
		    EPDC_UPD_CTRL_WAVEFORM_MODE_MASK) |
		   (update_mode & 0xff);

	writel(reg_val, EPDC_UPD_CTRL);
}

static void epdc_set_horizontal_timing(u32 horiz_start, u32 horiz_end,
				       u32 hsync_width, u32 hsync_line_length)
{
	u32 reg_val;

	reg_val = ((hsync_width << EPDC_TCE_HSCAN1_LINE_SYNC_WIDTH_OFFSET) &
		   EPDC_TCE_HSCAN1_LINE_SYNC_WIDTH_MASK) |
		  ((hsync_line_length << EPDC_TCE_HSCAN1_LINE_SYNC_OFFSET) &
		   EPDC_TCE_HSCAN1_LINE_SYNC_MASK);
	writel(reg_val, EPDC_TCE_HSCAN1);

	reg_val = ((horiz_start << EPDC_TCE_HSCAN2_LINE_BEGIN_OFFSET) &
		   EPDC_TCE_HSCAN2_LINE_BEGIN_MASK) |
		  ((horiz_end << EPDC_TCE_HSCAN2_LINE_END_OFFSET) &
		   EPDC_TCE_HSCAN2_LINE_END_MASK);
	writel(reg_val, EPDC_TCE_HSCAN2);
}

static void epdc_set_vertical_timing(u32 vert_start, u32 vert_end,
				     u32 vsync_width)
{
	u32 reg_val;

	reg_val = ((vert_start << EPDC_TCE_VSCAN_FRAME_BEGIN_OFFSET) &
		   EPDC_TCE_VSCAN_FRAME_BEGIN_MASK) |
		  ((vert_end << EPDC_TCE_VSCAN_FRAME_END_OFFSET) &
		   EPDC_TCE_VSCAN_FRAME_END_MASK) |
		  ((vsync_width << EPDC_TCE_VSCAN_FRAME_SYNC_OFFSET) &
		   EPDC_TCE_VSCAN_FRAME_SYNC_MASK);
	writel(reg_val, EPDC_TCE_VSCAN);
}

/*
 * Celeste panel timing from the Amazon board file.
 * Native resolution 1024x758, pixel clock 40 MHz.
 */
static int epdc_init_settings(struct epdc_fb *fb)
{
	u32 reg_val;
	int i;

	/* Reset */
	writel(EPDC_CTRL_SFTRST, EPDC_CTRL_SET);
	for (i = 0; i < 1000; i++) {
		if (readl(EPDC_CTRL) & EPDC_CTRL_CLKGATE)
			break;
		udelay(10);
	}
	if (!(readl(EPDC_CTRL) & EPDC_CTRL_CLKGATE)) return -ETIMEDOUT;

	writel(EPDC_CTRL_SFTRST, EPDC_CTRL_CLEAR);
	writel(EPDC_CTRL_CLKGATE, EPDC_CTRL_CLEAR);
	for (i = 0; i < 1000; i++) {
		if (!(readl(EPDC_CTRL) &
		      (EPDC_CTRL_SFTRST | EPDC_CTRL_CLKGATE)))
			break;
		udelay(10);
	}

	if (readl(EPDC_CTRL) & (EPDC_CTRL_SFTRST | EPDC_CTRL_CLKGATE)) return -ETIMEDOUT;

	/* EPDC_CTRL: no data swizzling */
	reg_val = readl(EPDC_CTRL);
	reg_val &= ~(EPDC_CTRL_UPD_DATA_SWIZZLE_MASK |
		     EPDC_CTRL_LUT_DATA_SWIZZLE_MASK);
	reg_val |= EPDC_CTRL_UPD_DATA_SWIZZLE_NO_SWAP |
		   EPDC_CTRL_LUT_DATA_SWIZZLE_NO_SWAP;
	writel(reg_val, EPDC_CTRL_SET);

	/* EPDC_FORMAT: 2bit TFT, 4bit buffer pixel format P4N */
	reg_val = EPDC_FORMAT_TFT_PIXEL_FORMAT_2BIT |
		  EPDC_FORMAT_BUF_PIXEL_FORMAT_P4N |
		  ((0x0 << EPDC_FORMAT_DEFAULT_TFT_PIXEL_OFFSET) &
		   EPDC_FORMAT_DEFAULT_TFT_PIXEL_MASK);
	writel(reg_val, EPDC_FORMAT);

	/* EPDC_FIFOCTRL */
	reg_val = ((100 << EPDC_FIFOCTRL_FIFO_INIT_LEVEL_OFFSET) &
		   EPDC_FIFOCTRL_FIFO_INIT_LEVEL_MASK) |
		  ((200 << EPDC_FIFOCTRL_FIFO_H_LEVEL_OFFSET) &
		   EPDC_FIFOCTRL_FIFO_H_LEVEL_MASK) |
		  ((100 << EPDC_FIFOCTRL_FIFO_L_LEVEL_OFFSET) &
		   EPDC_FIFOCTRL_FIFO_L_LEVEL_MASK);
	writel(reg_val, EPDC_FIFOCTRL);

	epdc_set_temp(fb->temp_index);

	/* Screen resolution */
	reg_val = (PANEL_H << EPDC_RES_VERTICAL_OFFSET) | PANEL_W;
	writel(reg_val, EPDC_RES);

	/*
	 * EPDC_TCE_CTRL:
	 * VSCAN_HOLDOFF = 4, VCOM_MODE = manual, PIXELS_PER_SDCLK = 4
	 */
	reg_val = ((4 << EPDC_TCE_CTRL_VSCAN_HOLDOFF_OFFSET) &
		   EPDC_TCE_CTRL_VSCAN_HOLDOFF_MASK) |
		  EPDC_TCE_CTRL_PIXELS_PER_SDCLK_4;
	writel(reg_val, EPDC_TCE_CTRL);

	/* Celeste margins and sync widths. */
	epdc_set_horizontal_timing(12, 76, 12, 12);
	epdc_set_vertical_timing(4, 5, 2);

	/* EPDC_TCE_OE: sdoed 10/20, sdoez 10/20 */
	reg_val = ((10 << EPDC_TCE_OE_SDOED_WIDTH_OFFSET) &
		   EPDC_TCE_OE_SDOED_WIDTH_MASK) |
		  ((20 << EPDC_TCE_OE_SDOED_DLY_OFFSET) &
		   EPDC_TCE_OE_SDOED_DLY_MASK) |
		  ((10 << EPDC_TCE_OE_SDOEZ_WIDTH_OFFSET) &
		   EPDC_TCE_OE_SDOEZ_WIDTH_MASK) |
		  ((20 << EPDC_TCE_OE_SDOEZ_DLY_OFFSET) &
		   EPDC_TCE_OE_SDOEZ_DLY_MASK);
	writel(reg_val, EPDC_TCE_OE);

	writel(0x0, EPDC_TCE_TIMING1);

	reg_val = ((524 << EPDC_TCE_TIMING2_GDCLK_HP_OFFSET) &
		   EPDC_TCE_TIMING2_GDCLK_HP_MASK) |
		  ((25 << EPDC_TCE_TIMING2_GDSP_OFFSET_OFFSET) &
		   EPDC_TCE_TIMING2_GDSP_OFFSET_MASK);
	writel(reg_val, EPDC_TCE_TIMING2);

	reg_val = ((0 << EPDC_TCE_TIMING3_GDOE_OFFSET_OFFSET) &
		   EPDC_TCE_TIMING3_GDOE_OFFSET_MASK) |
		  ((19 << EPDC_TCE_TIMING3_GDCLK_OFFSET_OFFSET) &
		   EPDC_TCE_TIMING3_GDCLK_OFFSET_MASK);
	writel(reg_val, EPDC_TCE_TIMING3);

	/* EPDC_TCE_SDCFG: one CE, SDCLK_HOLD, SDSHR, FLIP_PIXELS */
	reg_val = EPDC_TCE_SDCFG_SDCLK_HOLD | EPDC_TCE_SDCFG_SDSHR |
		  ((1 << EPDC_TCE_SDCFG_NUM_CE_OFFSET) &
		   EPDC_TCE_SDCFG_NUM_CE_MASK) |
		  EPDC_TCE_SDCFG_SDDO_REFORMAT_FLIP_PIXELS |
		  ((PANEL_W << EPDC_TCE_SDCFG_PIXELS_PER_CE_OFFSET) &
		   EPDC_TCE_SDCFG_PIXELS_PER_CE_MASK);
	writel(reg_val, EPDC_TCE_SDCFG);

	writel(EPDC_TCE_SDCFG_GDRL, EPDC_TCE_GDCFG);

	reg_val = EPDC_TCE_POLARITY_SDLE_POL_ACTIVE_HIGH |
		  EPDC_TCE_POLARITY_SDOE_POL_ACTIVE_HIGH |
		  EPDC_TCE_POLARITY_GDOE_POL_ACTIVE_HIGH;
	writel(reg_val, EPDC_TCE_POLARITY);

	writel(EPDC_IRQ_TCE_UNDERRUN_IRQ, EPDC_IRQ_MASK);

	/* EPDC_GPIO: PWRCOM, PWRCTRL and BDR low */
	reg_val = readl(EPDC_GPIO) &
		  ~(EPDC_GPIO_PWRCOM | EPDC_GPIO_PWRCTRL_MASK |
		    EPDC_GPIO_BDR_MASK);
	writel(reg_val, EPDC_GPIO);
	return 0;
}



static int epdc_wait_lut(struct epdc_fb *fb, unsigned int lut,
			 unsigned int timeout_ms, const char *tag)
{
	unsigned long timeout = jiffies + msecs_to_jiffies(timeout_ms);
	bool wb_seen = false, lut_seen = false, active_seen = false;
	unsigned int frames = 0, underruns = 0;
	u32 irq = 0;

	while (time_before(jiffies, timeout)) {
		irq = readl(EPDC_IRQ);
		if (irq & (EPDC_IRQ_BUS_ERROR_IRQ | EPDC_IRQ_LUT_COL_IRQ)) {
			dev_err(fb->dev, "%s: EPDC fault irq=%#x\n", tag, irq);
			break;
		}
		active_seen |= epdc_is_lut_active(lut);
		if (irq & EPDC_IRQ_FRAME_END_IRQ) {
			frames++;
			writel(EPDC_IRQ_FRAME_END_IRQ, EPDC_IRQ_CLEAR);
		}
		if (irq & EPDC_IRQ_WB)
			wb_seen = true;
		if (irq & (1u << lut))
			lut_seen = true;
		if (irq & EPDC_IRQ_TCE_UNDERRUN_IRQ) {
			underruns++;
			writel(EPDC_IRQ_TCE_UNDERRUN_IRQ, EPDC_IRQ_CLEAR);
		}
		if (wb_seen && lut_seen && !epdc_is_lut_active(lut))
			break;
		usleep_range(1000, 2000);
	}

	writel(EY21_IRQS, EPDC_IRQ_MASK_CLEAR);
	writel(EY21_IRQS, EPDC_IRQ_CLEAR);
	if (irq & (EPDC_IRQ_BUS_ERROR_IRQ | EPDC_IRQ_LUT_COL_IRQ)) {
		dev_err(fb->dev, "%s bus/col error: irq=%#x status=%#x\n",
			tag, irq, readl(EPDC_STATUS));
		return -EIO;
	}
	dev_dbg(fb->dev, "%s: wb=%d active=%d lut_done=%d frames=%u underruns=%u status=%#x gpio=%#x\n",
		 tag, wb_seen, active_seen, lut_seen, frames, underruns,
		 readl(EPDC_STATUS), readl(EPDC_GPIO));

	/* An IRQ alone is not completion while the selected LUT is still active. */
	if (!wb_seen || !lut_seen || epdc_is_lut_active(lut)) {
		dev_err(fb->dev,
			"%s timeout: irq=0x%x status=0x%x luts=0x%x wb=%d\n",
			tag, irq, readl(EPDC_STATUS), readl(EPDC_STATUS_LUTS),
			wb_seen);
		return -ETIMEDOUT;
	}
	if (!active_seen || !frames || underruns) {
		dev_err(fb->dev,
			"%s failed: active=%d frames=%u underruns=%u status=%#x\n",
			tag, active_seen, frames, underruns, readl(EPDC_STATUS));
		return -EIO;
	}
	return 0;
}

static int epdc_submit_update(struct epdc_fb *fb, dma_addr_t addr,
			      u32 left, u32 top, u32 width, u32 height,
			      u32 waveform_mode, u32 update_mode, bool use_fixed,
			      u8 fixed_pixel, unsigned int timeout_ms,
			      const char *tag)
{
	unsigned long start = jiffies;
	int ret;

	if (regulator_is_enabled(fb->vposneg) != 1)
		return -EIO;
	writel(EY21_IRQS, EPDC_IRQ_CLEAR);
	writel(EY21_IRQS, EPDC_IRQ_MASK);

	writel(addr, EPDC_UPD_ADDR);
	writel((top << EPDC_UPD_CORD_YCORD_OFFSET) | left, EPDC_UPD_CORD);
	writel((height << EPDC_UPD_SIZE_HEIGHT_OFFSET) | width,
	       EPDC_UPD_SIZE);
	epdc_set_temp(fb->temp_index);

	epdc_submit_update_regs(0, waveform_mode, update_mode, use_fixed,
				fixed_pixel);

	ret = epdc_wait_lut(fb, 0, timeout_ms, tag);
	if (!ret && regulator_is_enabled(fb->vposneg) != 1) {
		dev_err(fb->dev, "%s: PWR_GOOD lost during scan\n", tag);
		ret = -EIO;
	}
	if (!ret)
		dev_dbg(fb->dev,
			"%s done in %u ms (wf=%u upd=%u %ux%u@%u,%u temp_idx=%u)\n",
			tag, jiffies_to_msecs(jiffies - start), waveform_mode,
			update_mode, width, height, left, top, fb->temp_index);
	return ret;
}



/* Keep the APBH access clock running while preparing and unpreparing EPDC
 * clocks. clk_bulk_prepare_enable() on all three would prepare AXI/pixel
 * while their access prerequisite was still only prepared, not enabled. */
static int epdc_clocks_on(struct epdc_fb *fb)
{
 int ret = clk_prepare_enable(fb->clocks[0].clk);
 if (ret) return ret;
 ret = clk_bulk_prepare_enable(2, &fb->clocks[1]);
 if (ret) clk_disable_unprepare(fb->clocks[0].clk);
 return ret;
}

static void epdc_clocks_off(struct epdc_fb *fb)
{
 clk_bulk_disable_unprepare(2, &fb->clocks[1]);
 clk_disable_unprepare(fb->clocks[0].clk);
}

/* Celeste routes VCOM_CTRL to ALT0 PWRCOM. Keep it low until the PMIC
 * qualifies the rails and the volatile selector matches this panel.
 */
static int epdc_pwrcom(bool on)
{
	u32 value = readl(EPDC_GPIO) & ~EPDC_GPIO_PWRCOM;

	writel(value | (on ? EPDC_GPIO_PWRCOM : 0), EPDC_GPIO);
	return !!(readl(EPDC_GPIO) & EPDC_GPIO_PWRCOM) == on ? 0 : -EIO;
}

static int epdc_powerdown(struct epdc_fb *fb)
{
	int ret, err;

	fb->powerdown_armed = false;
	if (!fb->powered)
		return 0;
	ret = epdc_pwrcom(false);
	err = regulator_disable(fb->vcom);
	ret = ret ?: err;
	err = regulator_disable(fb->vposneg);
	ret = ret ?: err;
	writel(EPDC_CTRL_CLKGATE, EPDC_CTRL_SET);
	epdc_clocks_off(fb);
	/* CONFIG_PM is off, so pinctrl_pm_select_sleep_state() is a stub. */
	err = pinctrl_select_state(fb->pins, fb->idle);
	ret = ret ?: err;
	fb->powered = false;
	if (ret)
		dev_err(fb->dev, "panel shutdown failed: %d\n", ret);
	return ret;
}

static void epdc_powerdown_work(struct work_struct *work)
{
	struct epdc_fb *fb = container_of(to_delayed_work(work),
					  struct epdc_fb, powerdown_work);

	mutex_lock(&fb->lock);
	if (fb->powerdown_armed && fb->powered &&
	    time_after_eq(jiffies, fb->powerdown_deadline)) {
		fb->powerdown_armed = false;
		epdc_powerdown(fb);
	}
	mutex_unlock(&fb->lock);
}

static int epdc_powerup(struct epdc_fb *fb)
{
	int ret;

	if (fb->powered) {
		if (regulator_is_enabled(fb->vposneg) == 1)
			return 0;
		dev_warn(fb->dev, "PWR_GOOD dropped while rails held; re-enabling\n");
		epdc_powerdown(fb);
	}
	ret = pinctrl_select_state(fb->pins, fb->active);
	if (ret)
		return ret;
	ret = epdc_clocks_on(fb);
	if (ret)
		goto idle;
	if (clk_get_rate(fb->clocks[1].clk) != 200000000 ||
	    clk_get_rate(fb->clocks[2].clk) != 40000000) {
		ret = -ERANGE;
		goto clocks;
	}
	writel(EPDC_CTRL_CLKGATE, EPDC_CTRL_CLEAR);
	ret = epdc_pwrcom(false);
	if (ret)
		goto clocks;
	ret = regulator_enable(fb->vposneg);
	if (ret) {
		dev_err(fb->dev, "vposneg enable failed: %d\n", ret);
		goto clocks;
	}
	ret = regulator_set_voltage(fb->vcom, fb->vcom_uv, fb->vcom_uv);
	if (ret) {
		dev_err(fb->dev, "vcom set_voltage(%d) failed: %d\n", fb->vcom_uv, ret);
		goto rails;
	}
	ret = regulator_get_voltage(fb->vcom);
	if (ret < 0 || ret != fb->vcom_uv) {
		dev_err(fb->dev, "vcom mismatch: got %d expected %d\n", ret, fb->vcom_uv);
		ret = ret < 0 ? ret : -EIO;
		goto rails;
	}
	ret = regulator_enable(fb->vcom);
	if (ret) {
		dev_err(fb->dev, "vcom enable failed: %d\n", ret);
		goto rails;
	}
	fb->powered = true;
	ret = epdc_pwrcom(true);
	if (ret) {
		dev_err(fb->dev, "epdc_pwrcom(true) failed: %d\n", ret);
		epdc_powerdown(fb);
	}
	return ret;
rails:
	if (regulator_disable(fb->vposneg))
		dev_err(fb->dev, "failed to unwind panel rails\n");
clocks:
	writel(EPDC_CTRL_CLKGATE, EPDC_CTRL_SET);
	epdc_clocks_off(fb);
idle:
	if (pinctrl_select_state(fb->pins, fb->idle))
		dev_err(fb->dev, "failed to restore idle pins\n");
	return ret;
}

static int epdc_draw_mode0(struct epdc_fb *fb)
{
	int ret;

	writel(fb->wf_phys, EPDC_WVADDR);
	writel(fb->wb_phys, EPDC_WB_ADDR);

	ret = epdc_submit_update(fb, fb->upd_phys, 0, 0, PANEL_W, PANEL_H,
				 fb->wv_modes.mode_init, UPDATE_MODE_FULL,
				 true, 0, 5000, "mode0 init");
	if (ret)
		dev_err(fb->dev, "mode0 init failed: %d\n", ret);
	return ret;
}

static int epdc_hw_init(struct epdc_fb *fb, unsigned int step)
{
 int ret;
 if (step > 7) return -EINVAL;
 if (step == 1) return -EAGAIN;
 if (step == 5) {
  dev_info(fb->dev, "logging-only checkpoint\n");
  return -EAGAIN;
 }
 if (step == 6 || step == 7) {
  ret = clk_prepare_enable(fb->clocks[0].clk);
  if (ret) return ret;
  if (step == 7) {
   ret = clk_prepare_enable(fb->clocks[1].clk);
   if (!ret) clk_disable_unprepare(fb->clocks[1].clk);
  }
  clk_disable_unprepare(fb->clocks[0].clk);
  return ret ? ret : -EAGAIN;
 }
 dev_dbg(fb->dev, "hardware init: preparing clocks\n");
 ret = epdc_clocks_on(fb);
 if (ret) return ret;
 if (step == 2) { epdc_clocks_off(fb); return -EAGAIN; }
 dev_dbg(fb->dev, "hardware init: clocks enabled; resetting EPDC\n");
 ret = epdc_init_settings(fb);
 if (!ret) {
  dev_info(fb->dev, "EPDC_VERSION=0x%08x CTRL=0x%08x\n", readl(EPDC_VERSION), readl(EPDC_CTRL));
  writel(fb->wf_phys, EPDC_WVADDR);
  writel(fb->wb_phys, EPDC_WB_ADDR);
 }
 epdc_clocks_off(fb);
 if (ret) return ret;
 if (step == 3) return -EAGAIN;
 return 0;
}

/* Destination is a packed native rectangle. EPDC v1 has no input stride.
 * Round outward in native coordinates, retaining the visible 758-row edge.
 * Portrait (x,y) maps to (y, PANEL_H - 1 - x), USB at the bottom.
 */
static struct mxcfb_rect native_region(const struct mxcfb_rect *r)
{
	u32 x = round_down(r->top, 8);
	u32 y = round_down(PANEL_H - r->left - r->width, 8);
	u32 end = min_t(u32, PANEL_H, ALIGN(PANEL_H - r->left, 8));

	return (struct mxcfb_rect) {
		.left = x, .top = y,
		.width = ALIGN(r->top + r->height, 8) - x,
		.height = end - y,
	};
}

static void epdc_pack_region(struct epdc_fb *fb, const struct mxcfb_rect *r)
{
	struct fb_info *info = fb->info;
	const u8 *src = (u8 *)info->screen_buffer + fb->fb_offset;
	u8 *dst = fb->upd_virt;
	bool invert = info->var.grayscale == GRAYSCALE_8BIT_INVERTED;
	bool use_cmap = fb->use_cmap;
	u32 base_col = PANEL_H - 1 - r->top;
	u32 x0, y0;

	/* 8x8 tiling keeps 8 portrait rows hot in L1 and writes contiguous
	 * 8-byte runs to write-combining DMA memory.
	 */
	for (x0 = 0; x0 < r->width; x0 += 8) {
		u32 bw = min_t(u32, 8, r->width - x0);

		for (y0 = 0; y0 < r->height; y0 += 8) {
			u32 bh = min_t(u32, 8, r->height - y0);
			u32 col = base_col - y0;
			u8 tile[8][8];
			u32 dx, dy;

			if (!use_cmap && invert) {
				for (dx = 0; dx < bw; dx++) {
					const u8 *row = src + (r->left + x0 + dx) * FB_VIRT_W;

					for (dy = 0; dy < bh; dy++)
						tile[dy][dx] = 255 - row[col - dy];
				}
			} else if (!use_cmap) {
				for (dx = 0; dx < bw; dx++) {
					const u8 *row = src + (r->left + x0 + dx) * FB_VIRT_W;

					for (dy = 0; dy < bh; dy++)
						tile[dy][dx] = row[col - dy];
				}
			} else {
				for (dx = 0; dx < bw; dx++) {
					const u8 *row = src + (r->left + x0 + dx) * FB_VIRT_W;

					for (dy = 0; dy < bh; dy++) {
						u8 val = row[col - dy];

						if (invert)
							val = 255 - val;
						tile[dy][dx] = fb->lut_map[val];
					}
				}
			}
			for (dy = 0; dy < bh; dy++)
				memcpy(dst + (y0 + dy) * r->width + x0, tile[dy], bw);
		}
	}
}

/* Promote hot rectangles to a local full waveform. Never run mode 0 on
 * a subregion: that initialization always belongs to the entire panel.
 */
static u32 local_mode(struct epdc_fb *fb, const struct mxcfb_rect *r,
		      u32 mode, u32 interval)
{
	u32 x, y, last_x = (r->left + r->width - 1) / 32;
	u32 last_y = (r->top + r->height - 1) / 32;

	if (!interval)
		return mode;
	interval = min_t(u64, (u64)interval * 4, U16_MAX);
	for (y = r->top / 32; y <= last_y; y++)
		for (x = r->left / 32; x <= last_x; x++)
			if (++fb->hits[y][x] >= interval)
				mode = UPDATE_MODE_FULL;
	if (mode == UPDATE_MODE_FULL)
		for (y = r->top / 32; y <= last_y; y++)
			for (x = r->left / 32; x <= last_x; x++)
				fb->hits[y][x] = 0;
	return mode;
}

static u32 epdc_map_waveform_mode(struct epdc_fb *fb, u32 mode)
{
	u32 mapped;

	switch (mode) {
	case WAVEFORM_MODE_INIT:
		mapped = fb->wv_modes.mode_init;
		break;
	case WAVEFORM_MODE_AUTO:
		mapped = fb->wv_modes.mode_gc16;
		break;
	case WAVEFORM_MODE_DU:
		mapped = fb->wv_modes.mode_du;
		break;
	case WAVEFORM_MODE_GC16:
		mapped = fb->wv_modes.mode_gc16;
		break;
	case WAVEFORM_MODE_GC16_FAST:
		mapped = fb->wv_modes.mode_gc16_fast;
		break;
	case WAVEFORM_MODE_A2:
		mapped = fb->wv_modes.mode_a2;
		break;
	case WAVEFORM_MODE_GL16:
		mapped = fb->wv_modes.mode_gl16;
		break;
	case WAVEFORM_MODE_GL16_FAST:
		mapped = fb->wv_modes.mode_gl16_fast;
		break;
	case WAVEFORM_MODE_DU4:
		mapped = fb->wv_modes.mode_du4;
		break;
	default:
		mapped = fb->wv_modes.mode_gc16;
		break;
	}
	if (fb->mode_count && mapped >= fb->mode_count)
		mapped = fb->wv_modes.mode_gc16;
	return mapped;
}

static int epdc_update_frame(struct epdc_fb *fb, u32 waveform_mode, u32 flags,
			     u32 update_mode, const struct mxcfb_rect *region)
{
	struct mxcfb_rect r = native_region(region);
	bool whole = r.width == PANEL_W && r.height == PANEL_H;
	u32 mode, step, interval, delay_ms, orig_update_mode;
	int ret, temperature;

	cancel_delayed_work_sync(&fb->powerdown_work);
	mutex_lock(&fb->lock);
	fb->powerdown_armed = false;
	cancel_delayed_work(&fb->powerdown_work);

	step = READ_ONCE(bringup_step);
	if ((!fb->hw_ready || step) && fb->powered) {
		ret = epdc_powerdown(fb);
		if (ret)
			goto out;
	}
	if (!fb->hw_ready || step) {
		ret = epdc_hw_init(fb, step);
		if (ret)
			goto out;
	}

	ret = epdc_powerup(fb);
	if (ret)
		goto out;

	ret = epdc_read_temperature(fb, &temperature);
	if (ret)
		goto poweroff;
	if (step) {
		ret = -EAGAIN;
		goto poweroff;
	}
	/* Mode 0 and the first image must share a single qualified power
	 * interval. Do not re-enable while PWR_GOOD is falling.
	 */
	interval = READ_ONCE(clean_every);
	if (!fb->hw_ready || (flags & EPDC_FLAG_EY21_CLEAN) ||
	    (whole && interval && fb->updates_since_init >= interval)) {
		ret = epdc_draw_mode0(fb);
		if (ret)
			goto poweroff;
		fb->hw_ready = true;
		fb->updates_since_init = 0;
		r = (struct mxcfb_rect) { .width = PANEL_W, .height = PANEL_H };
		whole = true;
		update_mode = UPDATE_MODE_FULL;
		waveform_mode = WAVEFORM_MODE_GC16;
	}
	if (whole) {
		memset(fb->hits, 0, sizeof(fb->hits));
	} else {
		orig_update_mode = update_mode;
		update_mode = local_mode(fb, &r, update_mode, interval);
		if (orig_update_mode != UPDATE_MODE_FULL &&
		    update_mode == UPDATE_MODE_FULL)
			waveform_mode = WAVEFORM_MODE_GC16;
	}
	epdc_pack_region(fb, &r);
	mode = epdc_map_waveform_mode(fb, waveform_mode);
	ret = epdc_submit_update(fb, fb->upd_phys, r.left, r.top, r.width,
				 r.height, mode, update_mode, false, 0, 15000,
				 whole ? "full refresh" :
				 (update_mode == UPDATE_MODE_FULL ?
				  "local clean" : "delta refresh"));
	if (!ret && whole)
		fb->updates_since_init++;

	delay_ms = min_t(u32, READ_ONCE(pwrdown_delay), EPDC_PWRDOWN_MAX_MS);
	if (!ret && delay_ms > 0) {
		unsigned long delay_jiffies = msecs_to_jiffies(delay_ms);

		fb->powerdown_deadline = jiffies + delay_jiffies;
		fb->powerdown_armed = true;
		mod_delayed_work(system_wq, &fb->powerdown_work, delay_jiffies);
		goto out;
	}
poweroff:
	if (epdc_powerdown(fb))
		ret = -EIO;
out:
	if (ret) {
		fb->hw_ready = false;
		fb->temp_valid = false;
	}
	mutex_unlock(&fb->lock);
	return ret;
}

static int epdc_fb_check_var(struct fb_var_screeninfo *var, struct fb_info *info)
{
 if (var->bits_per_pixel != 8 || var->xres != FB_W || var->yres != FB_H ||
     var->rotate != FB_ROTATE_CCW || var->xoffset ||
     var->yoffset > FB_VIRT_H - FB_H) return -EINVAL;
 var->xres_virtual = FB_VIRT_W;
 var->yres_virtual = FB_VIRT_H;
 var->height = 122; var->width = 91;
 return 0;
}

static int epdc_fb_set_fix(struct fb_info *info)
{
	info->fix.line_length = info->var.xres_virtual *
				info->var.bits_per_pixel / 8;
	info->fix.type = FB_TYPE_PACKED_PIXELS;
	info->fix.accel = FB_ACCEL_NONE;
	info->fix.visual = info->var.grayscale ? FB_VISUAL_STATIC_PSEUDOCOLOR :
						 FB_VISUAL_TRUECOLOR;
	info->fix.xpanstep = 0;
	info->fix.ypanstep = 0;
	info->fix.ywrapstep = 0;
	return 0;
}

static int epdc_fb_set_par(struct fb_info *info)
{
	struct epdc_fb *fb = info->par;

	fb->fb_offset = (info->var.yoffset * info->var.xres_virtual +
			 info->var.xoffset) * info->var.bits_per_pixel / 8;
	epdc_fb_set_fix(info);
	return 0;
}

static int epdc_fb_setcolreg(unsigned int regno, unsigned int red,
			     unsigned int green, unsigned int blue,
			     unsigned int transp, struct fb_info *info)
{
	return regno < 16 ? 0 : -EINVAL;
}

static int epdc_fb_setcmap(struct fb_cmap *cmap, struct fb_info *info)
{
	struct epdc_fb *fb = info->par;
	int len = cmap->len;
	int i;

	if (cmap->start > 256 || cmap->len > 256 - cmap->start) return -EINVAL;
	for (i = 0; i < len; i++)
		fb->lut_map[cmap->start + i] = cmap->red[i] & 0xff;
	fb->use_cmap = false;
	return 0;
}

static int epdc_fb_pan_display(struct fb_var_screeninfo *var, struct fb_info *info)
{
 struct epdc_fb *fb = info->par;
 if (var->xoffset || var->yoffset > FB_VIRT_H - FB_H) return -EINVAL;
 mutex_lock(&fb->lock);
 fb->fb_offset = var->yoffset * FB_VIRT_W;
 info->var.yoffset = var->yoffset;
 mutex_unlock(&fb->lock);
 return 0;
}

static int epdc_fb_blank(int blank, struct fb_info *info)
{
 struct epdc_fb *fb = info->par;
 cancel_delayed_work_sync(&fb->powerdown_work);
 mutex_lock(&fb->lock);
 epdc_powerdown(fb);
 fb->blank = blank;
 mutex_unlock(&fb->lock);
 return 0;
}

static int epdc_fb_mmap(struct fb_info *info, struct vm_area_struct *vma)
{
 unsigned long bytes = vma->vm_end - vma->vm_start;
 if (vma->vm_pgoff > EPDC_MAP_SIZE / PAGE_SIZE ||
     bytes > EPDC_MAP_SIZE - (vma->vm_pgoff << PAGE_SHIFT)) return -EINVAL;
 return remap_vmalloc_range(vma, info->screen_buffer, vma->vm_pgoff);
}

static int epdc_fb_ioctl(struct fb_info *info, unsigned int cmd, unsigned long arg)
{
 struct epdc_fb *fb = info->par;
 struct mxcfb_update_data upd;
 void __user *argp = (void __user *)arg;
 int ret;
 if (cmd == MXCFB_WAIT_FOR_UPDATE_COMPLETE || cmd == MXCFB_WAIT_FOR_UPDATE_SUBMISSION)
  return 0; /* Every accepted update completes synchronously. */
 if (cmd != MXCFB_SEND_UPDATE) return -ENOTTY;
 if (copy_from_user(&upd, argp, sizeof(upd))) return -EFAULT;
 if (upd.update_region.left >= FB_W || upd.update_region.top >= FB_H ||
     !upd.update_region.width || !upd.update_region.height ||
     upd.update_region.width > FB_W - upd.update_region.left ||
     upd.update_region.height > FB_H - upd.update_region.top ||
     (upd.update_mode != UPDATE_MODE_FULL && upd.update_mode != UPDATE_MODE_PARTIAL) ||
     (upd.flags & ~EPDC_FLAG_EY21_CLEAN) ||
     (upd.waveform_mode != WAVEFORM_MODE_AUTO && upd.waveform_mode >= fb->mode_count))
  return -EINVAL;
 ret = epdc_update_frame(fb, upd.waveform_mode, upd.flags, upd.update_mode,
                         &upd.update_region);
 if (ret) return ret;
 return copy_to_user(argp, &upd, sizeof(upd)) ? -EFAULT : 0;
}

static void epdc_fb_destroy(struct fb_info *info);

static const struct fb_ops epdc_fb_ops = {
	.owner		= THIS_MODULE,
	.fb_read	= fb_sys_read,
	.fb_write	= fb_sys_write,
	.fb_check_var	= epdc_fb_check_var,
	.fb_set_par	= epdc_fb_set_par,
	.fb_setcolreg	= epdc_fb_setcolreg,
	.fb_setcmap	= epdc_fb_setcmap,
	.fb_blank	= epdc_fb_blank,
	.fb_pan_display	= epdc_fb_pan_display,
	.fb_ioctl	= epdc_fb_ioctl,
	.fb_mmap	= epdc_fb_mmap,
	.fb_fillrect	= sys_fillrect,
	.fb_copyarea	= sys_copyarea,
	.fb_imageblit	= sys_imageblit,
	.fb_destroy	= epdc_fb_destroy,
};

static void epdc_fb_destroy(struct fb_info *info)
{
	struct epdc_fb *fb = info->par;

	cancel_delayed_work_sync(&fb->powerdown_work);
	mutex_lock(&fb->lock);
	if (fb->powered)
		epdc_powerdown(fb);
	mutex_unlock(&fb->lock);
	if (fb->upd_virt)
		dma_free_coherent(fb->dev, EPDC_MAX_PIX_SIZE, fb->upd_virt,
				  fb->upd_phys);
	if (fb->wb_virt)
		dma_free_coherent(fb->dev, EPDC_WB_SIZE, fb->wb_virt,
				  fb->wb_phys);
	if (fb->wf_virt)
		dma_free_coherent(fb->dev, fb->wf_size, fb->wf_virt, fb->wf_phys);
	if (fb->fb_mem)
		vfree(fb->fb_mem);
	fb_dealloc_cmap(&info->cmap);
	framebuffer_release(info);
}

static unsigned int epdc_temp_index_for(struct epdc_fb *fb, int temp_c)
{
	unsigned int i, index = 0;

	if (!fb->temp_entries)
		return 0;

	for (i = 0; i < fb->temp_entries - 1; i++) {
		if (temp_c >= fb->temp_bounds[i]) {
			index = i;
			if (temp_c < fb->temp_bounds[i + 1])
				break;
		}
	}
	if (index >= fb->temp_entries)
		index = fb->temp_entries - 1;
	return index;
}

static int epdc_load_waveform(struct epdc_fb *fb)
{
	const struct firmware *fw;
	const struct waveform_data_header *wdh;
	int ret;
	u32 trt_entries, data_offs;

	/* KUAL supplies the stock panel's waveform in the appended DTB.
	 * The first big-endian cell counts valid bytes, excluding padding. */
	struct firmware local = {};
	const __be32 *slot;
	int len;

	slot = of_get_property(fb->dev->of_node, "amazon,local-waveform", &len);
	if (slot) {
		if (len < 4 || be32_to_cpup(slot) > len - 4)
			return -EINVAL;
		local.size = be32_to_cpup(slot);
		local.data = (const u8 *)(slot + 1);
		fw = &local;
	} else {
		ret = request_firmware(&fw, EPDC_WAVEFORM_FW, fb->dev);
		if (ret)
			return ret;
	}

	if (fw->size < sizeof(*wdh) + 2) {
		dev_err(fb->dev, "waveform firmware too small: %zu\n", fw->size);
		ret = -EINVAL;
		goto out;
	}

	wdh = (const struct waveform_data_header *)fw->data;
	if (sizeof(*wdh) != 48 || fw->data[0x10] != 18 || wdh->mc != 7) { ret = -EINVAL; goto out; }
	fb->mode_count = wdh->mc + 1;
	trt_entries = wdh->trc + 1;
	data_offs = sizeof(*wdh) + trt_entries + 1;
	if (data_offs >= fw->size || trt_entries > sizeof(fb->temp_bounds)) {
		dev_err(fb->dev, "bad waveform header (trc=%u size=%zu)\n",
			wdh->trc, fw->size);
		ret = -EINVAL;
		goto out;
	}

	memcpy(fb->temp_bounds, fw->data + sizeof(*wdh), trt_entries);
	fb->temp_entries = trt_entries;
	fb->temp_index = epdc_temp_index_for(fb, 25);

	fb->wf_size = fw->size - data_offs;
	fb->wf_virt = dma_alloc_coherent(fb->dev, fb->wf_size, &fb->wf_phys,
					 GFP_KERNEL);
	if (!fb->wf_virt) {
		ret = -ENOMEM;
		goto out;
	}
	memcpy(fb->wf_virt, fw->data + data_offs, fb->wf_size);

	dev_info(fb->dev,
		 "waveform loaded: fw %zu bytes, trc=%u mode_version=%u data %zu bytes temp_idx=%u phys=0x%pad\n",
		 fw->size, wdh->trc, ((const u8 *)fw->data)[0x10], fb->wf_size,
		 fb->temp_index, &fb->wf_phys);
	ret = 0;
out:
	if (fw != &local)
		release_firmware(fw);
	return ret;
}

static int epdc_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct device_node *sensor;
	struct i2c_client *client;
	struct fb_info *info;
	struct epdc_fb *fb;
	int ret;

	info = framebuffer_alloc(sizeof(*fb), dev);
	if (!info)
		return -ENOMEM;
	fb = info->par;
	fb->dev = dev;
	fb->info = info;
	mutex_init(&fb->lock);
	INIT_DELAYED_WORK(&fb->powerdown_work, epdc_powerdown_work);
	fb->wv_modes = default_wv_modes;
	fb->blank = FB_BLANK_UNBLANK;

	epdc_base = devm_platform_ioremap_resource(pdev, 0);
	if (IS_ERR(epdc_base)) {
		ret = PTR_ERR(epdc_base);
		epdc_base = NULL;
		goto err_free;
	}

 fb->pins = devm_pinctrl_get(dev);
 if (IS_ERR(fb->pins)) { ret = PTR_ERR(fb->pins); goto err_free; }
 fb->active = pinctrl_lookup_state(fb->pins, "active");
 if (IS_ERR(fb->active)) { ret = PTR_ERR(fb->active); goto err_free; }
 fb->idle = pinctrl_lookup_state(fb->pins, "sleep");
 if (IS_ERR(fb->idle)) { ret = PTR_ERR(fb->idle); goto err_free; }
 fb->gate_start = devm_gpiod_get(dev, "gate-start", GPIOD_OUT_LOW);
 if (IS_ERR(fb->gate_start)) { ret = PTR_ERR(fb->gate_start); goto err_free; }
 fb->source_enable = devm_gpiod_get(dev, "source-enable", GPIOD_OUT_LOW);
 if (IS_ERR(fb->source_enable)) { ret = PTR_ERR(fb->source_enable); goto err_free; }
	fb->clocks[0].id = "apbh";
 fb->clocks[1].id = "axi";
 fb->clocks[2].id = "pix";
 ret = devm_clk_bulk_get(dev, ARRAY_SIZE(fb->clocks), fb->clocks);
 if (ret) goto err_free;
 ret = of_property_read_u32(dev->of_node, "amazon,vcom-microvolt", &fb->vcom_uv);
 if (ret || fb->vcom_uv < 500000 || fb->vcom_uv > 3500000 || fb->vcom_uv % 10000) {
  ret = -EINVAL; goto err_free;
 }
 sensor = of_parse_phandle(dev->of_node, "temperature-sensor", 0);
 if (!sensor) { ret = -EINVAL; goto err_free; }
 client = of_find_i2c_device_by_node(sensor);
 of_node_put(sensor);
 if (!client) { ret = -EPROBE_DEFER; goto err_free; }
 fb->temperature = dev_get_regmap(&client->dev, NULL);
 if (fb->temperature)
  device_link_add(dev, &client->dev, DL_FLAG_AUTOREMOVE_CONSUMER);
 put_device(&client->dev);
 if (!fb->temperature) { ret = -EPROBE_DEFER; goto err_free; }

	fb->vposneg = devm_regulator_get(dev, "vposneg");
	if (IS_ERR(fb->vposneg)) {
		ret = dev_err_probe(dev, PTR_ERR(fb->vposneg),
				    "failed to get vposneg regulator\n");
		goto err_ccm;
	}
	fb->vcom = devm_regulator_get(dev, "vcom");
	if (IS_ERR(fb->vcom)) {
		ret = dev_err_probe(dev, PTR_ERR(fb->vcom),
				    "failed to get vcom regulator\n");
		goto err_ccm;
	}

	if (!dev->dma_mask)
		dev->dma_mask = &dev->coherent_dma_mask;
	dev->coherent_dma_mask = DMA_BIT_MASK(32);

	ret = epdc_load_waveform(fb);
	if (ret)
		goto err_ccm;

	fb->wb_virt = dma_alloc_coherent(dev, EPDC_WB_SIZE, &fb->wb_phys,
					 GFP_KERNEL);
	if (!fb->wb_virt) {
		ret = -ENOMEM;
		goto err_wf;
	}
	fb->upd_virt = dma_alloc_coherent(dev, EPDC_MAX_PIX_SIZE,
					  &fb->upd_phys, GFP_KERNEL);
	if (!fb->upd_virt) {
		ret = -ENOMEM;
		goto err_wb;
	}
	memset(fb->upd_virt, 0, EPDC_MAX_PIX_SIZE);

	fb->fb_mem = vmalloc_32_user(EPDC_MAP_SIZE);
	if (!fb->fb_mem) {
		ret = -ENOMEM;
		goto err_upd;
	}
	memset(fb->fb_mem, 0xff, EPDC_MAP_SIZE);

	info->screen_buffer = fb->fb_mem;
	info->screen_size = EPDC_MAP_SIZE;
	info->fbops = &epdc_fb_ops;
	info->flags = FBINFO_VIRTFB | FBINFO_HWACCEL_DISABLED;
	info->pseudo_palette = fb->pseudo_palette;
	for (ret = 0; ret < 256; ret++)
		fb->lut_map[ret] = ret;

	info->var.xres = FB_W;
	info->var.yres = FB_H;
	info->var.xres_virtual = FB_VIRT_W;
	info->var.yres_virtual = FB_VIRT_H;
	info->var.xoffset = 0;
	info->var.yoffset = 0;
	info->var.bits_per_pixel = 8;
	info->var.grayscale = GRAYSCALE_8BIT_INVERTED;
	info->var.rotate = FB_ROTATE_CCW;
	info->var.red.offset = 0;
	info->var.red.length = 8;
	info->var.green.offset = 0;
	info->var.green.length = 8;
	info->var.blue.offset = 0;
	info->var.blue.length = 8;
	info->var.transp.length = 0;
	info->var.pixclock = 25000; /* picoseconds at 40 MHz */
	info->var.left_margin = 12;
	info->var.right_margin = 76;
	info->var.upper_margin = 4;
	info->var.lower_margin = 5;
	info->var.hsync_len = 12;
	info->var.vsync_len = 2;
	info->var.vmode = FB_VMODE_NONINTERLACED;
	info->var.activate = FB_ACTIVATE_NOW;

	strcpy(info->fix.id, DRIVER_NAME);
	info->fix.smem_start = 0; /* vmalloc framebuffer: no userspace physical address */
	info->fix.smem_len = EPDC_MAP_SIZE;
	info->fix.type = FB_TYPE_PACKED_PIXELS;
	info->fix.visual = FB_VISUAL_STATIC_PSEUDOCOLOR;
	info->fix.line_length = FB_VIRT_W;
	info->fix.accel = FB_ACCEL_NONE;
	info->fix.xpanstep = 0;
	info->fix.ypanstep = 0;
	info->fix.ywrapstep = 0;

	ret = fb_alloc_cmap(&info->cmap, 256, 0);
	if (ret)
		goto err_fb;

	ret = pinctrl_select_state(fb->pins, fb->idle);
	if (ret)
		goto err_cmap;

	ret = register_framebuffer(info);
	if (ret) {
		dev_err(dev, "register_framebuffer failed: %d\n", ret);
		goto err_cmap;
	}
	platform_set_drvdata(pdev, fb);

	dev_info(dev,
		 "registered fb0: %ux%u (virtual %ux%u), 8bpp, stride %u, map %u bytes\n",
		 info->var.xres, info->var.yres, info->var.xres_virtual,
		 info->var.yres_virtual, info->fix.line_length, EPDC_MAP_SIZE);

	dev_info(dev, "Panel refresh deferred until explicit update ioctl\n");

	return 0;

err_cmap:
	fb_dealloc_cmap(&info->cmap);
err_fb:
	vfree(fb->fb_mem);
err_upd:
	dma_free_coherent(dev, EPDC_MAX_PIX_SIZE, fb->upd_virt, fb->upd_phys);
err_wb:
	dma_free_coherent(dev, EPDC_WB_SIZE, fb->wb_virt, fb->wb_phys);
err_wf:
	dma_free_coherent(dev, fb->wf_size, fb->wf_virt, fb->wf_phys);
err_ccm:
	/* Device-managed resources. */
err_free:
	framebuffer_release(info);
	return ret;
}

static void epdc_remove(struct platform_device *pdev)
{
	struct epdc_fb *fb = platform_get_drvdata(pdev);

	if (!fb)
		return;
	unregister_framebuffer(fb->info);
	cancel_delayed_work_sync(&fb->powerdown_work);
	mutex_lock(&fb->lock);
	epdc_powerdown(fb);
	mutex_unlock(&fb->lock);
}

static void epdc_shutdown(struct platform_device *pdev)
{
 struct epdc_fb *fb = platform_get_drvdata(pdev);
 if (!fb) return;
 cancel_delayed_work_sync(&fb->powerdown_work);
 mutex_lock(&fb->lock);
 epdc_powerdown(fb);
 mutex_unlock(&fb->lock);
}

static int epdc_suspend(struct device *dev)
{
	struct epdc_fb *fb = dev_get_drvdata(dev);

	if (!fb)
		return 0;
	cancel_delayed_work_sync(&fb->powerdown_work);
	mutex_lock(&fb->lock);
	epdc_powerdown(fb);
	mutex_unlock(&fb->lock);
	return 0;
}

static int epdc_resume(struct device *dev)
{
	struct epdc_fb *fb = dev_get_drvdata(dev);

	if (!fb)
		return 0;
	mutex_lock(&fb->lock);
	fb->temp_valid = false;
	mutex_unlock(&fb->lock);
	return 0;
}

static DEFINE_SIMPLE_DEV_PM_OPS(epdc_pm_ops, epdc_suspend, epdc_resume);

static const struct of_device_id epdc_of_match[] = {
	{ .compatible = "amazon,ey21-epdc" },
	{ }
};
MODULE_DEVICE_TABLE(of, epdc_of_match);

static struct platform_driver epdc_driver = {
	.probe = epdc_probe,
	.remove = epdc_remove,
	.shutdown = epdc_shutdown,
	.driver = {
		.name = DRIVER_NAME,
		.of_match_table = epdc_of_match,
		.pm = pm_sleep_ptr(&epdc_pm_ops),
	},
};
module_platform_driver(epdc_driver);

MODULE_DESCRIPTION("Amazon Kindle Paperwhite EY21 EPDC framebuffer driver");
MODULE_LICENSE("GPL");
