/* SPDX-License-Identifier: GPL-2.0-only */
/* EY21 firmware protocol from Lab126 cyttsp.c; no firmware flashing. */
static int cyttsp_ey21_handshake(struct cyttsp *ts, int mode)
{
	u8 host_mode, command;
	int error;
	msleep(5);
	error = ttsp_read_block_data(ts, CY_REG_BASE, 1, &host_mode);
	if (error)
		return error;
	command = mode < 0 ? host_mode : (u8)mode;
	command = (command & ~CY_HNDSHK_BIT) | ((host_mode ^ CY_HNDSHK_BIT) & CY_HNDSHK_BIT);
	return ttsp_send_command(ts, command);
}

static int cyttsp_ey21_initialize(struct cyttsp *ts)
{
	u8 command = 3, status = 0, scan_type = 2;
	/* Active scan 16 ms (0x10), idle timeout 1000 ms (0x64), LP scan 60 ms (0x06). */
	u8 intervals[3] = { 0x10, 0x64, 0x06 };
	int error;
	error = cyttsp_ey21_handshake(ts, CY_SYSINFO_MODE);
	if (error)
		return error;
	error = cyttsp_ey21_handshake(ts, -1);
	if (error)
		return error;
	/* The board firmware fills sysinfo only after its read-info command. */
	error = cyttsp_ey21_handshake(ts, -1);
	if (error)
		return error;
	error = ttsp_write_block_data(ts, 2, 1, &command);
	if (error)
		return error;
	error = cyttsp_ey21_handshake(ts, -1);
	if (error)
		return error;
	for (int n = 0; n < 100; ++n) {
		error = ttsp_read_block_data(ts, 1, 1, &status);
		if (error)
			return error;
		if (status == 0x82 || status == 0x86)
			break;
		msleep(100);
	}
	if (status != 0x82 && status != 0x86) {
		/* Vendor firmware also accepts populated sysinfo after this poll.
		 * Validate its mode and version below before proceeding. */
		dev_info(ts->dev, "EY21 sysinfo completion status=%02x; checking data\n", status);
	}
	error = cyttsp_ey21_handshake(ts, -1);
	if (error)
		return error;
	for (int n = 0; n < 25; ++n) {
		msleep(20);
		error = ttsp_read_block_data(ts, CY_REG_BASE, sizeof(ts->sysinfo_data), &ts->sysinfo_data);
		if (error)
			return error;
		if (ts->sysinfo_data.tts_verh || ts->sysinfo_data.tts_verl)
			break;
	}
	if (!ts->sysinfo_data.tts_verh && !ts->sysinfo_data.tts_verl)
		return dev_err_probe(ts->dev, -EIO, "EY21 sysinfo is empty\n");
	if (GET_HSTMODE(ts->sysinfo_data.hst_mode) != (CY_SYSINFO_MODE >> 4))
		return dev_err_probe(ts->dev, -EIO, "EY21 sysinfo mode mismatch\n");
	dev_info(ts->dev, "EY21 touch firmware %02x%02x, app %02x%02x\n",
		 ts->sysinfo_data.tts_verh, ts->sysinfo_data.tts_verl,
		 ts->sysinfo_data.app_verh, ts->sysinfo_data.app_verl);
	error = ttsp_write_block_data(ts, 0x1c, 1, &scan_type);
	if (error)
		return error;
	error = ttsp_write_block_data(ts, CY_REG_ACT_INTRVL, sizeof(intervals), intervals);
	if (error)
		return error;
	error = cyttsp_ey21_handshake(ts, -1);
	if (error)
		return error;
	msleep(20);
	error = cyttsp_ey21_handshake(ts, CY_OPERATE_MODE | CY_LOW_POWER_MODE);
	if (error)
		return error;
	error = cyttsp_ey21_handshake(ts, -1);
	if (error)
		return error;
	msleep(20);
	error = ttsp_read_block_data(ts, CY_REG_BASE, 14, &ts->xy_data);
	if (error)
		return error;
	if (GET_HSTMODE(ts->xy_data.hst_mode) != CY_OPERATE_MODE)
		return dev_err_probe(ts->dev, -EIO, "EY21 touch did not enter operational mode\n");
	dev_info(ts->dev, "EY21 touch operational LPM active (hst_mode=%02x)\n",
		 ts->xy_data.hst_mode);
	ts->deep_sleep = false;
	ts->state = CY_ACTIVE_STATE;
	return 0;
}

static int cyttsp_ey21_wake_pulse(struct cyttsp *ts)
{
	int error;

	if (!ts->wake_gpio)
		return -ENODEV;

	/* Stock mx50_yoshime_gpio.c: toggle KEY_COL1 (GPIO4_2) 1-0-1-0-1, 1 ms each. */
	error = gpiod_direction_output(ts->wake_gpio, 1);
	if (error) {
		dev_err(ts->dev, "EY21 touch wake gpio output failed: %d\n", error);
		return error;
	}
	mdelay(1);
	gpiod_set_value(ts->wake_gpio, 0);
	mdelay(1);
	gpiod_set_value(ts->wake_gpio, 1);
	mdelay(1);
	gpiod_set_value(ts->wake_gpio, 0);
	mdelay(1);
	gpiod_set_value(ts->wake_gpio, 1);
	error = gpiod_direction_input(ts->wake_gpio);
	if (error)
		dev_err(ts->dev, "EY21 touch wake gpio input failed: %d\n", error);
	return error;
}

static int cyttsp_ey21_enter_deep_sleep(struct cyttsp *ts)
{
	int error;

	if (ts->deep_sleep)
		return 0;

	error = ttsp_send_command(ts, CY_DEEP_SLEEP_MODE);
	if (error) {
		dev_err(ts->dev, "EY21 touch deep sleep command failed: %d\n", error);
		return error;
	}
	msleep(100);
	ts->deep_sleep = true;
	return 0;
}

static int cyttsp_ey21_disable(struct cyttsp *ts)
{
	int error;

	error = cyttsp_ey21_enter_deep_sleep(ts);
	if (error)
		return error;

	disable_irq(ts->irq);
	return 0;
}

static int cyttsp_ey21_enable(struct cyttsp *ts)
{
	int error;

	if (ts->deep_sleep) {
		error = cyttsp_ey21_wake_pulse(ts);
		if (error)
			return error;
	}

	error = ttsp_read_block_data(ts, CY_REG_BASE, 14, &ts->xy_data);
	if (error) {
		dev_err(ts->dev, "EY21 touch wake read failed: %d\n", error);
		return error;
	}

	if (GET_HSTMODE(ts->xy_data.hst_mode) != CY_OPERATE_MODE) {
		dev_err(ts->dev, "EY21 touch unexpected mode after wake: %02x\n",
			ts->xy_data.hst_mode);
		return -EIO;
	}

	if (ts->deep_sleep) {
		error = cyttsp_ey21_handshake(ts, CY_OPERATE_MODE | CY_LOW_POWER_MODE);
		if (error)
			dev_warn(ts->dev, "EY21 touch LPM restore failed: %d\n", error);
		ts->deep_sleep = false;
	}

	enable_irq(ts->irq);
	return 0;
}
