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
	error = cyttsp_ey21_handshake(ts, -1);
	if (error)
		return error;
	msleep(20);
	error = cyttsp_ey21_handshake(ts, CY_OPERATE_MODE);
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
	ts->state = CY_ACTIVE_STATE;
	return 0;
}
