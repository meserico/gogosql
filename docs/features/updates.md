# Updates

GoGoSql looks for new versions among its published GitHub releases and installs them from
within the app. Drafts and pre-releases are never offered.

## Checking
- At start, when **Check for updates at start** is on (Preferences → General; on by default).
  This check is quiet: no network, a refused request or a version you chose to skip shows
  nothing.
- **Help → Check for updates…** checks at once and says so: **GoGoSql is up to date**, or the
  error with its code.

The only request is to the public releases API, with the User-Agent `GoGoSql-updater` and
nothing about you or your machine. When the server limits requests, the manual check says how
many minutes to wait (`GGS-UPD-0002`).

## The update card
A newer release shows a card in the bottom-right corner: **GoGoSql X is available**, with
**Download**, **Release notes** and **Skip this version** (a skipped version is not offered at
start again; **Help → Check for updates…** still shows it).

**Download** fetches the package for your system in the background, with its progress on the card
and in the Task Center, while you keep working:

| System | Package |
| --- | --- |
| Windows x64 | `GoGoSql-X-x64-setup.exe` |
| Linux x86_64 / aarch64 | `GoGoSql-X-x86_64.AppImage` / `GoGoSql-X-aarch64.AppImage` |
| macOS Apple Silicon / Intel | `GoGoSql-X-macos-arm64.dmg` / `GoGoSql-X-macos-x64.dmg` |

## Verification
Before the package is kept, the release's `SHA256SUMS` must carry a valid minisign signature
(`SHA256SUMS.minisig`) by the GoGoSql update key built into the app, and the package must match
the SHA-256 listed there. Anything else is refused and the file deleted: no signature
(`GGS-UPD-0005`), a wrong signature (`GGS-UPD-0006`), a package missing from the list
(`GGS-UPD-0007`) or not matching it (`GGS-UPD-0008`).

## Installing
**Update ready** offers **Restart now** and **Later**. Restart now quits as Quit does (unsaved work
is asked about first) and then:

- **Windows**: the installer runs with its progress shown and no questions
  (`/SILENT /SUPPRESSMSGBOXES /NORESTART`), asks for administrator rights, and starts GoGoSql again
  at the end.
- **Linux AppImage**: the AppImage file you started is replaced atomically and started again.
- **macOS**: **Updating…** shows while the disk image is mounted, the new application's code
  signature is checked (`codesign --verify`, `spctl`, and the same team as the running one), the
  bundle is replaced where it is, the image unmounted, and the app started again.

A copy that cannot replace itself (a development build, a distribution package, Linux outside an
AppImage) shows **Download page** instead of Download.

## AppImage update tools
Each AppImage also carries AppImage update information,
`gh-releases-zsync|meserico|gogosql|latest|GoGoSql-*-x86_64.AppImage.zsync` (`aarch64` on ARM),
and every release publishes `GoGoSql-X-<arch>.AppImage.zsync` next to the AppImage. Tools that
read it (`appimageupdatetool`, AppImageUpdate, AppImageLauncher, Gear Lever) find and apply new
versions by themselves, downloading only the changed blocks; they verify the result against the
`.zsync` file, not against the minisign signature. Pre-releases are not offered to them either.
Both paths can be used: the in-app updater needs nothing installed.

After an update, the first start shows **Updated to X**, with **Release notes**.

## When an update fails
The error is reported with its code and the running version is kept. The card shows **The update
to X failed** with **Retry** and **Download page**, and the next start offers **Retry** again until
the update succeeds or the card is closed.
