"""Collect the distributed package notices from the source release."""

import sys
import tarfile
from pathlib import Path

source = Path(sys.argv[1])
output = Path(sys.argv[2])
entries = {}
for archive in (
    "musl-1.2.6.tar.gz",
    "buildroot-packages.tar.gz",
    "rust-packages.tar.gz",
):
    with tarfile.open(source / archive, "r|gz") as packages:
        for item in packages:
            if not item.isfile():
                continue
            path = Path(item.name)
            parts = path.parts
            if item.name.startswith("legal-info/licenses/") or (
                (
                    len(parts) == 3
                    or item.name.startswith("folio-vendor/fltk-sys/")
                    or item.name.startswith("musl-")
                )
                and path.name.upper().startswith(
                    ("LICENSE", "COPYING", "COPYRIGHT", "NOTICE")
                )
                and item.size < 256_000
            ):
                entries[item.name] = packages.extractfile(item).read()
with output.open("wb") as stream:
    for name, data in sorted(entries.items()):
        stream.write(b"\n\n" + name.encode() + b"\n\n" + data)
print(f"{len(entries)} notices collected")
