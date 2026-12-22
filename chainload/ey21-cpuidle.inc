// SPDX-License-Identifier: GPL-2.0-only
/* Fallback ARM WFI CPUIdle driver when CONFIG_PM is disabled.
 * When CONFIG_PM is enabled, imx50_pm_init() registers imx5_cpuidle (SRPG).
 */
#if IS_ENABLED(CONFIG_CPU_IDLE) && !IS_ENABLED(CONFIG_PM)
#include <linux/cpuidle.h>
#include <linux/of.h>
#include <asm/cpuidle.h>

static struct cpuidle_driver ey21_idle_driver = {
	.name = "ey21-wfi",
	.states[0] = ARM_CPUIDLE_WFI_STATE,
	.state_count = 1,
};

static int __init ey21_idle_register(void)
{
	if (!of_machine_is_compatible("amazon,kindle-paperwhite"))
		return 0;

	return cpuidle_register(&ey21_idle_driver, NULL);
}
device_initcall(ey21_idle_register);
#endif
