/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef EY21_ADC_H
#define EY21_ADC_H
struct spi_device;
int ey21_adc_register(struct spi_device *spi);
#endif
