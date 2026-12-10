#!/usr/bin/env python3
"""Render every application icon from the two masters in assets/icon/.

gogosql.svg is drawn for sizes above SMALL_MAX; gogosql-small.svg, simplified with bolder
strokes, for SMALL_MAX and below.

Uses rsvg-convert, magick or inkscape (first one found) and Pillow.
Run: python scripts/icons.py
"""
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

from PIL import Image

ROOT = Path(__file__).resolve().parent.parent
MASTER = ROOT / "assets" / "icon" / "gogosql.svg"
SMALL_MASTER = ROOT / "assets" / "icon" / "gogosql-small.svg"
SMALL_MAX = 32
LINUX_SIZES = (16, 22, 24, 32, 48, 64, 128, 256, 512)
ICO_SIZES = (16, 24, 32, 48, 64, 128, 256)
ICNS_SIZES = (16, 32, 64, 128, 256, 512, 1024)
UI = ROOT / "crates" / "gogosql-ui" / "assets"

# Every PNG derived from the master, by size.
PNGS = {
    ROOT / "assets" / "icon" / "gogosql-1024.png": 1024,
    UI / "gogosql-256.png": 256,
    UI / "gogosql-64.png": 64,
    **{ROOT / "installer" / "linux" / "icons" / f"{s}.png": s for s in LINUX_SIZES},
}
ICNS = ROOT / "assets" / "icon" / "gogosql.icns"
ICO = UI / "gogosql.ico"


def render_command(svg, png, size):
    """The renderer command line for the first tool on PATH."""
    if tool := shutil.which("rsvg-convert"):
        return [tool, "-w", str(size), "-h", str(size), "-o", str(png), str(svg)]
    if tool := shutil.which("magick"):
        return [tool, "-background", "none", "-density", "384", str(svg),
                "-resize", f"{size}x{size}", str(png)]
    if tool := shutil.which("inkscape"):
        return [tool, str(svg), "--export-type=png", f"--export-filename={png}",
                "-w", str(size), "-h", str(size)]
    sys.exit("icons.py: no SVG renderer found; install rsvg-convert (librsvg), "
             "ImageMagick (magick) or Inkscape.")


def render(svg, tmp):
    png = Path(tmp) / (svg.stem + ".png")
    subprocess.run(render_command(svg, png, 1024), check=True)
    return Image.open(png).convert("RGBA")


def main():
    with tempfile.TemporaryDirectory() as tmp:
        big, small = render(MASTER, tmp), render(SMALL_MASTER, tmp)

    def at(size):
        """The icon at `size` px, from the master drawn for that size."""
        return (small if size <= SMALL_MAX else big).resize((size, size), Image.LANCZOS)

    for path, size in PNGS.items():
        path.parent.mkdir(parents=True, exist_ok=True)
        at(size).save(path, optimize=True)
        print(path.relative_to(ROOT))
    frames = [at(s) for s in ICNS_SIZES]
    frames[-1].save(ICNS, append_images=frames[:-1])
    print(ICNS.relative_to(ROOT))
    frames = [at(s) for s in ICO_SIZES]
    frames[-1].save(ICO, sizes=[(s, s) for s in ICO_SIZES], append_images=frames[:-1])
    print(ICO.relative_to(ROOT))


if __name__ == "__main__":
    main()
