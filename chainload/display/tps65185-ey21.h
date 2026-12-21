/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef _TPS65185_EY21_H
#define _TPS65185_EY21_H

struct regmap;

int ey21_read_temperature(struct regmap *map, int *degrees_c);

#endif
