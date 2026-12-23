"""Renders assets/disk-icon.svg into src-tauri/icons/disk (the .d64 / .d71 / .d81 file icon).

Needs only the Tauri CLI (npm ci). Run it after changing the SVG.
"""
import pathlib
import shutil
import subprocess
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
OUT = ROOT / "src-tauri" / "icons" / "disk"
FILES = {
    "icon.ico": "cbm-disk.ico",
    "icon.icns": "cbm-disk.icns",
    "32x32.png": "32.png",
    "64x64.png": "64.png",
    "128x128.png": "128.png",
    "128x128@2x.png": "256.png",
}

OUT.mkdir(parents=True, exist_ok=True)
with tempfile.TemporaryDirectory() as tmp:
    subprocess.run(
        [shutil.which("node"), str(ROOT / "node_modules" / "@tauri-apps" / "cli" / "tauri.js"),
         "icon", str(ROOT / "assets" / "disk-icon.svg"), "-o", tmp],
        cwd=ROOT, check=True, stdout=subprocess.DEVNULL)
    for src, dst in FILES.items():
        shutil.copyfile(pathlib.Path(tmp) / src, OUT / dst)
        print(OUT / dst)
