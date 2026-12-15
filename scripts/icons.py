#!/usr/bin/env python3
"""Render every application icon from the two masters in assets/icon/.

gogosql.svg is drawn for sizes above SMALL_MAX; gogosql-small.svg, the same bird larger and
thicker on a tile without margin, for SMALL_MAX and below. macOS icons get the margin its Dock
expects around the tile.

Uses rsvg-convert, magick or inkscape (first one found), else a headless Chromium-based browser
(chromium, google-chrome, chrome or msedge on the path, or the standard Windows and macOS install
locations), and Pillow.
Run: python scripts/icons.py
"""
import shutil
import subprocess
import sys
import tempfile
from os import environ
from pathlib import Path

from PIL import Image

ROOT = Path(__file__).resolve().parent.parent
MASTER = ROOT / "assets" / "icon" / "gogosql.svg"
SMALL_MASTER = ROOT / "assets" / "icon" / "gogosql-small.svg"
SMALL_MAX = 32
# The share of a macOS icon its tile takes (824 of 1024 px in Apple's grid), and the share the
# tile takes in each master.
MACOS_TILE = 824 / 1024
TILE, SMALL_TILE = 960 / 1024, 1.0
LINUX_SIZES = (16, 22, 24, 32, 48, 64, 128, 256, 512)
ICO_SIZES = (16, 24, 32, 48, 64, 128, 256)
ICNS_SIZES = (16, 32, 64, 128, 256, 512, 1024)
UI = ROOT / "crates" / "gogosql-ui" / "assets"

# Every PNG derived from the master, by size.
PNGS = {
    ROOT / "assets" / "icon" / "gogosql-1024.png": 1024,
    UI / "gogosql-256.png": 256,
    **{ROOT / "installer" / "linux" / "icons" / f"{s}.png": s for s in LINUX_SIZES},
}
# Drawn by the application at SMALL_MAX points or less, on screens scaled up to 4x: the small
# master at more pixels than its size on screen.
SMALL_PNGS = {UI / "gogosql-small-96.png": 96}
ICNS = ROOT / "assets" / "icon" / "gogosql.icns"
ICO = UI / "gogosql.ico"


# Standard install locations of Chromium-based browsers, for systems that keep them off PATH.
BROWSER_PATHS = [
    Path(environ.get(var, "")) / rel
    for var in ("PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA")
    for rel in ("Google/Chrome/Application/chrome.exe", "Microsoft/Edge/Application/msedge.exe")
    if environ.get(var)
] + [Path("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
     Path("/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge")]


def browser():
    """A headless-capable Chromium-based browser, or None."""
    for name in ("chromium", "chromium-browser", "google-chrome", "chrome", "msedge"):
        if tool := shutil.which(name):
            return tool
    return next((str(p) for p in BROWSER_PATHS if p.is_file()), None)


def render_command(svg, png, size):
    """The renderer command line for the first tool found."""
    if tool := shutil.which("rsvg-convert"):
        return [tool, "-w", str(size), "-h", str(size), "-o", str(png), str(svg)]
    if tool := shutil.which("magick"):
        return [tool, "-background", "none", "-density", "384", str(svg),
                "-resize", f"{size}x{size}", str(png)]
    if tool := shutil.which("inkscape"):
        return [tool, str(svg), "--export-type=png", f"--export-filename={png}",
                "-w", str(size), "-h", str(size)]
    if tool := browser():
        # The browser screenshots a page holding only the SVG, on a transparent background.
        page = Path(png).with_suffix(".html")
        page.write_text(
            "<!DOCTYPE html><html><body style='margin:0;background:transparent'>"
            f"<img src='{Path(svg).resolve().as_uri()}' width='{size}' height='{size}'"
            " style='display:block'></body></html>", encoding="utf-8")
        return [tool, "--headless", "--disable-gpu", "--hide-scrollbars",
                "--allow-file-access-from-files", "--force-device-scale-factor=1",
                "--default-background-color=00000000", f"--window-size={size},{size}",
                f"--user-data-dir={Path(png).parent / 'browser-profile'}",
                f"--screenshot={Path(png).resolve()}", page.resolve().as_uri()]
    sys.exit("icons.py: no SVG renderer found; install rsvg-convert (librsvg), "
             "ImageMagick (magick), Inkscape, or a Chromium-based browser.")


def render(svg, tmp):
    png = Path(tmp) / (svg.stem + ".png")
    done = subprocess.run(render_command(svg, png, 1024), capture_output=True, text=True)
    if done.returncode or not png.is_file():
        sys.exit(f"icons.py: rendering {svg.name} failed:\n{done.stderr}")
    return Image.open(png).convert("RGBA")


def macos(icon, tile, size):
    """`icon`, whose tile takes the share `tile` of it, at `size` px with macOS's margin."""
    inner = round(size * MACOS_TILE / tile)
    canvas = Image.new("RGBA", (size, size))
    canvas.paste(icon.resize((inner, inner), Image.LANCZOS), ((size - inner) // 2,) * 2)
    return canvas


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
    for path, size in SMALL_PNGS.items():
        small.resize((size, size), Image.LANCZOS).save(path, optimize=True)
        print(path.relative_to(ROOT))
    frames = [macos(small, SMALL_TILE, s) if s <= SMALL_MAX else macos(big, TILE, s)
              for s in ICNS_SIZES]
    frames[-1].save(ICNS, append_images=frames[:-1])
    print(ICNS.relative_to(ROOT))
    frames = [at(s) for s in ICO_SIZES]
    frames[-1].save(ICO, sizes=[(s, s) for s in ICO_SIZES], append_images=frames[:-1])
    print(ICO.relative_to(ROOT))


if __name__ == "__main__":
    main()
