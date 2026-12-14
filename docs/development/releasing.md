# Packaging and releases

The commands are listed in the [README](../../README.md#versions-packages-and-releases); this page has the details.

## Screenshots

The screenshots come from `scripts/screenshots.py` (also usable on its own; `--list` shows them):
it builds the app with the `demo` feature, opens a sample SQLite database and lets each scripted
scenario photograph its own window, in a throwaway profile. It needs a desktop session; on Linux
a virtual display works too (`DISPLAY=:99` with Xvfb running). A scenario connects and reads the catalogue in
the background; one that has not written its picture within 30 seconds prints why and exits with
a failure code, so the script never waits forever.

## Versions

`bump --push` (and the menu's **Release through the CI**) lists the changes to tracked files and
asks before committing them with the version (`bump` also adds the version to the AppStream
release list in `installer/linux/com.meserico.gogosql.metainfo.xml`); untracked files are never added. It refuses a
version whose tag already exists, since pushing an old tag again starts no release.

## Packages

Packaging downloads the prebuilt `libduckdb` matching `Cargo.lock` into `target/duckdb/` and, on
Linux, a pinned `appimagetool`; both are checked against the SHA-256 kept in the scripts
(`DuckDb.SHA256` in `gogosql-cmd.py`, `TOOL_SHA256` in `installer/linux/build-appimage.py`), so
updating the `duckdb` crate needs the new release's digests there. The AppImage ships the libraries
the app needs beyond the C library: unixODBC and OpenSSL 3 (linked), and the X11, xkbcommon and
Wayland client libraries winit and egui open with `dlopen` (`libxkbcommon`, `libxkbcommon-x11`,
`libXcursor`, `libXrandr`, `libXi`, `libXinerama`, `libwayland-cursor`, `libwayland-egl`), each with
the dependencies `ldd` finds for it, minus the AppImage community's exclude list (glibc and its
loader, GL/EGL and drivers, `libxcb`, `libX11`, `libwayland-client`, fontconfig, freetype,
`libstdc++`…, listed as `EXCLUDED` in `build-appimage.py`). All must be installed on the build
machine (the script names the missing package), and `patchelf` gives each the rpath `$ORIGIN`:
the AppImage sets no `LD_LIBRARY_PATH`, so the programs the app starts load the host's libraries.
It also needs `desktop-file-validate`, `appstreamcli` and `zsyncmake` (`desktop-file-utils`,
`appstream` and `zsync` packages): the script validates the desktop file and the AppStream
metainfo before packing and stops when either fails, embeds the update information
`gh-releases-zsync|meserico|gogosql|latest|GoGoSql-*-<arch>.AppImage.zsync` and writes
`GoGoSql-X-<arch>.AppImage.zsync` next to the AppImage (see [updates](../features/updates.md)). A pre-release version (`1.2.0-rc.1`) keeps its suffix in file names;
the Windows version resource and the macOS bundle version get `1.2.0`.

## Release workflow

Pushing a version tag (`v1.2.3`) starts the release workflow, which builds and publishes:

| System | Package |
|---|---|
| Windows x64 | Inno Setup installer |
| Linux x86_64 and aarch64 | AppImage, with its `.zsync` file |
| macOS Apple Silicon and Intel | signed and notarized dmg, one per architecture |

The application id is `com.meserico.gogosql` (macOS bundle, Linux desktop entry and window).

`SHA256SUMS` lists every asset, the `.zsync` files included.

### AppImageHub
The x86_64 AppImage is listed in the AppImageHub catalog through `data/GoGoSql` in
`AppImage/appimage.github.io`, holding `https://github.com/meserico/gogosql`; the catalog tests
the x86_64 `.AppImage` of the newest release. That test needs the build on Ubuntu 22.04 (the
oldest supported LTS), the desktop file and metainfo to validate, an English interface with the C
locale and the light theme on a plain X11 session, inside `firejail --net=none` on a
GitHub `ubuntu-22.04` runner that lacks `libxkbcommon-x11` (hence the bundled libraries). glibc is
not bundled: the image needs glibc 2.35 or newer, which the test reports as "not self-contained"
but accepts. Its naming advice (file name starting with the
repository name) is a convention the test does not check: the files keep the `GoGoSql-` prefix
the in-app updater looks for.

Each build job runs `gogosql-cmd.py ci-env <platform>` first: it takes the version from
`Cargo.toml` and fails when the pushed tag names another one, and fetches the verified
`libduckdb`. The workflow's actions are pinned to commit SHAs, and only the job that publishes
the release may write to the repository. A tag with a pre-release suffix (`v1.2.0-rc.1`) is
published as a pre-release and never becomes the Latest release.

The dmg step gives `hdiutil` an explicit image size (the app's size plus a margin) and retries
it, since its own size guess can fail with "No space left on device". When a release run fails
before publishing, fix the cause on `main`, delete the tag (`git push origin :refs/tags/vX.Y.Z`
and `git tag -d vX.Y.Z`), tag the fixed commit with the same version and push the tag again.

It never runs on ordinary commits.

## Update signature
The in-app updater ([updates](../features/updates.md)) installs a package only when the
release's `SHA256SUMS` carries a valid minisign signature, `SHA256SUMS.minisig`, by the update
key, and the package matches the digest listed there. The public key is
`installer/app-update.pub` (key id `26F6B339156EB148`), built into the app with `include_str!`;
the encrypted secret key is kept outside the repository.

The release job writes `SHA256SUMS`, installs `minisign` (apt) and runs
`gogosql-cmd.py sign-sums dist/SHA256SUMS`, which reads the organization secrets
`UPDATE_SIGNING_KEY` (the contents of the encrypted key file) and
`UPDATE_SIGNING_KEY_PASSWORD`. The key goes to a private temporary file that is deleted at once,
the password to minisign on stdin; the trusted comment is `GoGoSql <version>`. The signature is
published with the other assets. A release without it, or signed by another key, is refused by
every installed copy (`GGS-UPD-0005`, `GGS-UPD-0006`).

Locally, `gogosql-cmd.py sign-sums [file] [--key <file>]` signs a checksum list (the password
from `UPDATE_SIGNING_KEY_PASSWORD` or a prompt), and `gogosql-cmd.py release` signs the
`SHA256SUMS` it publishes when `UPDATE_SIGNING_KEY` is set (it warns otherwise). `minisign` must
be on the `PATH` (apt, dnf, brew or scoop).

The Windows installer takes `/RELAUNCH=1`: the updater runs it with
`/SILENT /SUPPRESSMSGBOXES /NORESTART /RELAUNCH=1`, and its `[Run]` section starts GoGoSql again
at the end, as the user who started the update.

## Icons

The icon has two hand-drawn masters in `assets/icon/`, both on a rounded navy tile with a thin
lighter rim. `gogosql.svg`, for sizes above 32 px, is a glowing line-art hummingbird (orange to
pink, purple and blue from head to tail) dipping its beak into a cyan database cylinder, with thin
orbit arcs and nodes around it and "SQL" lettered as paths (no font needed). `gogosql-small.svg`,
for 32 px and below, keeps the tile and draws a solid hummingbird and a solid three-disc cylinder,
enlarged, without orbits or lettering. `python scripts/icons.py` renders every derived file from
them: `assets/icon/gogosql-1024.png` and `gogosql.icns` (macOS), `installer/linux/icons/*.png`
(AppImage and desktop entry, 16 to 512 px), `crates/gogosql-ui/assets/gogosql-256.png`,
`gogosql-64.png` and `gogosql.ico` (window icon, title bar, welcome page, About dialog, Windows
installer). It uses the first of `rsvg-convert`, `magick` or `inkscape` found on the path,
otherwise a Chromium-based browser in headless mode (`chromium`, `google-chrome`, `chrome` or
`msedge` on the path, or the standard Windows and macOS install folders), plus Pillow. Never edit
the derived files by hand: `scripts/test_icons.py` fails when they drift from one another or when a
small size is not drawn from the small master.
