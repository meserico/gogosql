#!/usr/bin/env python3
"""Builds GoGoSql-<version>-<arch>.AppImage (x86_64 or aarch64, the machine's own) from a release
executable and libduckdb.so.

Usage: installer/linux/build-appimage.py <version> <gogosql binary> <libduckdb.so> <output dir>

The executable must carry the rpath $ORIGIN/../lib (the release build sets it). An AppImage is a
Linux package, so this runs on Linux; elsewhere it stops with a message saying so.

Before packing, the desktop file and the AppStream metainfo are checked with
`desktop-file-validate` and `appstreamcli validate` (desktop-file-utils and appstream packages);
a file that fails stops the build. The image carries AppImage update information pointing at the
GitHub releases, and `zsyncmake` (zsync package) writes `<image>.zsync` next to it, which the
release publishes for AppImage update tools.
"""
from __future__ import annotations

import hashlib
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
# A tagged appimagetool release, checked against its SHA-256 before it runs. To move to a newer
# one, take the digests from `gh api repos/AppImage/appimagetool/releases/tags/<tag>`.
TOOL_VERSION = "1.9.1"
TOOL_URL = (
    "https://github.com/AppImage/appimagetool/releases/download/{version}/"
    "appimagetool-{arch}.AppImage"
)
TOOL_SHA256 = {
    "x86_64": "ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0",
    "aarch64": "f0837e7448a0c1e4e650a93bb3e85802546e60654ef287576f46c71c126a9158",
}

# How `ldconfig -p` names each architecture, to pick the right copy of a shared library.
# AppImage update information (AppImage specification, "gh-releases-zsync" transport): the newest
# non-pre-release of meserico/gogosql, the .zsync asset of this architecture. The pattern must
# match the asset names the release publishes (GoGoSql-<version>-<arch>.AppImage.zsync).
UPDATE_INFORMATION = "gh-releases-zsync|meserico|gogosql|latest|GoGoSql-*-{arch}.AppImage.zsync"

# The tools the build needs besides appimagetool, and the package that holds each.
REQUIRED_TOOLS = {
    "desktop-file-validate": "desktop-file-utils",
    "appstreamcli": "appstream",
    "zsyncmake": "zsync",
}

LDCONFIG_ARCH = {"x86_64": "x86-64", "aarch64": "AArch64"}

# Libraries the AppImage ships (soname -> package that provides it), with every dependency of
# theirs that is not in EXCLUDED. The executable links unixODBC and OpenSSL 3, which many systems
# lack; winit and egui load the X11, xkbcommon and Wayland client libraries with dlopen at run
# time, so no linker sees them and a system without them (the AppImage catalog's test machine has
# no libxkbcommon-x11) stops the app at start. The executable's rpath $ORIGIN/../lib also covers
# its dlopen calls, so these are found in usr/lib.
BUNDLED_LIBRARIES = {
    "libodbc.so.2": "unixODBC (unixodbc-dev on Debian and Ubuntu, unixODBC-devel on Fedora)",
    "libltdl.so.7": "libltdl (libltdl7 on Debian and Ubuntu, libtool-ltdl on Fedora)",
    "libssl.so.3": "OpenSSL 3 (libssl3 on Debian and Ubuntu, openssl-libs on Fedora)",
    "libcrypto.so.3": "OpenSSL 3 (libssl3 on Debian and Ubuntu, openssl-libs on Fedora)",
    "libxkbcommon.so.0": "libxkbcommon (libxkbcommon0 on Debian and Ubuntu)",
    "libxkbcommon-x11.so.0": "libxkbcommon-x11 (libxkbcommon-x11-0 on Debian and Ubuntu)",
    "libXcursor.so.1": "libXcursor (libxcursor1 on Debian and Ubuntu)",
    "libXrandr.so.2": "libXrandr (libxrandr2 on Debian and Ubuntu)",
    "libXi.so.6": "libXi (libxi6 on Debian and Ubuntu)",
    "libXinerama.so.1": "libXinerama (libxinerama1 on Debian and Ubuntu)",
    "libwayland-cursor.so.0": "libwayland-cursor (libwayland-cursor0 on Debian and Ubuntu)",
    "libwayland-egl.so.1": "libwayland-egl (libwayland-egl1 on Debian and Ubuntu)",
}

# Never shipped, after the AppImage community's exclude list
# (github.com/AppImageCommunity/pkg2appimage/blob/master/excludelist): the C library and its
# loader, the graphics drivers and the libraries that must match the host's X server, audio and
# fonts. Every desktop system has them.
EXCLUDED = frozenset(
    """ld-linux.so.2 ld-linux-x86-64.so.2 ld-linux-aarch64.so.1 libanl.so.1 libBrokenLocale.so.1
    libcidn.so.1 libc.so.6 libdl.so.2 libm.so.6 libmvec.so.1 libnss_compat.so.2 libnss_dns.so.2
    libnss_files.so.2 libnss_hesiod.so.2 libnss_nisplus.so.2 libnss_nis.so.2 libpthread.so.0
    libresolv.so.2 librt.so.1 libthread_db.so.1 libutil.so.1 libstdc++.so.6 libGL.so.1 libEGL.so.1
    libGLdispatch.so.0 libGLX.so.0 libOpenGL.so.0 libdrm.so.2 libglapi.so.0 libgbm.so.1 libxcb.so.1
    libX11.so.6 libX11-xcb.so.1 libwayland-client.so.0 libasound.so.2 libfontconfig.so.1
    libfreetype.so.6 libharfbuzz.so.0 libcom_err.so.2 libexpat.so.1 libgcc_s.so.1
    libgpg-error.so.0 libICE.so.6 libSM.so.6 libusb-1.0.so.0 libuuid.so.1 libz.so.1 libjack.so.0
    libpipewire-0.3.so.0 libxcb-dri3.so.0 libxcb-dri2.so.0 libfribidi.so.0 libgmp.so.10""".split()
)

# The launcher inside the AppImage: it runs on the user's Linux, so it stays a POSIX shell script.
# It sets no LD_LIBRARY_PATH: the executable finds usr/lib through its rpath and the bundled
# libraries find each other through theirs ($ORIGIN, set by `bundle_library`), so the programs the
# app starts (psql, sqlcmd, a terminal) load the host's own libraries, not the bundled ones.
APP_RUN = """#!/bin/sh
here="$(dirname "$(readlink -f "$0")")"
exec "$here/usr/bin/gogosql" "$@"
"""


def fail(message: str) -> None:
    print(f"build-appimage: {message}", file=sys.stderr)
    sys.exit(1)


def install(source: Path, target: Path, mode: int) -> None:
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, target)
    target.chmod(mode)


def require_tools() -> None:
    """Stops, naming the packages to install, unless every tool the build runs is present."""
    missing = [package for tool, package in REQUIRED_TOOLS.items() if shutil.which(tool) is None]
    if missing:
        fail(f"missing tools: install {', '.join(missing)}")


def validate(desktop: Path, metainfo: Path) -> None:
    """Stops unless the desktop file and the metainfo pass the validators AppImage hubs run."""
    for command in (
        ["desktop-file-validate", str(desktop)],
        ["appstreamcli", "validate", "--no-net", str(metainfo)],
    ):
        if subprocess.run(command).returncode != 0:
            fail(f"{' '.join(command)} failed")


def patchelf() -> str:
    """The patchelf executable, or a stop with what to install."""
    tool = shutil.which("patchelf")
    if tool is None:
        fail("patchelf is not installed (apt install patchelf / dnf install patchelf)")
    return tool


def bundle_library(source: Path, target: Path, tool: str) -> None:
    """Copies a shared library into usr/lib with the rpath $ORIGIN, so its own dependencies
    (libodbc -> libltdl) resolve inside the folder without LD_LIBRARY_PATH."""
    install(source, target, 0o644)
    subprocess.run([tool, "--set-rpath", "$ORIGIN", str(target)], check=True)


def system_library(name: str, ld_arch: str) -> Path | None:
    """The real file of a shared library of this architecture, as the loader cache knows it."""
    ldconfig = shutil.which("ldconfig") or "/sbin/ldconfig"
    try:
        listing = subprocess.run(
            [ldconfig, "-p"], capture_output=True, text=True, check=True
        ).stdout
    except (OSError, subprocess.CalledProcessError):
        return None
    for line in listing.splitlines():
        fields = line.split()
        if fields and fields[0] == name and ld_arch in line:
            return Path(fields[-1]).resolve()
    return None


def dependencies(files: list[Path]) -> dict[str, Path]:
    """Every shared library the files need, directly or through each other (soname -> real
    file), as `ldd` resolves them on the build machine. Stops when one is missing."""
    found: dict[str, Path] = {}
    for file in files:
        listing = subprocess.run(
            ["ldd", str(file)], capture_output=True, text=True, check=True
        ).stdout
        for line in listing.splitlines():
            name, arrow, rest = line.strip().partition(" => ")
            if not arrow:
                continue
            if rest.startswith("not found"):
                if name != "libduckdb.so":
                    fail(f"{file.name} needs {name}, which is not installed")
                continue
            found.setdefault(name, Path(rest.split(" (")[0]).resolve())
    return found


def fetch_tool(arch: str, tool: Path) -> None:
    """Downloads the pinned appimagetool and stops unless its SHA-256 is the expected one."""
    url = TOOL_URL.format(version=TOOL_VERSION, arch=arch)
    digest = hashlib.sha256()
    with urllib.request.urlopen(url) as response, open(tool, "wb") as out:
        for block in iter(lambda: response.read(1 << 20), b""):
            digest.update(block)
            out.write(block)
    if digest.hexdigest() != TOOL_SHA256[arch]:
        fail(f"{url}: checksum {digest.hexdigest()} does not match {TOOL_SHA256[arch]}")
    tool.chmod(0o755)


def build(version: str, binary: Path, duckdb: Path, out: Path) -> Path:
    arch = platform.machine()
    ld_arch = LDCONFIG_ARCH.get(arch)
    if ld_arch is None:
        fail(f"unsupported architecture: {arch}")
    tool_patchelf = patchelf()
    require_tools()
    validate(LINUX_DIR / f"{APP_ID}.desktop", LINUX_DIR / f"{APP_ID}.metainfo.xml")
    with tempfile.TemporaryDirectory() as work:
        app = Path(work) / "AppDir"
        install(binary, app / "usr" / "bin" / "gogosql", 0o755)
        install(duckdb, app / "usr" / "lib" / "libduckdb.so", 0o644)
        roots = [binary, duckdb]
        for name, package in BUNDLED_LIBRARIES.items():
            found = system_library(name, ld_arch)
            if found is None:
                fail(f"{name} ({arch}) is not installed: install {package}")
            roots.append(found)
            bundle_library(found, app / "usr" / "lib" / name, tool_patchelf)
        for name, found in dependencies(roots).items():
            target = app / "usr" / "lib" / name
            if name not in EXCLUDED and name != "libduckdb.so" and not target.exists():
                bundle_library(found, target, tool_patchelf)
        # Named after the app id, which is also the window's on Wayland: the desktop links the
        # running window to this entry, and so to its icon.
        desktop = LINUX_DIR / f"{APP_ID}.desktop"
        share = app / "usr" / "share"
        install(desktop, share / "applications" / desktop.name, 0o644)
        metainfo = LINUX_DIR / f"{APP_ID}.metainfo.xml"
        # appimagetool and appdir-lint look for the AppStream file only under its older name.
        install(metainfo, share / "metainfo" / f"{APP_ID}.appdata.xml", 0o644)
        install(ROOT / "LICENSE", share / "doc" / "gogosql" / "LICENSE", 0o644)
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
        fetch_tool(arch, tool)
        out.mkdir(parents=True, exist_ok=True)
        image = out / f"GoGoSql-{version}-{arch}.AppImage"
        env = {**os.environ, "ARCH": arch, "APPIMAGE_EXTRACT_AND_RUN": "1"}
        update = UPDATE_INFORMATION.format(arch=arch)
        # appimagetool runs zsyncmake itself, in the current folder: run it in the output one.
        subprocess.run(
            [str(tool), "-u", update, str(app), str(image.resolve())],
            env=env,
            check=True,
            cwd=out,
        )
        if not Path(f"{image}.zsync").is_file():
            fail(f"{image}.zsync was not written")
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
