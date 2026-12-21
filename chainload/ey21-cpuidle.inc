// SPDX-License-Identifier: GPL-2.0-only
/* i.MX50 has no arm_pm_idle callback for the i.MX51/53 SRPG driver.
 * Expose the same ARM WFI used by arch_cpu_idle() to Linux CPUIdle.
 * Advertise no unqualified retention, rail switching or STOP states.
 */
#if IS_ENABLED(CONFIG_CPU_IDLE)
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
