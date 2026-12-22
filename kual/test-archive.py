"""Exercise the host build of the loader against a synthetic, isolated stock tree."""

import argparse
import hashlib
import shutil
import struct
import subprocess
import tempfile
import zipfile
import zlib
from gzip import open as gzip_open
from pathlib import Path


def test(archive: Path, root: Path, loader: Path) -> None:
    def file(name: str, content: bytes) -> Path:
        path = root / name
        path.parent.mkdir(exist_ok=True, parents=True)
        path.write_bytes(content)
        return path

    def run(action: str, message: str, success: bool = False) -> None:
        proc = subprocess.run(
            [
                "podman",
                "unshare",
                "chroot",
                str(root),
                "/mnt/us/extensions/folio/folio-loader",
                action,
            ],
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            timeout=60,
            check=False,
        )
        if (proc.returncode == 0) != success or message not in proc.stdout:
            raise RuntimeError(proc.stdout)
        print("PASS", message)

    # Unprivileged namespace. No device, module insertion, reboot or service
    # management helpers are present. The boot path must stop before staging.

    with zipfile.ZipFile(archive) as z:
        z.extractall(root / "mnt/us")
    # Copy only the native loader's (and stub shell's) runtime libraries into the test tree.
    def install_binary(src: Path, dest_rel: str) -> None:
        ldd = subprocess.run(
            ["ldd", str(src)],
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            check=False,
        )
        for line in ldd.stdout.splitlines():
            library = line.split("=>")[-1].strip().split()[0]
            if library.startswith("/"):
                dest = root / library.lstrip("/")
                dest.parent.mkdir(parents=True, exist_ok=True)
                if not dest.exists():
                    shutil.copy2(library, dest)
        target = root / dest_rel
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(src, target)

    install_binary(loader, "mnt/us/extensions/folio/folio-loader")
    install_binary(Path("/bin/sh"), "bin/sh")
    (root / "tmp").mkdir(parents=True, exist_ok=True)
    (root / "etc/upstart").mkdir(parents=True, exist_ok=True)
    sys_log = root / "tmp/sys.log"
    for rel, label in (("usr/sbin/mntroot", "mntroot"), ("sbin/initctl", "initctl")):
        stub = file(rel, f"#!/bin/sh\necho \"{label} $*\" >> /tmp/sys.log\n".encode())
        stub.chmod(0o755)
    (root / "dev/shm").mkdir(parents=True)
    file("proc/board_id", b"00A16")
    file("proc/cpuinfo", b"Hardware : Amazon.com MX50 YOSHIME Board\n")
    file("proc/sys/kernel/osrelease", b"2.6.31-rt11-lab126")
    file("etc/prettyversion.txt", b"Kindle 5.6.1.1 (test)")
    file(
        "proc/mounts",
        b"tmpfs /dev/shm tmpfs rw\nfsp /mnt/us fuse.fsp rw\n/dev/root / ext3 ro\n",
    )
    file("sys/block/mmcblk0/size", b"3842048")
    file("sys/block/mmcblk0/mmcblk0p4/start", b"1044480")
    file("sys/block/mmcblk0/mmcblk0p4/size", b"2797568")
    file("proc/modules", b"g_file_storage 0\narcotg_udc_yoshime 0\n")
    file("proc/kallsyms", b"c0010000 T kallsyms_lookup_name\n")
    batt = file(
        "sys/devices/system/yoshi_battery/yoshi_battery0/battery_capacity", b"19%"
    )
    run("check", "charge to at least 20%")
    batt.write_bytes(b"20%")
    mv = file("sys/bus/i2c/devices/1-0068/papyrus_vcom_voltage", b"0")
    run("check", "check panel calibration")
    mv.write_bytes(b"1600")
    file("var/local/eink/panel/panel_id", b"aa_bb")
    wbf = bytearray(80)
    wbf[4:8] = struct.pack("<I", 80)
    wbf[16], wbf[37], wbf[38], wbf[49] = 18, 7, 1, 25
    wbf[:4] = struct.pack("<I", zlib.crc32(wbf))
    file("var/local/eink/waveforms/aa_bb.wbf", wbf)
    file(
        "var/local/eink/waveforms/aa_bb.wrf",
        wbf[:51] + struct.pack("<12Q", *([64] * 8), 80, 88, 0, 0),
    )
    run("check", "Folio ready", True)
    state = root / "mnt/us/folio/data.ext4"
    if state.exists():
        raise RuntimeError("check created state")
    bdata = root / "mnt/us/folio/firmware/bdata.bin"
    if bdata.exists():
        raise RuntimeError("unexpected radio calibration without stock files")
    run("test-boot", "preparing storage")
    with (
        gzip_open(root / "mnt/us/extensions/folio/bin/data.ext4.gz") as expected,
        state.open("rb") as created,
    ):
        if (
            hashlib.file_digest(expected, "sha256").digest()
            != hashlib.file_digest(created, "sha256").digest()
        ):
            raise RuntimeError("seed mismatch")
    print("PASS new state matches seed")
    file(
        "opt/ar6k/target/AR6003/hw2.1.1/bin/yoshime3/celeste/wfo/AR6003_wfo_calfile.bin",
        bytes([0x33]) * 1792,
    )
    file("proc/mac_addr", b"021122334455\n")
    run("boot", "Folio stopped")
    staged = bdata.read_bytes()
    if len(staged) != 1792 or staged[0x16:0x1C] != bytes.fromhex("021122334455"):
        raise RuntimeError("radio calibration MAC mismatch")
    checksum = 0xFFFF
    for (word,) in struct.iter_unpack("<H", staged[:1024]):
        checksum ^= word
    if checksum != 0:
        raise RuntimeError("radio calibration checksum mismatch")
    print("PASS untimed boot and optional radio calibration staged")

    # Autoboot enable/disable round trip (with stale skip flag cleanup).
    enabled_flag = root / "mnt/us/folio/autoboot.enabled"
    skip_flag = root / "mnt/us/folio/autoboot.skip"
    upstart_job = root / "etc/upstart/folio-autoboot.conf"
    skip_flag.write_bytes(b"skip\n")
    run(
        "autoboot-on",
        "Folio boot enabled (delete folio/autoboot.enabled over USB to cancel)",
        True,
    )
    if enabled_flag.read_bytes() != b"enabled\n":
        raise RuntimeError("autoboot.enabled mismatch")
    if skip_flag.exists():
        raise RuntimeError("stale autoboot.skip not removed")
    job_text = upstart_job.read_text()
    if (
        "\r" in job_text
        or (upstart_job.stat().st_mode & 0o777) != 0o644
        or "exec /mnt/us/extensions/folio/folio-loader boot >/dev/null 2>&1"
        not in job_text
    ):
        raise RuntimeError("unexpected folio-autoboot.conf")
    if sys_log.read_text().splitlines() != [
        "mntroot rw",
        "initctl reload-configuration",
        "mntroot ro",
    ]:
        raise RuntimeError(f"unexpected autoboot-on sys calls: {sys_log.read_text()}")
    print("PASS autoboot-on")

    sys_log.unlink()
    skip_flag.write_bytes(b"skip\n")
    run("autoboot-off", "Folio boot disabled - Kindle will boot stock", True)
    if enabled_flag.exists() or skip_flag.exists() or upstart_job.exists():
        raise RuntimeError("autoboot-off left files behind")
    if sys_log.read_text().splitlines() != [
        "mntroot rw",
        "initctl reload-configuration",
        "mntroot ro",
    ]:
        raise RuntimeError(f"unexpected autoboot-off sys calls: {sys_log.read_text()}")
    sys_log.unlink()
    run("autoboot-off", "Folio boot disabled - Kindle will boot stock", True)
    if sys_log.exists():
        raise RuntimeError("idempotent autoboot-off remounted root")
    print("PASS autoboot-off")

    # Allow boot/check without stock USB gadget modules loaded (e.g. USBNet or no USB).
    file("proc/modules", b"g_ether 0\narcotg_udc_yoshime 0\n")
    run("check", "Folio ready", True)
    file("proc/modules", b"")
    run("check", "Folio ready", True)
    file("proc/modules", b"g_file_storage 0\narcotg_udc_yoshime 0\n")

    state.write_bytes(b"protect me" * 200)
    run("check", "unexpected existing data.ext4")
    if state.read_bytes() != b"protect me" * 200:
        raise RuntimeError("existing data changed")
    (root / "mnt/us/extensions/folio/bin/kernel").write_bytes(b"corrupt")
    run("check", "damaged kernel")
    run("autoboot-on", "damaged kernel")
    if enabled_flag.exists() or upstart_job.exists() or sys_log.exists():
        raise RuntimeError("autoboot-on modified system despite failed check")
    batt.write_bytes(b"5%")
    run("autoboot-off", "Folio boot disabled - Kindle will boot stock", True)
    print("PASS autoboot safety checks")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("loader", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        test(args.archive, Path(tmp), args.loader)
