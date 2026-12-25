"""Renders the disk image file icons into src-tauri/icons/disk: assets/disk-icon.svg
(.d64 / .d71 / .d81) and assets/amiga-disk-icon.svg (.adf).

Needs only the Tauri CLI (npm ci). Run it after changing an SVG.
"""
import pathlib
import shutil
import subprocess
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
OUT = ROOT / "src-tauri" / "icons" / "disk"
# the SVG: (name of the .ico / .icns, prefix of the .png files)
ICONS = {
    "disk-icon.svg": ("cbm-disk", ""),
    "amiga-disk-icon.svg": ("amiga-disk", "amiga-"),
}

OUT.mkdir(parents=True, exist_ok=True)
for svg, (name, prefix) in ICONS.items():
    files = {
        "icon.ico": f"{name}.ico",
        "icon.icns": f"{name}.icns",
        "32x32.png": f"{prefix}32.png",
        "64x64.png": f"{prefix}64.png",
        "128x128.png": f"{prefix}128.png",
        "128x128@2x.png": f"{prefix}256.png",
    }
    with tempfile.TemporaryDirectory() as tmp:
        subprocess.run(
            [shutil.which("node"), str(ROOT / "node_modules" / "@tauri-apps" / "cli" / "tauri.js"),
             "icon", str(ROOT / "assets" / svg), "-o", tmp],
            cwd=ROOT, check=True, stdout=subprocess.DEVNULL)
        for src, dst in files.items():
            shutil.copyfile(pathlib.Path(tmp) / src, OUT / dst)
            print(OUT / dst)
