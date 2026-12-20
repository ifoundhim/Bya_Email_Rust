#!/usr/bin/env python3
"""Generate Bya Mail icon assets from the vector-branded 1024 px master.

Master artwork: packaging/brand/bya-mail-1024.png (rendered from
packaging/brand/bya-mail.svg). The master is a transparent 1024x1024 RGBA
image containing the rounded-square app icon.

Emits:
  crates/bya-gui/assets/{icon.png,icon-small.png,icon.icns,icon.ico}
  packaging/linux/com.byamail.ByaMail.png
  docs/assets/{icon-256.png,favicon.png}

Usage: generate-icons.py [master.png]
Requires: Pillow and macOS `iconutil` (for the .icns).
"""
import subprocess
import sys
import tempfile
from pathlib import Path

from PIL import Image

REPO = Path(__file__).resolve().parents[2]
OUT = REPO / "crates/bya-gui/assets"
DEFAULT_MASTER = REPO / "packaging/brand/bya-mail-1024.png"


def main() -> None:
    master_path = Path(sys.argv[1]) if len(sys.argv) > 1 else DEFAULT_MASTER
    master = Image.open(master_path).convert("RGBA")
    if master.size != (1024, 1024):
        master = master.resize((1024, 1024), Image.LANCZOS)

    OUT.mkdir(parents=True, exist_ok=True)
    master.save(OUT / "icon.png", optimize=True)
    # In-app display icon (128 px); the GUI embeds this, not the master.
    master.resize((128, 128), Image.LANCZOS).save(OUT / "icon-small.png", optimize=True)

    iconset = {
        "icon_16x16.png": 16,
        "icon_16x16@2x.png": 32,
        "icon_32x32.png": 32,
        "icon_32x32@2x.png": 64,
        "icon_128x128.png": 128,
        "icon_128x128@2x.png": 256,
        "icon_256x256.png": 256,
        "icon_256x256@2x.png": 512,
        "icon_512x512.png": 512,
        "icon_512x512@2x.png": 1024,
    }
    with tempfile.TemporaryDirectory() as tmp:
        iconset_dir = Path(tmp) / "Bya Mail.iconset"
        iconset_dir.mkdir()
        for name, size in iconset.items():
            master.resize((size, size), Image.LANCZOS).save(iconset_dir / name)
        subprocess.run(
            ["iconutil", "-c", "icns", str(iconset_dir), "-o", str(OUT / "icon.icns")],
            check=True,
        )

    master.save(
        OUT / "icon.ico",
        format="ICO",
        sizes=[(16, 16), (20, 20), (24, 24), (32, 32), (40, 40), (48, 48), (64, 64), (128, 128), (256, 256)],
    )

    # Linux desktop icon
    master.resize((512, 512), Image.LANCZOS).save(
        REPO / "packaging/linux/com.byamail.ByaMail.png", optimize=True
    )

    # Website / README assets
    docs = REPO / "docs/assets"
    docs.mkdir(parents=True, exist_ok=True)
    master.resize((256, 256), Image.LANCZOS).save(docs / "icon-256.png", optimize=True)
    master.resize((64, 64), Image.LANCZOS).save(docs / "favicon.png", optimize=True)

    print(f"wrote icons from {master_path}")


if __name__ == "__main__":
    main()
