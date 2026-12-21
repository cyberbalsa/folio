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
    # Copy only the native loader's runtime libraries into the test tree.
    for line in subprocess.check_output(["ldd", str(loader)], text=True).splitlines():
        library = line.split("=>")[-1].strip().split()[0]
        if library.startswith("/"):
            dest = root / library.lstrip("/")
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(library, dest)
    shutil.copy2(loader, root / "mnt/us/extensions/folio/folio-loader")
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
        "sys/devices/system/yoshi_battery/yoshi_battery0/battery_capacity", b"49%"
    )
    run("check", "charge to at least 50%")
    batt.write_bytes(b"80%")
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
    state.write_bytes(b"protect me" * 200)
    run("check", "unexpected existing data.ext4")
    if state.read_bytes() != b"protect me" * 200:
        raise RuntimeError("existing data changed")
    (root / "mnt/us/extensions/folio/bin/kernel").write_bytes(b"corrupt")
    run("check", "damaged kernel")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("loader", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        test(args.archive, Path(tmp), args.loader)
