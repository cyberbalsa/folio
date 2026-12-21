// SPDX-License-Identifier: GPL-2.0-only
/* MC13892 ON1B sense. Only poll while the saver has evdev open.
 * Leave charger, reset, IRQ masks and status untouched.
 */
#include <linux/input.h>
#include <linux/module.h>
#include <linux/of.h>
#include <linux/spi/spi.h>

#include "ey21-adc.h"

#define INT_MASK1 4
#define INT_SENSE1 5
#define IDENTIFICATION 7
#define POWER_CTL2 15
#define SWITCHERS0 24
#define SWITCHERS4 28
#define REGULATOR_MODE0 32
#define REGULATOR_MODE1 33
#define ON1B BIT(3)

struct ey21_key {
	struct spi_device *spi;
	u32 command;
	u32 reply;
	bool armed;
};

static int ey21_sample(struct ey21_key *key, u8 reg)
{
	struct spi_transfer xfer = {
		.tx_buf = &key->command, .rx_buf = &key->reply,
		.len = sizeof(key->command), .bits_per_word = 32,
	};
	int ret;

	/* All commands are reads. Keep bit 31 clear. */
	key->command = reg << 25;
	key->reply = 0;
	ret = spi_sync_transfer(key->spi, &xfer, 1);
	return ret < 0 ? ret : (int)(key->reply & 0xffffff);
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

static int ey21_open(struct input_dev *input)
{
	struct ey21_key *key = input_get_drvdata(input);
	int sense = ey21_sample(key, INT_SENSE1);

	if (sense < 0 || !sense || sense == 0xffffff)
		return -EIO;
	key->armed = sense & ON1B;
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
		input_report_key(input, KEY_POWER, !(sense & ON1B));
		input_sync(input);
	}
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
	id = ey21_sample(key, IDENTIFICATION);
	if (id <= 0 || id == 0xffffff || id != ey21_sample(key, IDENTIFICATION))
		return dev_err_probe(dev, -ENODEV, "No stable MC13892 ID\n");
	dev_info(dev, "MC13892 revision register %06x\n", id);
	if (IS_ENABLED(CONFIG_CPU_FREQ) && id == 0x0055d4)
		ey21_log_standby(key);
	if (IS_ENABLED(CONFIG_SENSORS_EY21_ADC) && id == 0x0055d4) {
		ret = ey21_adc_register(spi);
		if (ret)
			dev_warn(dev, "Charger telemetry unavailable: %d\n", ret);
	}
	input = devm_input_allocate_device(dev);
	if (!input)
		return -ENOMEM;
	input->name = "EY21 power key";
	input->id.bustype = BUS_SPI;
	input->open = ey21_open;
	input_set_drvdata(input, key);
	input_set_capability(input, EV_KEY, KEY_POWER);
	input_set_capability(input, EV_MSC, MSC_RAW);
	ret = input_setup_polling(input, ey21_poll);
	if (ret)
		return ret;
	input_set_poll_interval(input, 100);
	return input_register_device(input);
}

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
	},
	.probe = ey21_probe,
	.id_table = ey21_button_ids,
};
module_spi_driver(ey21_button);
MODULE_LICENSE("GPL");
