// SPDX-License-Identifier: GPL-2.0-only
/* MC13892 charger-path telemetry for the EY21 RAM trial.
 * MC13892 data sheet, tables 81, 88, 89 and 155-157. The battery gauge
 * has a separate shunt. No charger, rail, IRQ or calibration writes.
 */
#include <linux/bitfield.h>
#include <linux/delay.h>
#include <linux/hwmon.h>
#include <linux/mfd/mc13xxx.h>
#include <linux/spi/spi.h>

#include "ey21-adc.h"

#define INT_MASK0	1
#define ADC1		44
#define ADC2		45
#define ADEN		BIT(0)
#define ADCCAL		BIT(2)
#define ASC		BIT(20)
#define ADTRIGIGN	BIT(21)
#define ADCBIS		BIT(23)
#define CHAN1		GENMASK(10, 8)
#define DATA_MASK	GENMASK(23, 0)

struct ey21_adc {
	struct spi_device *spi;
	u32 command;
	u32 reply;
	unsigned long expires;
	bool valid;
	bool fault;
	long supply_mv;
	long charger_mv;
	long charger_ma;
};

/* The button and ADC have separate DMA buffers. Only the ADC driver
 * accesses ADC registers. The hwmon core serializes sysfs reads.
 */
static int ey21_transfer(struct ey21_adc *adc, u32 word)
{
	struct spi_transfer xfer = {
		.tx_buf = &adc->command, .rx_buf = &adc->reply,
		.len = sizeof(word), .bits_per_word = 32,
	};
	int ret;

	adc->command = word;
	adc->reply = 0;
	ret = spi_sync_transfer(adc->spi, &xfer, 1);
	return ret < 0 ? ret : (int)(adc->reply & DATA_MASK);
}

static int ey21_read_reg(struct ey21_adc *adc, u32 reg)
{
	return ey21_transfer(adc, reg << 25);
}

static int ey21_write_adc(struct ey21_adc *adc, u32 reg, u32 value)
{
	if ((reg != MC13XXX_ADC0 && reg != ADC1) ||
	    value & (ADCBIS | ~DATA_MASK) || (reg == ADC1 && (value & ADCCAL)))
		return -EINVAL;
	return ey21_transfer(adc, BIT(31) | (reg << 25) | value);
}

static int ey21_capture(struct ey21_adc *adc, u32 samples[4])
{
	const int control = ADTRIGIGN | FIELD_PREP(CHAN1, 4);
	const int enabled = control | ADEN;
	const int config = MC13XXX_ADC0_CHRGICON | MC13XXX_ADC0_CHRGRAWDIV |
			   MC13XXX_ADC0_ADINC1 | MC13XXX_ADC0_ADINC2;
	int saved0, saved1, mask, ret, i;
	bool failed;

	/* Never mask an interrupt to acquire the ADC. Refuse a live
	 * external trigger, calibration, conversion or touchscreen owner.
	 */
	mask = ey21_read_reg(adc, INT_MASK0);
	saved0 = ey21_read_reg(adc, MC13XXX_ADC0);
	saved1 = ey21_read_reg(adc, ADC1);
	if (mask < 0 || saved0 < 0 || saved1 < 0 ||
	    saved0 != ey21_read_reg(adc, MC13XXX_ADC0) ||
	    saved1 != ey21_read_reg(adc, ADC1))
		return -EIO;
	if (!(mask & BIT(MC13XXX_IRQ_ADCDONE)) ||
	    (saved0 & ~(config | MC13XXX_ADC0_BATICON)) ||
	    (saved1 & (ADCBIS | ASC | ADCCAL)) ||
	    ((saved1 & ADEN) && !(saved1 & ADTRIGIGN)))
		return -EBUSY;

	ret = ey21_write_adc(adc, MC13XXX_ADC0, config);
	if (ret < 0)
		goto restore;
	if (ey21_read_reg(adc, MC13XXX_ADC0) != config) {
		ret = -EIO;
		goto restore;
	}
	ret = ey21_write_adc(adc, ADC1, enabled | ASC);
	if (ret < 0)
		goto restore;
	for (i = 0; i < 10; i++) {
		usleep_range(500, 1000);
		ret = ey21_read_reg(adc, ADC1);
		if (ret < 0)
			goto restore;
		if (!(ret & ASC))
			break;
	}
	if (ret != enabled) {
		ret = ret & ASC ? -ETIMEDOUT : -EIO;
		goto restore;
	}
	ret = ey21_write_adc(adc, ADC1, control);
	if (ret < 0)
		goto restore;
	for (i = 0; i < 4; i++) {
		ret = ey21_read_reg(adc, ADC2);
		if (ret < 0)
			goto restore;
		samples[i] = ret;
	}
	ret = 0;
restore:
	/* Try both restores even if the first transfer fails. Stop sampling
	 * for this boot if the original controls cannot be verified.
	 */
	for (i = 0; i < 2; i++) {
		failed = ey21_write_adc(adc, MC13XXX_ADC0, saved0) < 0;
		failed |= ey21_write_adc(adc, ADC1, saved1) < 0;
		if (!failed && saved0 == ey21_read_reg(adc, MC13XXX_ADC0) &&
		    saved1 == ey21_read_reg(adc, ADC1))
			return ret;
		ret = -EIO;
	}
	adc->fault = true;
	dev_err(&adc->spi->dev, "ADC restore could not be verified\n");
	return -EIO;
}

static int ey21_adc_read(struct device *dev, enum hwmon_sensor_types type,
			 u32 attr, int channel, long *value)
{
	struct ey21_adc *adc = dev_get_drvdata(dev);
	u32 samples[4];
	int ret, shunt;

	if (adc->fault)
		return -EIO;
	if (!adc->valid || time_after_eq(jiffies, adc->expires)) {
		ret = ey21_capture(adc, samples);
		if (ret)
			return ret;
		/* Multiple-channel mode packs 0/4, 1/5, 2/6, 3/7.
		 * Signed channel 4 assumes the data sheet's 100 mOhm shunt.
		 */
		shunt = sign_extend32(FIELD_GET(GENMASK(23, 14), samples[0]), 9);
		adc->charger_ma = DIV_ROUND_CLOSEST(shunt * 6000, 1023);
		adc->supply_mv = DIV_ROUND_CLOSEST(FIELD_GET(GENMASK(11, 2), samples[2]) * 4800, 1023);
		adc->charger_mv = DIV_ROUND_CLOSEST(FIELD_GET(GENMASK(11, 2), samples[3]) * 12000, 1023);
		adc->expires = jiffies + HZ;
		adc->valid = true;
	}
	if (type == hwmon_curr && attr == hwmon_curr_input)
		*value = adc->charger_ma;
	else if (type == hwmon_in && attr == hwmon_in_input)
		*value = channel ? adc->charger_mv : adc->supply_mv;
	else
		return -EOPNOTSUPP;
	return 0;
}

static const struct hwmon_channel_info * const ey21_info[] = {
	HWMON_CHANNEL_INFO(in, HWMON_I_INPUT, HWMON_I_INPUT),
	HWMON_CHANNEL_INFO(curr, HWMON_C_INPUT),
	NULL
};

static const struct hwmon_ops ey21_ops = {
	.visible = 0400,
	.read = ey21_adc_read,
};

static const struct hwmon_chip_info ey21_chip = {
	.ops = &ey21_ops,
	.info = ey21_info,
};

int ey21_adc_register(struct spi_device *spi)
{
	struct ey21_adc *adc;
	struct device *hwmon;

	adc = devm_kzalloc(&spi->dev, sizeof(*adc), GFP_KERNEL);
	if (!adc)
		return -ENOMEM;
	adc->spi = spi;
	dev_info(&spi->dev, "MC13892 mask0=%06x adc0=%06x adc1=%06x\n",
		 ey21_read_reg(adc, INT_MASK0), ey21_read_reg(adc, MC13XXX_ADC0),
		 ey21_read_reg(adc, ADC1));
	hwmon = devm_hwmon_device_register_with_info(&spi->dev, "ey21_charger",
						   adc, &ey21_chip, NULL);
	return PTR_ERR_OR_ZERO(hwmon);
}
