"""Build a drop-in KUAL archive from an explicit list of public files."""

import argparse
import gzip
import hashlib
import json
import struct
import zipfile
from pathlib import Path
from xml.etree import ElementTree

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent


def require(ok: bool, why: str) -> None:
    if not ok:
        raise ValueError(why)


def validate_kernel(payload: bytes) -> None:
    magic, start, end = struct.unpack_from("<III", payload, 36)
    require(magic == 0x016F2818 and start < end, "invalid zImage")
    require(len(payload) < 8 << 20, "handoff size limit")
    dtb = payload[end - start :]
    require(((end - start) % (1 << 20)) + len(dtb) <= 2 << 20, "early DTB map overflow")
    require(struct.unpack_from(">II", dtb) == (0xD00DFEED, len(dtb)), "bad DTB")
    for key, marker in (
        (b"amazon,vcom-microvolt", 0xF013CA1B),
        (b"folio,session-seconds", 0xF013AD1E),
        (b"amazon,local-waveform", 0xF013AB1E),
    ):
        tag = struct.pack(">I", marker)
        require(key + b"\0" in dtb and dtb.count(tag) == 1, "missing or filled slot")
        offset = dtb.index(tag)
        require(offset % 4 == 0, "unaligned slot")
    require(
        dtb[offset + 4 : offset + 4 + (1536 << 10)] == bytes(1536 << 10),
        "nonblank waveform",
    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("image", type=Path)
    parser.add_argument("zipfile", type=Path)
    args = parser.parse_args()
    image = args.image
    validate_kernel((image / "bringup.payload").read_bytes())
    menu = json.loads((HERE / "menu.json").read_text())["items"][0]["items"]
    require(
        [entry["params"] for entry in menu]
        == ["start", "check", "autoboot-on", "autoboot-off"],
        "menu",
    )
    require(all(e["action"] == "./folio-loader" for e in menu), "action")
    require(
        ElementTree.parse(HERE / "config.xml").findtext("menus/menu") == "menu.json",
        "XML",
    )
    system = image / "system.sfs"
    require(system.stat().st_size < 512_000_000, "base size limit")
    base = hashlib.sha256(system.read_bytes()).hexdigest()
    seed = image / "data.ext4.gz"
    with gzip.open(seed) as src:
        state = src.read((128 << 20) + 1)
    require(
        len(state) == 128 << 20 and state[1080:1082] == b"\x53\xef", "bad ext4 seed"
    )
    checksum = hashlib.sha256(state).hexdigest()
    require(
        checksum == (image / "state.sha256").read_text().split()[0], "state checksum"
    )
    del state
    loader = (image / "folio-loader").read_bytes()
    files = {
        "config.xml": HERE / "config.xml",
        "menu.json": HERE / "menu.json",
        "folio-loader": image / "folio-loader",
        "bin/kernel": image / "bringup.payload",
        "bin/pw1-chain.ko": image / "pw1-chain.ko",
        "bin/chain-client": image / "chain-client",
        "bin/data.ext4.gz": seed,
        "LICENSE.txt": ROOT / "LICENSE",
        "COPYING.txt": ROOT / "chainload/COPYING",
        "LICENSES.txt": image / "LICENSES.txt",
        "NOTICE.txt": ROOT / "THIRD_PARTY.md",
    }
    for value in [base, checksum] + [
        hashlib.sha256(path.read_bytes()).hexdigest()
        for name, path in files.items()
        if name.startswith("bin/")
    ]:
        require(value.encode() in loader, "loader does not match release")
    args.zipfile.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(
        args.zipfile, "w", zipfile.ZIP_DEFLATED, compresslevel=6
    ) as out:
        for name, path in files.items():
            info = zipfile.ZipInfo("extensions/folio/" + name)
            info.create_system = 3
            mode = 0o755 if name in {"folio-loader", "bin/chain-client"} else 0o644
            info.external_attr = (0o100000 | mode) << 16
            out.writestr(info, path.read_bytes(), zipfile.ZIP_DEFLATED)
        out.writestr(f"folio/{base}.sfs", system.read_bytes(), zipfile.ZIP_STORED)
    with zipfile.ZipFile(args.zipfile) as archive:
        require(archive.testzip() is None, "ZIP CRC")
    print(hashlib.sha256(args.zipfile.read_bytes()).hexdigest(), args.zipfile.name)


if __name__ == "__main__":
    main()
