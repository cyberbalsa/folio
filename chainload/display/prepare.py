"""Install the separate physical EY21 framebuffer port in a disposable source tree."""

from __future__ import annotations

import shutil
import sys
from pathlib import Path


def main() -> None:
    source, target = map(Path, sys.argv[1:])
    files = Path(__file__).parent
    for name, dest in {
        "ey21-button.c": "drivers/input/ey21-button.c",
        "ey21-adc.c": "drivers/input/ey21-adc.c",
        "ey21-adc.h": "drivers/input/ey21-adc.h",
        "epdc-ey21.c": "drivers/video/fbdev/epdc-ey21.c",
        "epdc_regs.h": "drivers/video/fbdev/epdc_regs.h",
        "mxcfb.h": "drivers/video/fbdev/mxcfb.h",
        "tps65185.c": "drivers/regulator/tps65185-ey21.c",
        "tps65185-ey21.h": "include/linux/regulator/tps65185-ey21.h",
        "clk-imx50-ey21.c": "drivers/clk/imx/clk-imx50-ey21.c",
    }.items():
        shutil.copyfile(files / name, target / dest)
    additions = {
        "drivers/input/Makefile": (
            "\nobj-$(CONFIG_INPUT_EY21_POWER) += ey21-button.o\n"
            "obj-$(CONFIG_SENSORS_EY21_ADC) += ey21-adc.o\n"
        ),
        "drivers/input/Kconfig": (
            '\nconfig INPUT_EY21_POWER\n\tbool "EY21 MC13892 power button"\n'
            "\tdepends on INPUT && SPI_IMX && ARCH_MXC\n"
            '\nconfig SENSORS_EY21_ADC\n\tbool "EY21 MC13892 charger-path telemetry"\n'
            "\tdepends on INPUT_EY21_POWER && HWMON=y\n"
        ),
        "drivers/video/fbdev/Makefile": "\nobj-$(CONFIG_FB_EY21) += epdc-ey21.o\n",
        "drivers/video/fbdev/Kconfig": (
            '\nconfig FB_EY21\n\tbool "Physical EY21 EPDC"\n'
            "\tdepends on FB && ARCH_MXC && I2C && REGULATOR\n"
            "\tselect FB_SYSMEM_HELPERS\n\tselect REGMAP_I2C\n"
        ),
        "drivers/regulator/Makefile": "\nobj-$(CONFIG_FB_EY21) += tps65185-ey21.o\n",
        "drivers/clk/imx/Makefile": "\nobj-$(CONFIG_FB_EY21) += clk-imx50-ey21.o\n",
        "drivers/clk/imx/clk.h": (
            "\nvoid imx50_pw1_epdc_clocks(void __iomem *base, struct clk **clks);\n"
        ),
    }
    for name, extra in additions.items():
        (target / name).write_text((source / name).read_text() + extra)
    name = "include/dt-bindings/clock/imx5-clock.h"
    text = (source / name).read_text()
    old = "#define IMX5_CLK_END\t\t\t206"
    if text.count(old) != 1:
        raise ValueError("Unexpected clock binding")
    text = text.replace(
        old,
        "#define IMX5_CLK_EPDC_APBH 206\n#define IMX5_CLK_EPDC_AXI 207\n"
        "#define IMX5_CLK_EPDC_PIX 208\n#define IMX5_CLK_END 209",
    )
    (target / name).write_text(text)
    name = "drivers/clk/imx/clk-imx5.c"
    # The base board preparation protects the live CPU clock. Preserve it.
    text = (target / name).read_text()
    old = (
        "\tclk[IMX5_CLK_IPU_DI0_GATE]\t= imx_clk_gate2("
        '"ipu_di0_gate", "ipu_di0_sel", MXC_CCM_CCGR6, 10);'
    )
    if text.count(old) != 1:
        raise ValueError("Unexpected clock gate")
    guard = 'IS_ENABLED(CONFIG_FB_EY21) && of_machine_is_compatible("amazon,kindle-paperwhite")'
    text = text.replace(old, f"\tif (!({guard}))\n\t" + old)
    old = "\tmx5_clocks_common_init(ccm_base);"
    text = text.replace(
        old, old + f"\n\tif ({guard})\n\t\timx50_pw1_epdc_clocks(ccm_base, clk);", 1
    )
    (target / name).write_text(text)


if __name__ == "__main__":
    main()
