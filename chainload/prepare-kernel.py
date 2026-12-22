"""Apply narrowly scoped physical-board support to a separate Linux source copy."""

from __future__ import annotations

import argparse
import shutil
from pathlib import Path


def replace_once(text: str, old: str, new: str) -> str:
    if text.count(old) != 1:
        raise ValueError(f"Kernel source does not match expected fragment: {old[:70]!r}")
    return text.replace(old, new, 1)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("destination", type=Path)
    parser.add_argument("--mmc-mode", choices=("sdma", "pio"), default="pio")
    parser.add_argument("--ddr-wait", action="store_true")
    parser.add_argument("--governors", action="store_true")
    args = parser.parse_args()
    machine = Path("arch/arm/mach-imx/mach-imx50.c")
    source = (args.source / machine).read_text()
    if args.governors:
        common_h = Path("arch/arm/mach-imx/common.h")
        common = (args.source / common_h).read_text()
        common = replace_once(
            common,
            "#ifdef CONFIG_SUSPEND\nvoid imx53_suspend(void __iomem *ocram_vbase);\n"
            "extern const u32 imx53_suspend_sz;\n"
            "void imx6_suspend(void __iomem *ocram_vbase);\n#else\n"
            "static inline void imx53_suspend(void __iomem *ocram_vbase) {}\n"
            "static __maybe_unused const u32 imx53_suspend_sz;\n"
            "static inline void imx6_suspend(void __iomem *ocram_vbase) {}\n#endif",
            "#ifdef CONFIG_SUSPEND\nvoid imx50_suspend(void __iomem *ocram_vbase);\n"
            "extern const u32 imx50_suspend_sz;\n"
            "void imx53_suspend(void __iomem *ocram_vbase);\n"
            "extern const u32 imx53_suspend_sz;\n"
            "void imx6_suspend(void __iomem *ocram_vbase);\n#else\n"
            "static inline void imx50_suspend(void __iomem *ocram_vbase) {}\n"
            "static __maybe_unused const u32 imx50_suspend_sz;\n"
            "static inline void imx53_suspend(void __iomem *ocram_vbase) {}\n"
            "static __maybe_unused const u32 imx53_suspend_sz;\n"
            "static inline void imx6_suspend(void __iomem *ocram_vbase) {}\n#endif",
        )
        common = replace_once(
            common,
            "#ifdef CONFIG_PM\nvoid imx51_pm_init(void);\nvoid imx53_pm_init(void);\n"
            "#else\nstatic inline void imx51_pm_init(void) {}\n"
            "static inline void imx53_pm_init(void) {}\n#endif",
            "#ifdef CONFIG_PM\nvoid imx50_pm_init(void);\nvoid imx51_pm_init(void);\n"
            "void imx53_pm_init(void);\n#else\n"
            "static inline void imx50_pm_init(void) {}\n"
            "static inline void imx51_pm_init(void) {}\n"
            "static inline void imx53_pm_init(void) {}\n#endif",
        )
        (args.destination / common_h).write_text(common)

        mxc_h = Path("arch/arm/mach-imx/mxc.h")
        mxc = (args.source / mxc_h).read_text()
        mxc = replace_once(
            mxc,
            "int tzic_enable_wake(void);",
            "int tzic_enable_wake(void);\nint tzic_enable_suspend_wake(void);",
        )
        (args.destination / mxc_h).write_text(mxc)

        tzic_c = Path("arch/arm/mach-imx/tzic.c")
        tzic = (args.source / tzic_c).read_text()
        tzic = replace_once(
            tzic,
            "\tfor (i = 0; i < 4; i++)\n"
            "\t\timx_writel(imx_readl(tzic_base + TZIC_ENSET0(i)),\n"
            "\t\t\t   tzic_base + TZIC_WAKEUP0(i));\n\n"
            "\treturn 0;\n}",
            "\tfor (i = 0; i < 4; i++)\n"
            "\t\timx_writel(imx_readl(tzic_base + TZIC_ENSET0(i)),\n"
            "\t\t\t   tzic_base + TZIC_WAKEUP0(i));\n\n"
            "\treturn 0;\n}\n\n"
            "int tzic_enable_suspend_wake(void)\n{\n"
            "\timx_writel(1, tzic_base + TZIC_DSMINT);\n"
            "\tif (unlikely(imx_readl(tzic_base + TZIC_DSMINT) == 0))\n"
            "\t\treturn -EAGAIN;\n\n"
            "\treturn 0;\n}",
        )
        (args.destination / tzic_c).write_text(tzic)

        mach_makefile = Path("arch/arm/mach-imx/Makefile")
        makefile = (args.source / mach_makefile).read_text()
        makefile = replace_once(
            makefile,
            "ifeq ($(CONFIG_SUSPEND),y)\n"
            "obj-$(CONFIG_SOC_IMX6) += suspend-imx6.o\n"
            "obj-$(CONFIG_SOC_IMX53) += suspend-imx53.o\n"
            "endif",
            "ifeq ($(CONFIG_SUSPEND),y)\n"
            "obj-$(CONFIG_SOC_IMX6) += suspend-imx6.o\n"
            "obj-$(CONFIG_SOC_IMX50) += suspend-imx50.o\n"
            "obj-$(CONFIG_SOC_IMX53) += suspend-imx53.o\n"
            "endif",
        )
        (args.destination / mach_makefile).write_text(makefile)
        shutil.copyfile(
            Path(__file__).with_name("suspend-imx50.S"),
            args.destination / "arch/arm/mach-imx/suspend-imx50.S",
        )

        pm_imx5 = Path("arch/arm/mach-imx/pm-imx5.c")
        pm = (args.source / pm_imx5).read_text()
        pm = replace_once(
            pm,
            "#include <linux/clk.h>\n",
            "#include <linux/clk.h>\n#include <linux/delay.h>\n",
        )
        pm = replace_once(
            pm,
            "#define MXC_SRPGCR_PCR\t\t\t1\n",
            "#define MXC_SRPGCR_PCR\t\t\t1\n\n"
            "#define MX50_DATABAHN_BASE_ADDR\t\t0x14000000\n"
            "#define MX50_DATABAHN_CTL_REG20\t\t0x50\n"
            "#define MX50_ANADIG_BASE_ADDR\t\t0x41018000\n"
            "#define MX50_ANADIG_MISC_SET\t\t0x64\n"
            "#define MX50_ANADIG_MISC_CLR\t\t0x68\n"
            "#define MX50_ANADIG_REF_PWD\t\tBIT(18)\n"
            "#define MX50_ANADIG_REF_SELFBIAS_OFF\tBIT(20)\n"
            "#define MX50_PLL1_BASE_ADDR\t\t0x63f80000\n",
        )
        pm = replace_once(
            pm,
            "static const struct imx5_pm_data imx51_pm_data __initconst = {",
            "static const struct imx5_pm_data imx50_pm_data __initconst = {\n"
            "\t.ccm_addr = 0x53fd4000,\n"
            "\t.cortex_addr = 0x63fa0000,\n"
            "\t.gpc_addr = 0x53fd8000,\n"
            "\t.suspend_asm = &imx50_suspend,\n"
            "\t.suspend_asm_sz = &imx50_suspend_sz,\n"
            "};\n\n"
            "static const struct imx5_pm_data imx51_pm_data __initconst = {",
        )
        pm = replace_once(
            pm,
            "static void __iomem *ccm_base;",
            "struct imx50_cpu_suspend_info {\n"
            "\tvoid __iomem\t*databahn_base;\n"
            "\tvoid __iomem\t*ccm_base;\n"
            "\tvoid __iomem\t*pll1_base;\n"
            "} __aligned(8);\n\n"
            "static void __iomem *ccm_base;\n"
            "static void __iomem *databahn_base;\n"
            "static void __iomem *apll_base;\n"
            "static void __iomem *pll1_base;",
        )
        pm = replace_once(
            pm,
            "\tif (state == PM_SUSPEND_MEM) {\n"
            "\t\tlocal_flush_tlb_all();\n"
            "\t\tflush_cache_all();\n\n"
            "\t\t/*clear the EMPGC0/1 bits */\n"
            "\t\timx_writel(0, gpc_base + MXC_SRPG_EMPGC0_SRPGCR);\n"
            "\t\timx_writel(0, gpc_base + MXC_SRPG_EMPGC1_SRPGCR);\n\n"
            "\t\tif (imx5_suspend_in_ocram_fn)\n"
            "\t\t\timx5_suspend_in_ocram_fn(suspend_ocram_base);\n"
            "\t\telse\n"
            "\t\t\tcpu_do_idle();\n\n"
            "\t} else {\n"
            "\t\tcpu_do_idle();\n"
            "\t}",
            "\tif (state == PM_SUSPEND_MEM) {\n"
            "\t\tif (__mxc_cpu_type == MXC_CPU_MX50) {\n"
            "\t\t\tu32 databahn_mode;\n\n"
            "\t\t\tif (!imx5_suspend_in_ocram_fn) {\n"
            "\t\t\t\timx_writel(0, gpc_base + MXC_SRPG_EMPGC0_SRPGCR);\n"
            "\t\t\t\timx_writel(0, gpc_base + MXC_SRPG_EMPGC1_SRPGCR);\n"
            "\t\t\t\tmx5_cpu_lp_set(IMX5_DEFAULT_CPU_IDLE_STATE);\n"
            "\t\t\t\treturn -ENOSYS;\n"
            "\t\t\t}\n\n"
            "\t\t\tif (tzic_enable_suspend_wake()) {\n"
            "\t\t\t\timx_writel(0, gpc_base + MXC_SRPG_EMPGC0_SRPGCR);\n"
            "\t\t\t\timx_writel(0, gpc_base + MXC_SRPG_EMPGC1_SRPGCR);\n"
            "\t\t\t\tmx5_cpu_lp_set(IMX5_DEFAULT_CPU_IDLE_STATE);\n"
            "\t\t\t\treturn -EAGAIN;\n"
            "\t\t\t}\n\n"
            "\t\t\tlocal_flush_tlb_all();\n"
            "\t\t\tflush_cache_all();\n\n"
            "\t\t\tdatabahn_mode = readl(databahn_base + MX50_DATABAHN_CTL_REG20);\n\n"
            "\t\t\t/* Clear SELF_BIAS and power down ANADIG bandgap. */\n"
            "\t\t\twritel(MX50_ANADIG_REF_SELFBIAS_OFF,\n"
            "\t\t\t       apll_base + MX50_ANADIG_MISC_CLR);\n"
            "\t\t\twritel(MX50_ANADIG_REF_PWD,\n"
            "\t\t\t       apll_base + MX50_ANADIG_MISC_SET);\n\n"
            "\t\t\timx5_suspend_in_ocram_fn(suspend_ocram_base);\n\n"
            "\t\t\t/* Power up ANADIG bandgap and restore SELF_BIAS. */\n"
            "\t\t\twritel(MX50_ANADIG_REF_PWD,\n"
            "\t\t\t       apll_base + MX50_ANADIG_MISC_CLR);\n"
            "\t\t\tudelay(100);\n"
            "\t\t\twritel(MX50_ANADIG_REF_SELFBIAS_OFF,\n"
            "\t\t\t       apll_base + MX50_ANADIG_MISC_SET);\n\n"
            "\t\t\twritel(databahn_mode,\n"
            "\t\t\t       databahn_base + MX50_DATABAHN_CTL_REG20);\n"
            "\t\t\timx_writel(0, gpc_base + MXC_SRPG_EMPGC0_SRPGCR);\n"
            "\t\t\timx_writel(0, gpc_base + MXC_SRPG_EMPGC1_SRPGCR);\n"
            "\t\t} else {\n"
            "\t\t\tlocal_flush_tlb_all();\n"
            "\t\t\tflush_cache_all();\n\n"
            "\t\t\tif (imx5_suspend_in_ocram_fn)\n"
            "\t\t\t\timx5_suspend_in_ocram_fn(suspend_ocram_base);\n"
            "\t\t\telse\n"
            "\t\t\t\tcpu_do_idle();\n\n"
            "\t\t\t/* Clear EMPGC0/1 bits after resume. */\n"
            "\t\t\timx_writel(0, gpc_base + MXC_SRPG_EMPGC0_SRPGCR);\n"
            "\t\t\timx_writel(0, gpc_base + MXC_SRPG_EMPGC1_SRPGCR);\n"
            "\t\t}\n"
            "\t} else {\n"
            "\t\tif (tzic_enable_suspend_wake())\n"
            "\t\t\treturn -EAGAIN;\n"
            "\t\tcpu_do_idle();\n"
            "\t}",
        )
        pm = replace_once(
            pm,
            "static int mx5_pm_valid(suspend_state_t state)\n{\n"
            "\treturn (state > PM_SUSPEND_ON && state <= PM_SUSPEND_MAX);\n}",
            "static int mx5_pm_valid(suspend_state_t state)\n{\n"
            "\tif (__mxc_cpu_type == MXC_CPU_MX50 && state == PM_SUSPEND_MEM)\n"
            "\t\treturn imx5_suspend_in_ocram_fn != NULL;\n"
            "\treturn (state > PM_SUSPEND_ON && state <= PM_SUSPEND_MAX);\n}",
        )
        pm = replace_once(
            pm,
            "static int __init imx5_suspend_init(const struct imx5_pm_data *soc_data)\n{",
            "static int __init imx50_suspend_init(const struct imx5_pm_data *soc_data)\n"
            "{\n"
            "\tstruct imx50_cpu_suspend_info *suspend_info;\n"
            "\tvoid (*suspend_asm)(void __iomem *) = soc_data->suspend_asm;\n"
            "\tint ret;\n\n"
            "\tif (!IS_ENABLED(CONFIG_SUSPEND) || !suspend_asm)\n"
            "\t\treturn 0;\n\n"
            "\tif (!soc_data->suspend_asm_sz || !*soc_data->suspend_asm_sz)\n"
            "\t\treturn -EINVAL;\n\n"
            "\tBUILD_BUG_ON(offsetof(struct imx50_cpu_suspend_info, databahn_base) != 0);\n"
            "\tBUILD_BUG_ON(offsetof(struct imx50_cpu_suspend_info, ccm_base) != 4);\n"
            "\tBUILD_BUG_ON(offsetof(struct imx50_cpu_suspend_info, pll1_base) != 8);\n\n"
            "\tdatabahn_base = ioremap(MX50_DATABAHN_BASE_ADDR, SZ_4K);\n"
            "\tif (!databahn_base)\n"
            "\t\treturn -ENOMEM;\n\n"
            "\tapll_base = ioremap(MX50_ANADIG_BASE_ADDR, SZ_4K);\n"
            "\tif (!apll_base) {\n"
            "\t\tret = -ENOMEM;\n"
            "\t\tgoto failed_map_apll;\n"
            "\t}\n\n"
            "\tpll1_base = ioremap(MX50_PLL1_BASE_ADDR, SZ_16K);\n"
            "\tif (!pll1_base) {\n"
            "\t\tret = -ENOMEM;\n"
            "\t\tgoto failed_map_pll1;\n"
            "\t}\n\n"
            "\tret = imx_suspend_alloc_ocram(\n"
            "\t\t*soc_data->suspend_asm_sz + sizeof(*suspend_info),\n"
            "\t\t&suspend_ocram_base, NULL);\n"
            "\tif (ret)\n"
            "\t\tgoto failed_alloc_ocram;\n\n"
            "\tsuspend_info = (struct imx50_cpu_suspend_info __force *)suspend_ocram_base;\n"
            "\tsuspend_info->databahn_base = databahn_base;\n"
            "\tsuspend_info->ccm_base = ccm_base;\n"
            "\tsuspend_info->pll1_base = pll1_base;\n\n"
            "\timx5_suspend_in_ocram_fn = fncpy(\n"
            "\t\tsuspend_ocram_base + sizeof(*suspend_info),\n"
            "\t\tsuspend_asm,\n"
            "\t\t*soc_data->suspend_asm_sz);\n\n"
            '\tpr_info("imx50: OCRAM STOP suspend ready (%u bytes)\\n",\n'
            "\t\t*soc_data->suspend_asm_sz);\n"
            "\treturn 0;\n\n"
            "failed_alloc_ocram:\n"
            "\tiounmap(pll1_base);\n"
            "\tpll1_base = NULL;\n"
            "failed_map_pll1:\n"
            "\tiounmap(apll_base);\n"
            "\tapll_base = NULL;\n"
            "failed_map_apll:\n"
            "\tiounmap(databahn_base);\n"
            "\tdatabahn_base = NULL;\n"
            "\treturn ret;\n"
            "}\n\n"
            "static int __init imx5_suspend_init(const struct imx5_pm_data *soc_data)\n{",
        )
        pm = replace_once(
            pm,
            "\tif (!suspend_asm)\n\t\treturn 0;\n\n"
            "\tif (!soc_data->suspend_asm_sz || !*soc_data->suspend_asm_sz)",
            "\tif (__mxc_cpu_type == MXC_CPU_MX50)\n"
            "\t\treturn imx50_suspend_init(soc_data);\n\n"
            "\tif (!suspend_asm)\n\t\treturn 0;\n\n"
            "\tif (!soc_data->suspend_asm_sz || !*soc_data->suspend_asm_sz)",
        )
        pm = replace_once(
            pm,
            "void __init imx51_pm_init(void)",
            "void __init imx50_pm_init(void)\n"
            "{\n"
            "\tif (IS_ENABLED(CONFIG_SOC_IMX50))\n"
            "\t\timx5_pm_common_init(&imx50_pm_data);\n"
            "}\n\n"
            "void __init imx51_pm_init(void)",
        )
        (args.destination / pm_imx5).write_text(pm)

        source = replace_once(
            source,
            "static const char * const imx50_dt_board_compat[] __initconst = {",
            "static void __init imx50_init_late(void)\n"
            "{\n"
            "\timx50_pm_init();\n"
            "}\n\n"
            "static const char * const imx50_dt_board_compat[] __initconst = {",
        )
        source = replace_once(
            source,
            "\t.init_early\t= imx50_init_early,\n\t.dt_compat\t= imx50_dt_board_compat,",
            "\t.init_early\t= imx50_init_early,\n"
            "\t.init_late\t= imx50_init_late,\n"
            "\t.dt_compat\t= imx50_dt_board_compat,",
        )
        source += "\n" + Path(__file__).with_name("ey21-cpuidle.inc").read_text()
    (args.destination / machine).write_text(source)
    relative = Path("drivers/input/touchscreen")
    header = (args.source / relative / "cyttsp_core.h").read_text()
    header = replace_once(
        header,
        "\tbool suspended;",
        "\tbool suspended;\n\tbool ey21;\n\tbool deep_sleep;",
    )
    header = replace_once(
        header,
        "\tstruct gpio_desc *reset_gpio;",
        "\tstruct gpio_desc *reset_gpio;\n\tstruct gpio_desc *wake_gpio;",
    )
    core = (args.source / relative / "cyttsp_core.c").read_text()
    core = "#include <linux/of.h>\n" + core
    core = replace_once(
        core,
        "\tts->reset_gpio = devm_gpiod_get_optional",
        '\tts->ey21 = of_device_is_compatible(dev->of_node, "amazon,ey21-touch");\n'
        "\tts->reset_gpio = devm_gpiod_get_optional",
    )
    core = replace_once(
        core,
        "\tif (IS_ERR(ts->reset_gpio)) {\n"
        "\t\terror = PTR_ERR(ts->reset_gpio);\n"
        '\t\tdev_err(dev, "Failed to request reset gpio, error %d\\n", error);\n'
        "\t\treturn ERR_PTR(error);\n\t}",
        "\tif (IS_ERR(ts->reset_gpio)) {\n"
        "\t\terror = PTR_ERR(ts->reset_gpio);\n"
        '\t\tdev_err(dev, "Failed to request reset gpio, error %d\\n", error);\n'
        "\t\treturn ERR_PTR(error);\n\t}\n\n"
        '\tts->wake_gpio = devm_gpiod_get_optional(dev, "wake", GPIOD_IN);\n'
        "\tif (IS_ERR(ts->wake_gpio)) {\n"
        "\t\terror = PTR_ERR(ts->wake_gpio);\n"
        '\t\tdev_err(dev, "Failed to request wake gpio, error %d\\n", error);\n'
        "\t\treturn ERR_PTR(error);\n\t}",
    )
    core = replace_once(
        core,
        "static int cyttsp_power_on(struct cyttsp *ts)\n{",
        '#include "cyttsp-ey21.inc"\n\nstatic int cyttsp_power_on(struct cyttsp *ts)\n{',
    )
    core = replace_once(
        core,
        "\terror = cyttsp_set_sysinfo_mode(ts);",
        "\tif (ts->ey21)\n\t\treturn cyttsp_ey21_initialize(ts);\n\n"
        "\terror = cyttsp_set_sysinfo_mode(ts);",
    )
    core = replace_once(
        core,
        "static int cyttsp_enable(struct cyttsp *ts)\n{\n\tint error;\n",
        "static int cyttsp_enable(struct cyttsp *ts)\n{\n\tint error;\n\n"
        "\tif (ts->ey21)\n\t\treturn cyttsp_ey21_enable(ts);\n",
    )
    core = replace_once(
        core,
        "static int cyttsp_disable(struct cyttsp *ts)\n{\n\tint error;\n",
        "static int cyttsp_disable(struct cyttsp *ts)\n{\n\tint error;\n\n"
        "\tif (ts->ey21)\n\t\treturn cyttsp_ey21_disable(ts);\n",
    )
    core = replace_once(
        core,
        "\tif (input_device_enabled(ts->input)) {\n"
        "\t\tretval = cyttsp_disable(ts);\n"
        "\t\tif (retval == 0)\n"
        "\t\t\tts->suspended = true;\n"
        "\t}",
        "\tif (input_device_enabled(ts->input)) {\n"
        "\t\tretval = cyttsp_disable(ts);\n"
        "\t\tif (retval == 0)\n"
        "\t\t\tts->suspended = true;\n"
        "\t} else if (ts->ey21) {\n"
        "\t\tretval = cyttsp_ey21_enter_deep_sleep(ts);\n"
        "\t\tif (retval == 0)\n"
        "\t\t\tts->suspended = true;\n"
        "\t}",
    )
    core = replace_once(
        core,
        "\t/* wait for TTSP Device to complete the operation */\n\tmsleep(CY_DELAY_DFLT);",
        "\t/* EY21's bootloader requires the vendor's 100 ms settle time. */\n"
        "\tmsleep(ts->ey21 ? 100 : CY_DELAY_DFLT);",
    )
    core = core.replace(
        "sizeof(ts->xy_data), &ts->xy_data", "(ts->ey21 ? 14 : sizeof(ts->xy_data)), &ts->xy_data"
    )
    core = core.replace(
        "sizeof(struct cyttsp_xydata), &ts->xy_data",
        "(ts->ey21 ? 14 : sizeof(struct cyttsp_xydata)), &ts->xy_data",
    )
    core = replace_once(core, "num_tch > CY_MAX_FINGER", "num_tch > (ts->ey21 ? 2 : CY_MAX_FINGER)")
    core = replace_once(
        core,
        "\t\tgpiod_set_value_cansleep(ts->reset_gpio, 1);",
        "\t\tif (ts->ey21) {\n"
        "\t\t\tgpiod_set_value_cansleep(ts->reset_gpio, 0);\n\t\t\tmsleep(20);\n"
        "\t\t\tgpiod_set_value_cansleep(ts->reset_gpio, 1);\n\t\t\tmsleep(40);\n"
        "\t\t\tgpiod_set_value_cansleep(ts->reset_gpio, 0);\n\t\t\tmsleep(20);\n"
        "\t\t\treturn;\n\t\t}\n\t\tgpiod_set_value_cansleep(ts->reset_gpio, 1);",
    )
    core = replace_once(
        core,
        "\terror = cyttsp_power_on(ts);\n\tif (error)\n\t\treturn ERR_PTR(error);",
        "\terror = cyttsp_power_on(ts);\n\tif (error) {\n"
        '\t\tdev_err(dev, "touch power-on failed: %d\\n", error);\n'
        "\t\treturn ERR_PTR(error);\n\t}",
    )
    target = args.destination / relative
    (target / "cyttsp_core.h").write_text(header)
    (target / "cyttsp_core.c").write_text(core)
    shutil.copyfile(Path(__file__).with_name("cyttsp-ey21.inc"), target / "cyttsp-ey21.inc")
    mmc_path = Path("drivers/mmc/host/sdhci-esdhc-imx.c")
    mmc = (args.source / mmc_path).read_text()
    quirks = "SDHCI_QUIRK_BROKEN_ADMA"
    if args.mmc_mode == "pio":
        quirks += " | SDHCI_QUIRK_BROKEN_DMA"
        mmc = replace_once(
            mmc,
            "\tcase SDHCI_TRANSFER_MODE:\n",
            "\tcase SDHCI_TRANSFER_MODE:\n"
            "\t\t/* EY21 eSDHC needs the same full-block PIO watermark as\n"
            "\t\t * the stock mx_sdhci driver. The upstream setup below\n"
            "\t\t * covers uSDHC only. Keep DMA paths unchanged. */\n"
            '\t\tif (of_machine_is_compatible("amazon,kindle-paperwhite") &&\n'
            "\t\t    !esdhc_is_usdhc(imx_data) && !(val & SDHCI_TRNS_DMA)) {\n"
            "\t\t\tu32 w = readl(host->ioaddr + ESDHC_WTMK_LVL);\n"
            "\t\t\tw &= ~(ESDHC_WTMK_LVL_RD_WML_MASK |\n"
            "\t\t\t       ESDHC_WTMK_LVL_WR_WML_MASK);\n"
            "\t\t\tw |= (128 << ESDHC_WTMK_LVL_RD_WML_SHIFT) |\n"
            "\t\t\t     (128 << ESDHC_WTMK_LVL_WR_WML_SHIFT);\n"
            "\t\t\twritel(w, host->ioaddr + ESDHC_WTMK_LVL);\n"
            "\t\t}\n",
        )
    mmc = replace_once(
        mmc,
        "\terr = sdhci_add_host(host);",
        "\t/* EY21 diagnostic transport selection; not a proven corruption fix. */\n"
        '\tif (of_machine_is_compatible("amazon,kindle-paperwhite")) {\n'
        f"\t\thost->quirks |= {quirks};\n"
        f'\t\tdev_info(&pdev->dev, "EY21 trial: MMC transport {args.mmc_mode}\\n");\n'
        "\t}\n\terr = sdhci_add_host(host);",
    )
    (args.destination / mmc_path).write_text(mmc)
    clock_path = Path("drivers/clk/imx/clk-imx5.c")
    clocks = (args.source / clock_path).read_text()
    clocks = replace_once(
        clocks,
        '\tclk[IMX5_CLK_CPU_PODF]\t\t= imx_clk_divider("cpu_podf", '
        '"cpu_podf_sel", MXC_CCM_CACRR, 0, 3);',
        "\t/* EY21: keep the CPU clock referenced and never propagate rate changes "
        "to its shared parent. */\n"
        '\tclk[IMX5_CLK_CPU_PODF] = imx_clk_divider_flags("cpu_podf", '
        '"cpu_podf_sel", MXC_CCM_CACRR, 0, 3,\n'
        '\t\tof_machine_is_compatible("amazon,kindle-paperwhite") '
        "? CLK_IS_CRITICAL : CLK_SET_RATE_PARENT);",
    )
    if args.ddr_wait:
        start = "static void __init mx50_clocks_init(struct device_node *np)"
        helper = Path(__file__).with_name("ey21-ddr-wait.inc").read_text()
        clocks = replace_once(clocks, start, helper + "\n" + start)
        hook = "\tmx5_clocks_common_init(ccm_base);"
        prefix, body = clocks.split(start)
        if hook not in body.split("\n}", 1)[0]:
            raise ValueError("Unexpected MX50 clock init")
        replacement = "\tey21_hold_ddr_in_wait(ccm_base);\n" + hook
        clocks = prefix + start + body.replace(hook, replacement, 1)
    (args.destination / clock_path).write_text(clocks)

    ci_imx_path = Path("drivers/usb/chipidea/ci_hdrc_imx.c")
    ci_imx = (args.source / ci_imx_path).read_text()
    ci_imx = replace_once(
        ci_imx,
        "static const struct ci_hdrc_imx_platform_flag imx27_usb_data = {\n"
        "\t.flags = CI_HDRC_DISABLE_STREAMING,\n"
        "};",
        "static const struct ci_hdrc_imx_platform_flag imx27_usb_data = {\n"
        "\t.flags = CI_HDRC_DISABLE_STREAMING,\n"
        "};\n\n"
        "static const struct ci_hdrc_imx_platform_flag imx50_usb_data = {\n"
        "\t.flags = CI_HDRC_SUPPORTS_RUNTIME_PM |\n"
        "\t\tCI_HDRC_DISABLE_STREAMING,\n"
        "};",
    )
    ci_imx = replace_once(
        ci_imx,
        '\t{ .compatible = "fsl,imx27-usb", .data = &imx27_usb_data},',
        '\t{ .compatible = "fsl,imx27-usb", .data = &imx27_usb_data},\n'
        '\t{ .compatible = "fsl,imx50-usb", .data = &imx50_usb_data},',
    )
    (args.destination / ci_imx_path).write_text(ci_imx)

    usbmisc_path = Path("drivers/usb/chipidea/usbmisc_imx.c")
    usbmisc = (args.source / usbmisc_path).read_text()
    usbmisc = replace_once(
        usbmisc,
        "static const struct usbmisc_ops imx51_usbmisc_ops = {",
        "#define MX50_UCTRL_OWIE\t\t\tBIT(27)\n"
        "#define MX50_USB_UTMI_PHYCTRL_CONF2\tBIT(26)\n"
        "#define MX50_UCTRL_H2OVBWK_EN\t\tBIT(6)\n\n"
        "static int usbmisc_imx50_set_wakeup(struct imx_usbmisc_data *data, bool enabled)\n"
        "{\n"
        "\tstruct imx_usbmisc *usbmisc = dev_get_drvdata(data->dev);\n"
        "\tunsigned long flags;\n"
        "\tu32 val;\n\n"
        "\tif (data->index != 0)\n"
        "\t\treturn 0;\n\n"
        "\tspin_lock_irqsave(&usbmisc->lock, flags);\n"
        "\tif (enabled) {\n"
        "\t\tval = readl(usbmisc->base);\n"
        "\t\twritel(val | MX50_UCTRL_OWIE, usbmisc->base);\n\n"
        "\t\tval = readl(usbmisc->base + MX53_USB_OTG_PHY_CTRL_0_OFFSET);\n"
        "\t\twritel(val | MX50_USB_UTMI_PHYCTRL_CONF2,\n"
        "\t\t       usbmisc->base + MX53_USB_OTG_PHY_CTRL_0_OFFSET);\n\n"
        "\t\tif (!data->ext_vbus && data->available_role != USB_DR_MODE_HOST) {\n"
        "\t\t\tval = readl(usbmisc->base + MX53_USB_UH2_CTRL_OFFSET);\n"
        "\t\t\twritel(val | MX50_UCTRL_H2OVBWK_EN,\n"
        "\t\t\t       usbmisc->base + MX53_USB_UH2_CTRL_OFFSET);\n"
        "\t\t}\n"
        "\t} else {\n"
        "\t\tval = readl(usbmisc->base + MX53_USB_UH2_CTRL_OFFSET);\n"
        "\t\twritel(val & ~MX50_UCTRL_H2OVBWK_EN,\n"
        "\t\t       usbmisc->base + MX53_USB_UH2_CTRL_OFFSET);\n\n"
        "\t\tval = readl(usbmisc->base + MX53_USB_OTG_PHY_CTRL_0_OFFSET);\n"
        "\t\twritel(val & ~MX50_USB_UTMI_PHYCTRL_CONF2,\n"
        "\t\t       usbmisc->base + MX53_USB_OTG_PHY_CTRL_0_OFFSET);\n\n"
        "\t\tval = readl(usbmisc->base);\n"
        "\t\twritel(val & ~MX50_UCTRL_OWIE, usbmisc->base);\n"
        "\t}\n"
        "\tspin_unlock_irqrestore(&usbmisc->lock, flags);\n\n"
        "\tif (!enabled)\n"
        "\t\tudelay(100);\n\n"
        "\treturn 0;\n"
        "}\n\n"
        "static const struct usbmisc_ops imx50_usbmisc_ops = {\n"
        "\t.init = usbmisc_imx53_init,\n"
        "\t.set_wakeup = usbmisc_imx50_set_wakeup,\n"
        "};\n\n"
        "static const struct usbmisc_ops imx51_usbmisc_ops = {",
    )
    usbmisc = replace_once(
        usbmisc,
        '\t{\n\t\t.compatible = "fsl,imx51-usbmisc",\n\t\t.data = &imx51_usbmisc_ops,\n\t},',
        '\t{\n\t\t.compatible = "fsl,imx50-usbmisc",\n\t\t.data = &imx50_usbmisc_ops,\n\t},\n'
        '\t{\n\t\t.compatible = "fsl,imx51-usbmisc",\n\t\t.data = &imx51_usbmisc_ops,\n\t},',
    )
    (args.destination / usbmisc_path).write_text(usbmisc)


if __name__ == "__main__":
    main()
