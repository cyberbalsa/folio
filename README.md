# Folio for the Kindle Paperwhite EY21

Folio runs a Linux 6.18 desktop on the first Kindle Paperwhite. Open it from KUAL and reboot to return to Amazon software. The loader starts the kernel in RAM and leaves the bootloader, boot partitions and stock kernel in place.

**Experimental hardware preview.** Back up your Kindle before trying it. A kernel failure or forced reset can corrupt storage. This is an offline, single-user system. Apps and the terminal run as root. Install only software you trust.

[Download the EY21 ZIP and checksums](https://github.com/cyberbalsa/folio/releases/tag/v0.1.0-preview.1) · [Build from source](BUILD.md) · [Licenses](THIRD_PARTY.md)

<p>
  <img alt="Home with the reading shortcut and application launcher" src="screens/home.png" width="31%">
  <img alt="Foot terminal with the touch keyboard" src="screens/terminal.png" width="31%">
  <img alt="Sleep timer and wake options" src="screens/sleep.png" width="31%">
</p>

*Screens captured from the ARM desktop on a simulated panel. The status bar shows host CPU and memory.*

## Before you start

- First-generation Paperwhite, model **EY21**, running stock **5.6.1.1** with working KUAL and permission to run native extensions as root. KUAL is a prerequisite.
- Charge to 50% or higher. Leave at least 180 MiB free before copying.
- Tested on one 256 MiB Wi-Fi reader. Other Celeste revisions are unverified. The loader checks the board family, kernel, disk layout and panel format. A different firmware, replacement screen or missing calibration can prevent startup. Never bypass these checks or copy another reader's panel files.

## Install

1. Download **Folio-EY21-v0.1.0-preview.1.zip** from Releases. GitHub's automatic source archives are for building.
2. Connect the Kindle over USB. Extract the ZIP at the top level of the Kindle drive. Merge the two folders. You should see `extensions/folio/menu.json` and `folio/<hash>.sfs`. Keep existing extensions and any `folio/data.ext4` file.
3. Eject the Kindle, unplug USB and open **KUAL → Folio → Check installation**. If it stops, read `extensions/folio/last-check.txt`. Checking does not switch kernels.
4. Choose **Try Folio (5 minutes)**. The first launch creates a 128 MiB writable image. Leave the Kindle undisturbed while it prepares storage. The previous e-ink image may remain visible during startup.
5. For later sessions choose **Start Folio (up to 2 hours)**. Save work before the limit. Select **Settings → Return to Kindle → Restart into Kindle** to end early. The loader also requests a return when the battery gauge reports 15% or less.

If the reader stops responding, give the watchdog time to recover. If necessary, use the normal Kindle power-button restart. Avoid forced resets while storage is being created. To uninstall, first return to Amazon software. Back up `folio/data.ext4` if you want your files and settings. Remove only `extensions/folio` and `folio` from the Kindle drive.

## Hardware verification

The five-minute session booted on an EY21, completed five display updates and returned to stock automatically. See [hardware results and limitations](HARDWARE.md) for the measured memory use, frequency and recovery checks.

## What runs

- The KUAL loader reads Papyrus VCOM from sysfs and selects matching WBF and WRF files using the stock panel ID on each launch. It checks the WBF CRC, matching headers and waveform offsets. Only the in-memory device tree receives those values. No calibration download, partition flashing or external computer is needed to start Folio.
- A Buildroot SquashFS base, writable ext4 overlay, BusyBox, 48 MiB LZ4 zram and a native Wayland compositor. The status bar, navigation, keyboard, Home, Settings, Reader and Packages are separate Rust programs. Foot provides a terminal. The offline package catalog includes nano, Lua and pv.
- The compositor compares grayscale frames and schedules local e-paper updates. Apps can use the [optional Wayland protocol](tablet/protocol/folio-eink-v1.xml) for reading and typing hints. See [refresh policy](tablet/refresh.md) and [Rust toolkit research](tablet/toolkits.md).
- This build disables Wi-Fi hardware and USB maintenance access. Sleep and screensaver controls do not imply full suspend or stock battery life. The test session writes counters to `folio/last-test.txt` on normal exit. It records no keystrokes, screenshots or waveform bytes.

Folio's original software is [MIT licensed](LICENSE). Linux, the handoff components, Buildroot packages, dependencies and fonts retain their respective licenses.
