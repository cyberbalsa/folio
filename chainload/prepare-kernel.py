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
        source += "\n" + Path(__file__).with_name("ey21-cpuidle.inc").read_text()
    (args.destination / machine).write_text(source)
    relative = Path("drivers/input/touchscreen")
    header = (args.source / relative / "cyttsp_core.h").read_text()
    header = replace_once(header, "\tbool suspended;", "\tbool suspended;\n\tbool ey21;")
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


if __name__ == "__main__":
    main()
