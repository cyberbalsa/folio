// SPDX-License-Identifier: GPL-2.0-only
/* MC13892 ON1B power button (PMIC_INT IRQ with polling fallback) and
 * minimal SW1 DVS regulator (0.85 V - 1.05 V).
 */
#include <linux/input.h>
#include <linux/interrupt.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/of.h>
#include <linux/pm.h>
#include <linux/regulator/driver.h>
#include <linux/regulator/machine.h>
#include <linux/spi/spi.h>

#include "ey21-adc.h"

#define INT_STAT0 0
#define INT_MASK0 1
#define INT_STAT1 3
#define INT_MASK1 4
#define INT_SENSE1 5
#define IDENTIFICATION 7
#define POWER_CTL2 15
#define RTC_TIME 20
#define RTC_ALARM 21
#define RTC_DAY 22
#define RTC_DAY_ALARM 23
#define SWITCHERS0 24
#define SWITCHERS4 28
#define REGULATOR_MODE0 32
#define REGULATOR_MODE1 33
#define TODA BIT(1)
#define ON1B BIT(3)

#define RTC_TIME_MASK 0x1ffffU
#define RTC_DAY_MASK 0x7fffU
#define RTC_ALARM_DISABLED 0x1ffffU
#define RTC_SEC_PER_DAY 86400U
#define WAKE_ALARM_MIN_SECS 2U
#define WAKE_ALARM_MAX_SECS 3600U

#define SW1_MASK 0x1fU
#define SW1HI BIT(23)
#define SW1_MIN_SEL 10
#define SW1_MAX_SEL 18

struct ey21_key {
	struct spi_device *spi;
	struct input_dev *input;
	struct mutex io_lock;
	u32 command;
	u32 reply;
	bool armed;
	bool pressed;
	bool use_irq;
	bool irq_wake_enabled;
};

static int ey21_transfer_locked(struct ey21_key *key, u32 word)
{
	struct spi_transfer xfer = {
		.tx_buf = &key->command, .rx_buf = &key->reply,
		.len = sizeof(key->command), .bits_per_word = 32,
	};
	int ret;

	lockdep_assert_held(&key->io_lock);
	key->command = word;
	key->reply = 0;
	ret = spi_sync_transfer(key->spi, &xfer, 1);
	return ret < 0 ? ret : (int)(key->reply & 0xffffff);
}

static int ey21_read_locked(struct ey21_key *key, u8 reg)
{
	return ey21_transfer_locked(key, (u32)reg << 25);
}

static int ey21_write_locked(struct ey21_key *key, u8 reg, u32 val)
{
	return ey21_transfer_locked(key, BIT(31) | ((u32)reg << 25) | (val & 0xffffff));
}

static int ey21_sample(struct ey21_key *key, u8 reg)
{
	int ret;

	mutex_lock(&key->io_lock);
	ret = ey21_read_locked(key, reg);
	mutex_unlock(&key->io_lock);
	return ret;
}

/* Snapshot the inherited sleep configuration once, before input opens.
 * Avoid interrupt status, charger, ADC and RTC registers. The selectors
 * are programmed values, not measurements of the active rail voltage.
 */
static void ey21_log_standby(struct ey21_key *key)
{
	static const u8 regs[] = { POWER_CTL2, SWITCHERS0, SWITCHERS4,
				   REGULATOR_MODE0, REGULATOR_MODE1, INT_MASK1 };
	int values[ARRAY_SIZE(regs)];
	unsigned int i;

	for (i = 0; i < ARRAY_SIZE(regs); i++) {
		values[i] = ey21_sample(key, regs[i]);
		if (values[i] < 0 || values[i] != ey21_sample(key, regs[i])) {
			dev_warn(&key->spi->dev, "Unstable standby register %u\n",
				 regs[i]);
			return;
		}
	}
	dev_info(&key->spi->dev,
		 "MC13892 ctl2=%06x sw0=%06x sw4=%06x mode0=%06x mode1=%06x mask1=%06x\n",
		 values[0], values[1], values[2], values[3], values[4], values[5]);
}

#if IS_ENABLED(CONFIG_REGULATOR)
static int ey21_sw1_get_voltage_sel(struct regulator_dev *rdev)
{
	struct ey21_key *key = rdev_get_drvdata(rdev);
	int val;

	mutex_lock(&key->io_lock);
	val = ey21_read_locked(key, SWITCHERS0);
	mutex_unlock(&key->io_lock);
	if (val < 0)
		return val;
	if (val & SW1HI)
		return -EIO;
	return val & SW1_MASK;
}

static int ey21_sw1_set_voltage_sel(struct regulator_dev *rdev, unsigned int sel)
{
	struct ey21_key *key = rdev_get_drvdata(rdev);
	int val, rb, ret;
	u32 next;

	if (sel < SW1_MIN_SEL || sel > SW1_MAX_SEL)
		return -EINVAL;

	mutex_lock(&key->io_lock);
	val = ey21_read_locked(key, SWITCHERS0);
	if (val < 0) {
		ret = val;
		goto out;
	}
	if (val & SW1HI) {
		ret = -EIO;
		goto out;
	}
	next = ((u32)val & ~SW1_MASK) | sel;
	ret = ey21_write_locked(key, SWITCHERS0, next);
	if (ret < 0)
		goto out;
	rb = ey21_read_locked(key, SWITCHERS0);
	if (rb < 0)
		ret = rb;
	else if ((rb & SW1_MASK) != sel)
		ret = -EIO;
	else
		ret = 0;
out:
	mutex_unlock(&key->io_lock);
	return ret;
}

static const struct regulator_ops ey21_sw1_ops = {
	.list_voltage = regulator_list_voltage_linear,
	.map_voltage = regulator_map_voltage_linear,
	.get_voltage_sel = ey21_sw1_get_voltage_sel,
	.set_voltage_sel = ey21_sw1_set_voltage_sel,
};

static const struct regulator_desc ey21_sw1_desc = {
	.name = "ey21-sw1",
	.of_match = of_match_ptr("sw1"),
	.regulators_node = of_match_ptr("regulators"),
	.type = REGULATOR_VOLTAGE,
	.owner = THIS_MODULE,
	.n_voltages = 32,
	.min_uV = 600000,
	.uV_step = 25000,
	.ramp_delay = 6250,
	.ops = &ey21_sw1_ops,
};

static void ey21_register_sw1(struct ey21_key *key)
{
	struct device *dev = &key->spi->dev;
	struct regulator_config config = {
		.dev = dev,
		.driver_data = key,
	};
	struct regulator_dev *rdev;
	int sw0, sw0_check;
	unsigned int sel;

	mutex_lock(&key->io_lock);
	sw0 = ey21_read_locked(key, SWITCHERS0);
	sw0_check = ey21_read_locked(key, SWITCHERS0);
	mutex_unlock(&key->io_lock);
	if (sw0 < 0 || sw0 != sw0_check) {
		dev_warn(dev, "Unstable SWITCHERS0; skipping ey21-sw1 regulator\n");
		return;
	}
	sel = sw0 & SW1_MASK;
	if ((sw0 & SW1HI) || sel < SW1_MIN_SEL || sel > SW1_MAX_SEL) {
		dev_warn(dev, "Unexpected SWITCHERS0=%06x; skipping ey21-sw1 regulator\n",
			 sw0);
		return;
	}
	rdev = devm_regulator_register(dev, &ey21_sw1_desc, &config);
	if (IS_ERR(rdev)) {
		dev_warn(dev, "Failed to register ey21-sw1 regulator: %ld\n",
			 PTR_ERR(rdev));
		return;
	}
	dev_info(dev, "Registered ey21-sw1 DVS regulator (sel=%u, %u uV)\n",
		 sel, 600000 + sel * 25000);
}
#endif

static int ey21_open(struct input_dev *input)
{
	struct ey21_key *key = input_get_drvdata(input);
	int sense = ey21_sample(key, INT_SENSE1);

	if (sense < 0 || !sense || sense == 0xffffff)
		return key->use_irq ? 0 : -EIO;
	key->armed = !!(sense & ON1B);
	key->pressed = !(sense & ON1B);
	return 0;
}

static void ey21_poll(struct input_dev *input)
{
	struct ey21_key *key = input_get_drvdata(input);
	int sense = ey21_sample(key, INT_SENSE1);

	if (sense < 0 || !sense || sense == 0xffffff) {
		/* Let the saver abandon button-only mode if the bus fails. */
		input_event(input, EV_MSC, MSC_RAW, -EIO);
		input_sync(input);
		return;
	}
	if (sense & ON1B)
		key->armed = true;
	if (key->armed) {
		key->pressed = !(sense & ON1B);
		input_report_key(input, KEY_POWER, key->pressed);
		input_sync(input);
	}
}

static irqreturn_t ey21_irq(int irq, void *dev_id)
{
	struct ey21_key *key = dev_id;
	int stat0, mask0, stat1, mask1, sense1;
	u32 pend0 = 0, pend1 = 0;

	mutex_lock(&key->io_lock);
	stat0 = ey21_read_locked(key, INT_STAT0);
	mask0 = ey21_read_locked(key, INT_MASK0);
	stat1 = ey21_read_locked(key, INT_STAT1);
	mask1 = ey21_read_locked(key, INT_MASK1);
	sense1 = ey21_read_locked(key, INT_SENSE1);
	if (stat0 >= 0 && mask0 >= 0)
		pend0 = (u32)(stat0 & ~mask0) & 0xffffff;
	if (stat1 >= 0 && mask1 >= 0)
		pend1 = (u32)(stat1 & ~mask1) & 0xffffff;
	if (pend0)
		ey21_write_locked(key, INT_STAT0, pend0);
	if (pend1)
		ey21_write_locked(key, INT_STAT1, pend1);
	mutex_unlock(&key->io_lock);

	if (pend1 & TODA)
		dev_info(&key->spi->dev, "MC13892 RTC wake alarm fired\n");

	if (sense1 >= 0 && sense1 && sense1 != 0xffffff) {
		bool pressed = !(sense1 & ON1B);

		if (sense1 & ON1B)
			key->armed = true;
		if (key->armed && (pressed != key->pressed || (pend1 & ON1B))) {
			key->pressed = pressed;
			input_report_key(key->input, KEY_POWER, pressed);
			input_sync(key->input);
		}
	}

	return (pend0 | pend1) ? IRQ_HANDLED : IRQ_NONE;
}

static int ey21_setup_irq(struct ey21_key *key)
{
	struct spi_device *spi = key->spi;
	struct device *dev = &spi->dev;
	int stat0, mask0, stat1, mask1, sense1, ret;
	u32 pend0, pend1;

	if (spi->irq <= 0)
		return -EINVAL;

	mutex_lock(&key->io_lock);
	stat0 = ey21_read_locked(key, INT_STAT0);
	mask0 = ey21_read_locked(key, INT_MASK0);
	stat1 = ey21_read_locked(key, INT_STAT1);
	mask1 = ey21_read_locked(key, INT_MASK1);
	sense1 = ey21_read_locked(key, INT_SENSE1);
	if (stat0 < 0 || mask0 < 0 || stat1 < 0 || mask1 < 0 || sense1 < 0) {
		mutex_unlock(&key->io_lock);
		return -EIO;
	}
	dev_info(dev,
		 "MC13892 stat0=%06x mask0=%06x stat1=%06x mask1=%06x sense1=%06x\n",
		 stat0, mask0, stat1, mask1, sense1);
	/* Unmask ON1B (BIT(3)) only; preserve all other mask bits. */
	if (mask1 & ON1B) {
		mask1 &= ~ON1B;
		ret = ey21_write_locked(key, INT_MASK1, mask1);
		if (ret < 0) {
			mutex_unlock(&key->io_lock);
			return ret;
		}
	}
	/* Re-read and W1C any pending unmasked IRQs so PMIC_INT goes LOW. */
	stat0 = ey21_read_locked(key, INT_STAT0);
	stat1 = ey21_read_locked(key, INT_STAT1);
	pend0 = (stat0 >= 0) ? ((u32)(stat0 & ~mask0) & 0xffffff) : 0;
	pend1 = (stat1 >= 0) ? ((u32)(stat1 & ~mask1) & 0xffffff) : 0;
	if (pend0)
		ey21_write_locked(key, INT_STAT0, pend0);
	if (pend1)
		ey21_write_locked(key, INT_STAT1, pend1);
	if (sense1 && sense1 != 0xffffff) {
		key->armed = !!(sense1 & ON1B);
		key->pressed = !(sense1 & ON1B);
	}
	mutex_unlock(&key->io_lock);

	ret = devm_request_threaded_irq(dev, spi->irq, NULL, ey21_irq,
					IRQF_TRIGGER_HIGH | IRQF_ONESHOT,
					"ey21-pmic", key);
	if (ret) {
		dev_warn(dev, "Failed to request PMIC_INT IRQ %d: %d\n",
			 spi->irq, ret);
		return ret;
	}
	key->use_irq = true;
	dev_info(dev, "EY21 power key using PMIC_INT IRQ %d\n", spi->irq);
	return 0;
}

static int ey21_probe(struct spi_device *spi)
{
	struct device *dev = &spi->dev;
	struct ey21_key *key;
	struct input_dev *input;
	int id, ret;

	if (!of_machine_is_compatible("amazon,kindle-paperwhite") ||
	    (spi->mode & (SPI_CS_HIGH | SPI_CPOL | SPI_CPHA)) != SPI_CS_HIGH)
		return -ENODEV;
	key = devm_kzalloc(dev, sizeof(*key), GFP_KERNEL);
	if (!key)
		return -ENOMEM;
	key->spi = spi;
	mutex_init(&key->io_lock);
	spi_set_drvdata(spi, key);
	id = ey21_sample(key, IDENTIFICATION);
	if (id <= 0 || id == 0xffffff || id != ey21_sample(key, IDENTIFICATION))
		return dev_err_probe(dev, -ENODEV, "No stable MC13892 ID\n");
	dev_info(dev, "MC13892 revision register %06x\n", id);
	if (IS_ENABLED(CONFIG_CPU_FREQ) && id == 0x0055d4)
		ey21_log_standby(key);
#if IS_ENABLED(CONFIG_REGULATOR)
	if (id == 0x0055d4)
		ey21_register_sw1(key);
#endif
	if (IS_ENABLED(CONFIG_SENSORS_EY21_ADC) && id == 0x0055d4) {
		ret = ey21_adc_register(spi);
		if (ret)
			dev_warn(dev, "Charger telemetry unavailable: %d\n", ret);
	}
	input = devm_input_allocate_device(dev);
	if (!input)
		return -ENOMEM;
	key->input = input;
	input->name = "EY21 power key";
	input->id.bustype = BUS_SPI;
	input->open = ey21_open;
	input_set_drvdata(input, key);
	input_set_capability(input, EV_KEY, KEY_POWER);
	input_set_capability(input, EV_MSC, MSC_RAW);

	if (ey21_setup_irq(key)) {
		ret = input_setup_polling(input, ey21_poll);
		if (ret)
			return ret;
		input_set_poll_interval(input, 100);
	}

	if (of_property_read_bool(dev->of_node, "wakeup-source"))
		device_init_wakeup(dev, true);

	return input_register_device(input);
}

static ssize_t wake_alarm_secs_store(struct device *dev,
				     struct device_attribute *attr,
				     const char *buf, size_t count)
{
	struct ey21_key *key = dev_get_drvdata(dev);
	unsigned int secs;
	int day1 = -1, day2 = -1, tod = -1, mask1, ret;
	int tries;

	ret = kstrtouint(buf, 10, &secs);
	if (ret)
		return ret;
	if (secs != 0 &&
	    (secs < WAKE_ALARM_MIN_SECS || secs > WAKE_ALARM_MAX_SECS))
		return -EINVAL;

	mutex_lock(&key->io_lock);
	if (secs == 0) {
		ret = ey21_write_locked(key, RTC_ALARM, RTC_ALARM_DISABLED);
		if (ret < 0)
			goto out;
		mask1 = ey21_read_locked(key, INT_MASK1);
		if (mask1 < 0) {
			ret = mask1;
			goto out;
		}
		ret = ey21_write_locked(key, INT_MASK1, (u32)mask1 | TODA);
		if (ret < 0)
			goto out;
		ret = ey21_write_locked(key, INT_STAT1, TODA);
		if (ret < 0)
			goto out;
		dev_info(dev, "MC13892 RTC wake alarm disarmed\n");
		ret = 0;
		goto out;
	}

	for (tries = 0; tries < 5; tries++) {
		day1 = ey21_read_locked(key, RTC_DAY);
		tod = ey21_read_locked(key, RTC_TIME);
		day2 = ey21_read_locked(key, RTC_DAY);
		if (day1 < 0 || tod < 0 || day2 < 0) {
			ret = -EIO;
			goto out;
		}
		day1 &= RTC_DAY_MASK;
		tod &= RTC_TIME_MASK;
		day2 &= RTC_DAY_MASK;
		if (day1 == day2)
			break;
	}
	if (day1 != day2 || (unsigned int)tod >= RTC_SEC_PER_DAY) {
		ret = -EIO;
		goto out;
	}

	{
		u32 total = (u32)tod + secs;
		u32 alarm_day = ((u32)day1 + total / RTC_SEC_PER_DAY) & RTC_DAY_MASK;
		u32 alarm_tod = total % RTC_SEC_PER_DAY;

		/* Invalidate alarm before updating day/time to prevent false firing. */
		ret = ey21_write_locked(key, RTC_ALARM, RTC_ALARM_DISABLED);
		if (ret < 0)
			goto out;
		ret = ey21_write_locked(key, RTC_DAY_ALARM, alarm_day);
		if (ret < 0)
			goto out;
		ret = ey21_write_locked(key, RTC_ALARM, alarm_tod);
		if (ret < 0)
			goto out;
		ret = ey21_write_locked(key, INT_STAT1, TODA);
		if (ret < 0)
			goto out;
		mask1 = ey21_read_locked(key, INT_MASK1);
		if (mask1 < 0) {
			ret = mask1;
			goto out;
		}
		ret = ey21_write_locked(key, INT_MASK1, (u32)mask1 & ~TODA);
		if (ret < 0)
			goto out;
		dev_info(dev, "MC13892 RTC wake alarm armed for +%u s (day=%u tod=%u)\n",
			 secs, alarm_day, alarm_tod);
		ret = 0;
	}
out:
	mutex_unlock(&key->io_lock);
	return ret ? ret : count;
}
static DEVICE_ATTR_WO(wake_alarm_secs);

static struct attribute *ey21_button_attrs[] = {
	&dev_attr_wake_alarm_secs.attr,
	NULL,
};
ATTRIBUTE_GROUPS(ey21_button);

static int ey21_button_suspend(struct device *dev)
{
	struct ey21_key *key = dev_get_drvdata(dev);
	int ret;

	if (key->use_irq && device_may_wakeup(dev)) {
		ret = enable_irq_wake(key->spi->irq);
		if (ret)
			dev_warn(dev, "Failed to enable PMIC_INT wake: %d\n", ret);
		else
			key->irq_wake_enabled = true;
	}
	return 0;
}

static int ey21_button_resume(struct device *dev)
{
	struct ey21_key *key = dev_get_drvdata(dev);

	if (key->irq_wake_enabled) {
		disable_irq_wake(key->spi->irq);
		key->irq_wake_enabled = false;
	}
	return 0;
}

static DEFINE_SIMPLE_DEV_PM_OPS(ey21_button_pm_ops,
				ey21_button_suspend, ey21_button_resume);

static const struct of_device_id ey21_button_dt[] = {
	{ .compatible = "amazon,ey21-power-key" },
	{ }
};
static const struct spi_device_id ey21_button_ids[] = {
	{ "ey21-power-key" },
	{ }
};
static struct spi_driver ey21_button = {
	.driver = {
		.name = "ey21-power-key",
		.of_match_table = ey21_button_dt,
		.dev_groups = ey21_button_groups,
		.pm = pm_sleep_ptr(&ey21_button_pm_ops),
	},
	.probe = ey21_probe,
	.id_table = ey21_button_ids,
};
module_spi_driver(ey21_button);
MODULE_LICENSE("GPL");
