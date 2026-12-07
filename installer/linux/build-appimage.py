#!/usr/bin/env python3
"""Builds GoGoSql-<version>-<arch>.AppImage (x86_64 or aarch64, the machine's own) from a release
executable and libduckdb.so.

Usage: installer/linux/build-appimage.py <version> <gogosql binary> <libduckdb.so> <output dir>

The executable must carry the rpath $ORIGIN/../lib (the release build sets it). An AppImage is a
Linux package, so this runs on Linux; elsewhere it stops with a message saying so.
"""
from __future__ import annotations

import os
import platform
import shutil
import subprocess
import sys
import tempfile
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
LINUX_DIR = ROOT / "installer" / "linux"
APP_ID = "com.meserico.gogosql"
TOOL_URL = (
    "https://github.com/AppImage/appimagetool/releases/download/continuous/"
    "appimagetool-{arch}.AppImage"
)

# How `ldconfig -p` names each architecture, to pick the right copy of a shared library.
LDCONFIG_ARCH = {"x86_64": "x86-64", "aarch64": "AArch64"}

# unixODBC is not installed everywhere: ship it, so the app starts without it.
BUNDLED_LIBRARIES = ("libodbc.so.2", "libltdl.so.7")

# The launcher inside the AppImage: it runs on the user's Linux, so it stays a POSIX shell script.
APP_RUN = """#!/bin/sh
here="$(dirname "$(readlink -f "$0")")"
export LD_LIBRARY_PATH="$here/usr/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
exec "$here/usr/bin/gogosql" "$@"
"""


def fail(message: str) -> None:
    print(f"build-appimage: {message}", file=sys.stderr)
    sys.exit(1)


def install(source: Path, target: Path, mode: int) -> None:
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, target)
    target.chmod(mode)


def system_library(name: str, ld_arch: str) -> Path | None:
    """The real file of a shared library of this architecture, as the loader cache knows it."""
    try:
        listing = subprocess.run(
            ["ldconfig", "-p"], capture_output=True, text=True, check=True
        ).stdout
    except (OSError, subprocess.CalledProcessError):
        return None
    for line in listing.splitlines():
        fields = line.split()
        if fields and fields[0] == name and ld_arch in line:
            return Path(fields[-1]).resolve()
    return None


def build(version: str, binary: Path, duckdb: Path, out: Path) -> Path:
    arch = platform.machine()
    ld_arch = LDCONFIG_ARCH.get(arch)
    if ld_arch is None:
        fail(f"unsupported architecture: {arch}")
    with tempfile.TemporaryDirectory() as work:
        app = Path(work) / "AppDir"
        install(binary, app / "usr" / "bin" / "gogosql", 0o755)
        install(duckdb, app / "usr" / "lib" / "libduckdb.so", 0o644)
        for name in BUNDLED_LIBRARIES:
            found = system_library(name, ld_arch)
            if found:
                install(found, app / "usr" / "lib" / name, 0o644)
        # Named after the app id, which is also the window's on Wayland: the desktop links the
        # running window to this entry, and so to its icon.
        desktop = LINUX_DIR / f"{APP_ID}.desktop"
        share = app / "usr" / "share"
        install(desktop, share / "applications" / desktop.name, 0o644)
        metainfo = LINUX_DIR / f"{APP_ID}.metainfo.xml"
        install(metainfo, share / "metainfo" / metainfo.name, 0o644)
        # The icon in every size the desktop asks for, so it stays sharp in menus and docks.
        for icon in sorted((LINUX_DIR / "icons").glob("*.png")):
            size = icon.stem
            hicolor = app / "usr" / "share" / "icons" / "hicolor" / f"{size}x{size}" / "apps"
            install(icon, hicolor / "gogosql.png", 0o644)
        install(desktop, app / desktop.name, 0o644)
        install(LINUX_DIR / "icons" / "256.png", app / "gogosql.png", 0o644)
        install(LINUX_DIR / "icons" / "256.png", app / ".DirIcon", 0o644)
        app_run = app / "AppRun"
        app_run.write_text(APP_RUN, encoding="utf-8", newline="\n")
        app_run.chmod(0o755)

        tool = Path(work) / "appimagetool"
        urllib.request.urlretrieve(TOOL_URL.format(arch=arch), tool)
        tool.chmod(0o755)
        out.mkdir(parents=True, exist_ok=True)
        image = out / f"GoGoSql-{version}-{arch}.AppImage"
        env = {**os.environ, "ARCH": arch, "APPIMAGE_EXTRACT_AND_RUN": "1"}
        subprocess.run([str(tool), "--no-appstream", str(app), str(image)], env=env, check=True)
    return image


def main(arguments: list[str]) -> None:
    if len(arguments) != 4:
        fail("usage: build-appimage.py <version> <gogosql binary> <libduckdb.so> <output dir>")
    if sys.platform != "linux":
        fail("an AppImage is built on Linux (or by the release workflow)")
    version, binary, duckdb, out = arguments
    print(build(version, Path(binary), Path(duckdb), Path(out)))


if __name__ == "__main__":
    main(sys.argv[1:])
