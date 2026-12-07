#!/usr/bin/env python3
"""GoGoSql versioning, checks, packaging and releases.

Run it without arguments for a menu, or with a subcommand (--help lists them).
Packages are built for the system the script runs on: the AppImage for the machine's
architecture on Linux (x86_64 or aarch64), the Apple Silicon and Intel dmgs on macOS, the x64 Inno
Setup installer on Windows. Pushing a version tag (bump --push) has GitHub Actions build all five
and publish the release.
"""
import argparse
import getpass
import hashlib
import os
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent
CARGO_TOML = ROOT / "Cargo.toml"
CARGO_LOCK = ROOT / "Cargo.lock"
ISS = ROOT / "installer" / "windows" / "gogosql.iss"
MAC_DIR = ROOT / "installer" / "macos"
LINUX_DIR = ROOT / "installer" / "linux"
SCREENSHOTS_SCRIPT = ROOT / "scripts" / "screenshots.py"
INTEGRATION_SCRIPT = ROOT / "scripts" / "integration-tests.py"
ICON_ICNS = ROOT / "assets" / "icon" / "gogosql.icns"
ARTIFACTS = ROOT / "artifacts"
DUCKDB_CACHE = ROOT / "target" / "duckdb"

APP_NAME = "GoGoSql"
EXECUTABLE = "gogosql"
RELEASE_BRANCH = "main"
RELEASE_WORKFLOW = "release.yml"
# Building DuckDB from source exhausts memory; release builds link the prebuilt library instead,
# and the remaining compile still runs with few jobs.
BUILD_JOBS = os.environ.get("CARGO_BUILD_JOBS", "2")


class Console:
    automatic = False

    def step(self, message):
        print(f"\n\033[1;34m==>\033[0m {message}", flush=True)

    def info(self, message):
        print(f"    {message}", flush=True)

    def fail(self, message):
        print(f"\n\033[1;31mError:\033[0m {message}", file=sys.stderr)
        sys.exit(1)

    def ask(self, prompt, default=None):
        if self.automatic and default:
            self.info(f"{prompt}: {default}")
            return default
        suffix = f" [{default}]" if default else ""
        answer = input(f"{prompt}{suffix}: ").strip()
        return answer or (default or "")

    def secret(self, prompt):
        return getpass.getpass(f"{prompt}: ")

    def confirm(self, prompt, default=True):
        if self.automatic:
            self.info(f"{prompt} yes")
            return True
        hint = "Y/n" if default else "y/N"
        answer = input(f"{prompt} [{hint}]: ").strip().lower()
        return default if not answer else answer in ("y", "yes", "s", "si", "sì")

    def choose(self, prompt, options):
        for index, option in enumerate(options, start=1):
            print(f"  {index}) {option}")
        while True:
            answer = input(f"{prompt} [1-{len(options)}]: ").strip()
            if answer.isdigit() and 1 <= int(answer) <= len(options):
                return int(answer) - 1


class Shell:
    def __init__(self, console):
        self.console = console

    def run(self, command, cwd=ROOT, capture=False, env=None, secret_args=()):
        shown = " ".join("••••" if part in secret_args else str(part) for part in command)
        self.console.info(f"$ {shown}")
        result = subprocess.run([str(part) for part in command], cwd=str(cwd), text=True,
                                capture_output=capture, env={**os.environ, **(env or {})})
        if result.returncode != 0:
            if capture:
                sys.stderr.write(result.stdout or "")
                sys.stderr.write(result.stderr or "")
            self.console.fail(f"command exited with code {result.returncode}")
        return result.stdout if capture else ""

    def succeeds(self, command, cwd=ROOT):
        return subprocess.run([str(part) for part in command], cwd=str(cwd), capture_output=True).returncode == 0

    def require(self, tool):
        if shutil.which(tool) is None:
            self.console.fail(f"'{tool}' is not installed or not on PATH")


class ProjectVersion:
    """The workspace version in Cargo.toml, mirrored in Cargo.lock and the Inno Setup default."""
    WORKSPACE = re.compile(r'(\[workspace\.package\][^\[]*?\nversion\s*=\s*")([^"]+)(")', re.S)
    ISS_DEFAULT = re.compile(r'(#define Version\s+")([^"]+)(")')

    def __init__(self, console, shell):
        self.console = console
        self.shell = shell

    def current(self):
        match = self.WORKSPACE.search(CARGO_TOML.read_text(encoding="utf-8"))
        if not match:
            self.console.fail("no [workspace.package] version in Cargo.toml")
        return match.group(2)

    def bumped(self, part):
        major, minor, patch = (int(piece) for piece in self.current().split("-")[0].split(".")[:3])
        if part == "major":
            return f"{major + 1}.0.0"
        if part == "minor":
            return f"{major}.{minor + 1}.0"
        return f"{major}.{minor}.{patch + 1}"

    def write(self, version):
        if not re.fullmatch(r"\d+\.\d+\.\d+(-[0-9A-Za-z.]+)?", version):
            self.console.fail(f"invalid version: {version}")
        CARGO_TOML.write_text(self.WORKSPACE.sub(rf"\g<1>{version}\g<3>", CARGO_TOML.read_text(encoding="utf-8"), count=1),
                              encoding="utf-8")
        ISS.write_text(self.ISS_DEFAULT.sub(rf"\g<1>{version.split('-')[0]}\g<3>", ISS.read_text(encoding="utf-8"), count=1),
                       encoding="utf-8")
        # Refreshes the workspace crates' versions in Cargo.lock without touching dependencies.
        self.shell.run(["cargo", "update", "--workspace", "--offline"], capture=True)

    def files(self):
        return [CARGO_TOML, CARGO_LOCK, ISS]


class DuckDb:
    """The official prebuilt libduckdb matching the duckdb crate in Cargo.lock."""
    URL = "https://github.com/duckdb/duckdb/releases/download/{version}/duckdb-shared-libs-{platform}.tar.gz"

    def __init__(self, console):
        self.console = console

    def version(self):
        lock = CARGO_LOCK.read_text(encoding="utf-8")
        match = re.search(r'name = "libduckdb-sys"\nversion = "1\.(\d+)(\d\d)(\d\d)\.\d+"', lock)
        if not match:
            self.console.fail("libduckdb-sys not found in Cargo.lock")
        return "v{}.{}.{}".format(*(int(part) for part in match.groups()))

    def fetch(self, platform_name):
        version = self.version()
        target = DUCKDB_CACHE / version / platform_name
        if not any(target.glob("*duckdb.*")):
            self.console.step(f"Downloading libduckdb {version} ({platform_name})")
            target.mkdir(parents=True, exist_ok=True)
            with tempfile.TemporaryDirectory() as temporary:
                archive = Path(temporary) / "duckdb.tar.gz"
                urllib.request.urlretrieve(self.URL.format(version=version, platform=platform_name), archive)
                with tarfile.open(archive) as tar:
                    tar.extractall(target, filter="data")
        return target

    @staticmethod
    def environment(directory, rustflags=None):
        env = {"DUCKDB_LIB_DIR": str(directory), "DUCKDB_INCLUDE_DIR": str(directory), "CARGO_BUILD_JOBS": BUILD_JOBS}
        if rustflags:
            env["RUSTFLAGS"] = rustflags
        return env


class Cargo:
    def __init__(self, shell, console):
        self.shell = shell
        self.console = console

    def check(self):
        self.shell.require("cargo")
        env = {"CARGO_BUILD_JOBS": BUILD_JOBS}
        self.console.step("Formatting")
        self.shell.run(["cargo", "fmt", "--all", "--check"])
        self.console.step("Clippy")
        self.shell.run(["cargo", "clippy", "--workspace", "--all-targets", "--locked", "--", "-D", "warnings"], env=env)
        self.console.step("Tests")
        self.shell.run(["cargo", "test", "--workspace", "--locked"], env=env)

    def release(self, env, target=None):
        command = ["cargo", "build", "--release", "--locked", "-p", "gogosql-app"]
        if target:
            command += ["--target", target]
        # Its own target directory: the flags differ from ordinary builds and would rebuild them.
        env = {**env, "CARGO_TARGET_DIR": str(ROOT / "target" / "package")}
        self.shell.run(command, env=env)
        folder = ROOT / "target" / "package" / (target or "") / "release"
        return folder / (EXECUTABLE + (".exe" if os.name == "nt" else ""))


class LinuxPackager:
    def __init__(self, shell, console, cargo, duckdb):
        self.shell, self.console, self.cargo, self.duckdb = shell, console, cargo, duckdb

    def build(self, version):
        # The AppImage is for the machine's own architecture: x86_64 or aarch64.
        arch = platform.machine()
        duckdb_platform = {"x86_64": "linux-amd64", "aarch64": "linux-arm64"}.get(arch)
        if sys.platform != "linux" or duckdb_platform is None:
            self.console.fail("the AppImage is built on Linux x86_64 or aarch64 (or by the CI)")
        self.shell.require("curl")
        library = self.duckdb.fetch(duckdb_platform)
        self.console.step("Release build (Linux)")
        binary = self.cargo.release(self.duckdb.environment(library, "-C link-arg=-Wl,-rpath,$ORIGIN/../lib"))
        self.console.step("AppImage")
        self.shell.run([sys.executable, LINUX_DIR / "build-appimage.py", version, binary, library / "libduckdb.so", ARTIFACTS])
        image = ARTIFACTS / f"{APP_NAME}-{version}-{arch}.AppImage"
        self.console.step(f"Ready: {image}")
        return image


class MacPackager:
    def __init__(self, shell, console, cargo, duckdb):
        self.shell, self.console, self.cargo, self.duckdb = shell, console, cargo, duckdb

    def identities(self):
        listing = self.shell.run(["security", "find-identity", "-v", "-p", "codesigning"], capture=True)
        return re.findall(r'"(Developer ID Application: [^"]+)"', listing)

    def choose_identity(self):
        configured = os.environ.get("GOGOSQL_MAC_IDENTITY")
        if configured:
            return configured
        found = self.identities()
        if not found:
            self.console.fail("no 'Developer ID Application' certificate found in the keychain")
        return found[0] if len(found) == 1 else found[self.console.choose("Signing certificate", found)]

    def build(self, version, notarize):
        if sys.platform != "darwin":
            self.console.fail("the dmg is built on macOS (or by the CI)")
        for tool in ("codesign", "hdiutil", "install_name_tool"):
            self.shell.require(tool)
        identity = self.choose_identity()
        notary = self.notary_credentials() if notarize else None
        # One dmg per architecture: Apple Silicon and Intel.
        dmgs = []
        for arch, target, duckdb_platform in (
            ("arm64", "aarch64-apple-darwin", "osx-arm64"),
            ("x64", "x86_64-apple-darwin", "osx-amd64"),
        ):
            library = self.duckdb.fetch(duckdb_platform)
            env = {**self.duckdb.environment(library, "-C link-arg=-Wl,-rpath,@executable_path/../Frameworks"),
                   "MACOSX_DEPLOYMENT_TARGET": "11.0"}
            self.console.step(f"Release build ({target})")
            self.shell.run(["rustup", "target", "add", target], capture=True)
            binary = self.cargo.release(env, target)
            bundle = self.bundle(version, binary, library, arch)
            self.sign(bundle, identity)
            dmg = self.disk_image(bundle, version, identity, arch)
            if notary:
                self.notarize(dmg, notary)
            self.console.step(f"Ready: {dmg}")
            dmgs.append(dmg)
        return dmgs

    def bundle(self, version, binary, library, arch):
        self.console.step(f"Building GoGoSql.app ({arch})")
        staging = ARTIFACTS / "mac" / arch
        if staging.exists():
            shutil.rmtree(staging)
        bundle = staging / f"{APP_NAME}.app"
        contents = bundle / "Contents"
        for folder in ("MacOS", "Frameworks", "Resources"):
            (contents / folder).mkdir(parents=True)
        executable = contents / "MacOS" / EXECUTABLE
        shutil.copy(binary, executable)
        dylib = contents / "Frameworks" / "libduckdb.dylib"
        shutil.copy(library / "libduckdb.dylib", dylib)
        self.shell.run(["install_name_tool", "-id", "@rpath/libduckdb.dylib", dylib])
        linked = self.shell.run(["otool", "-L", executable], capture=True)
        for line in linked.splitlines():
            name = line.strip().split(" ")[0]
            if "libduckdb" in name and name != "@rpath/libduckdb.dylib":
                self.shell.run(["install_name_tool", "-change", name, "@rpath/libduckdb.dylib", executable])
        info = (MAC_DIR / "Info.plist").read_text(encoding="utf-8").replace("@VERSION@", version.split("-")[0])
        (contents / "Info.plist").write_text(info, encoding="utf-8")
        # The ready-made icon, every size up to 1024 px for Retina displays.
        shutil.copy(ICON_ICNS, contents / "Resources" / "gogosql.icns")
        return bundle

    def sign(self, bundle, identity):
        self.console.step("Code signing")
        base = ["codesign", "--force", "--timestamp", "--options", "runtime", "--sign", identity]
        self.shell.run([*base, bundle / "Contents" / "Frameworks" / "libduckdb.dylib"], capture=True)
        self.shell.run([*base, "--entitlements", MAC_DIR / "entitlements.plist", bundle], capture=True)
        self.shell.run(["codesign", "--verify", "--strict", "--verbose=2", bundle])

    def disk_image(self, bundle, version, identity, arch):
        self.console.step("Disk image")
        source = bundle.parent / "dmg"
        source.mkdir()
        shutil.copytree(bundle, source / bundle.name, symlinks=True)
        (source / "Applications").symlink_to("/Applications")
        dmg = ARTIFACTS / f"{APP_NAME}-{version}-macos-{arch}.dmg"
        if dmg.exists():
            dmg.unlink()
        self.shell.run(["hdiutil", "create", "-volname", APP_NAME, "-srcfolder", source, "-ov", "-format", "UDZO", dmg])
        self.shell.run(["codesign", "--force", "--timestamp", "--sign", identity, dmg])
        return dmg

    def notary_credentials(self):
        key = os.environ.get("GOGOSQL_NOTARY_KEY")
        if key:
            key_id = os.environ.get("GOGOSQL_NOTARY_KEY_ID")
            issuer = os.environ.get("GOGOSQL_NOTARY_ISSUER")
            if not key_id or not issuer:
                self.console.fail("GOGOSQL_NOTARY_KEY needs GOGOSQL_NOTARY_KEY_ID and GOGOSQL_NOTARY_ISSUER")
            return ["--key", key, "--key-id", key_id, "--issuer", issuer]
        self.console.step("Notarization credentials")
        self.console.info("Credentials are stored in the macOS keychain, never in this repository.")
        name = self.console.ask("notarytool keychain profile name", "gogosql-notary")
        if not self.console.confirm("Does the profile already exist?", True):
            apple_id = self.console.ask("Apple ID (email)")
            team_id = self.console.ask("Team ID (10 characters)")
            password = self.console.secret("App-specific password (appleid.apple.com)")
            self.shell.run(["xcrun", "notarytool", "store-credentials", name, "--apple-id", apple_id,
                            "--team-id", team_id, "--password", password], secret_args=(password,))
        return ["--keychain-profile", name]

    def notarize(self, dmg, credentials):
        self.console.step(f"Notarizing {dmg.name} (this may take a few minutes)")
        self.shell.run(["xcrun", "notarytool", "submit", dmg, *credentials, "--wait"])
        self.shell.run(["xcrun", "stapler", "staple", dmg])
        self.shell.run(["spctl", "--assess", "--type", "open", "--context", "context:primary-signature", "-v", dmg])


class WindowsPackager:
    def __init__(self, shell, console, cargo, duckdb):
        self.shell, self.console, self.cargo, self.duckdb = shell, console, cargo, duckdb

    def compiler(self):
        found = shutil.which("ISCC") or shutil.which("iscc")
        if found:
            return found
        for base in (os.environ.get("ProgramFiles(x86)"), os.environ.get("ProgramFiles")):
            for candidate in sorted(Path(base or "").glob("Inno Setup*/ISCC.exe"), reverse=True):
                return str(candidate)
        self.console.fail("Inno Setup (ISCC.exe) not found: install it from jrsoftware.org or with 'choco install innosetup'")

    def build(self, version):
        if os.name != "nt":
            self.console.fail("the Windows installer is built on Windows (or by the CI)")
        iscc = self.compiler()
        library = self.duckdb.fetch("windows-amd64")
        self.console.step("Release build (Windows)")
        binary = self.cargo.release(self.duckdb.environment(library))
        self.console.step("Inno Setup installer")
        self.shell.run([iscc, f"/DVersion={version}", f"/DBinary={binary}", f"/DDuckDbDll={library / 'duckdb.dll'}", ISS])
        installer = ARTIFACTS / "installer" / f"{APP_NAME}-{version}-x64-setup.exe"
        self.console.step(f"Ready: {installer}")
        return installer


class Git:
    def __init__(self, shell, console):
        self.shell = shell
        self.console = console

    def require_release_branch(self):
        branch = self.shell.run(["git", "rev-parse", "--abbrev-ref", "HEAD"], capture=True).strip()
        if branch != RELEASE_BRANCH:
            self.console.fail(f"releases are made from '{RELEASE_BRANCH}', but the current branch is '{branch}'")

    def commit_and_tag(self, version, files, push=None, everything=False):
        self.require_release_branch()
        self.shell.run(["git", "add", "--all"] if everything else ["git", "add", *files])
        if not self.shell.succeeds(["git", "diff", "--cached", "--quiet"]):
            self.shell.run(["git", "commit", "-m", f"Version {version}"])
        tag = f"v{version}"
        if not self.shell.succeeds(["git", "rev-parse", "-q", "--verify", f"refs/tags/{tag}"]):
            self.shell.run(["git", "tag", "-a", tag, "-m", f"{APP_NAME} {version}"])
        if push if push is not None else self.console.confirm("Push the commit and the tag? (starts the release CI)", False):
            self.shell.run(["git", "push", "origin", RELEASE_BRANCH])
            self.shell.run(["git", "push", "origin", tag])
            self.console.step(f"Tag {tag} pushed: GitHub Actions is building the release ('gogosql-cmd.py ci' to follow it)")


class Checksums:
    NAME = "SHA256SUMS"

    def write(self, packages):
        lines = []
        for package in packages:
            digest = hashlib.sha256()
            with package.open("rb") as handle:
                for block in iter(lambda: handle.read(1 << 20), b""):
                    digest.update(block)
            lines.append(f"{digest.hexdigest()}  {package.name}\n")
        path = ARTIFACTS / self.NAME
        path.write_text("".join(lines), encoding="ascii")
        return path


class GitHubRelease:
    PATTERNS = ("{name}-{version}-macos-*.dmg", "installer/{name}-{version}-*-setup.exe", "{name}-{version}-*.AppImage")

    def __init__(self, shell, console, git, checksums):
        self.shell, self.console, self.git, self.checksums = shell, console, git, checksums

    def packages(self, version):
        found = []
        for pattern in self.PATTERNS:
            found.extend(sorted(ARTIFACTS.glob(pattern.format(name=APP_NAME, version=version))))
        return found

    def publish(self, version, files, notes_file=None, draft=False, prerelease=False):
        self.git.require_release_branch()
        self.shell.require("gh")
        self.shell.run(["gh", "auth", "status"], capture=True)
        tag = f"v{version}"
        packages = self.packages(version)
        if not packages:
            self.console.fail(f"no packages for version {version} in {ARTIFACTS}: build them first")
        if self.shell.succeeds(["gh", "release", "view", tag]):
            self.console.fail(f"release {tag} already exists on GitHub (the CI publishes one for every tag)")
        if not self.shell.run(["git", "ls-remote", "--tags", "origin", f"refs/tags/{tag}"], capture=True).strip():
            self.console.step(f"Tag {tag} is not on GitHub yet")
            self.console.info("Pushing it also starts the release CI, which publishes its own release.")
            if not self.console.confirm("Commit the version, create and push the tag now?", False):
                self.console.fail("a release needs its tag on GitHub")
            self.git.commit_and_tag(version, files, push=True)
        packages = packages + [self.checksums.write(packages)]
        self.console.step(f"Release {APP_NAME} {version}" + (" (draft)" if draft else ""))
        for package in packages:
            self.console.info(f"{package.name}  {package.stat().st_size / 1_048_576:.1f} MB")
        if not self.console.confirm("Publish this release on GitHub? It will be public", False):
            self.console.fail("release cancelled")
        command = ["gh", "release", "create", tag, *packages, "--title", f"{APP_NAME} {version}", "--verify-tag"]
        command += ["--notes-file", notes_file] if notes_file else ["--generate-notes"]
        if draft:
            command.append("--draft")
        if prerelease:
            command.append("--prerelease")
        self.shell.run(command)
        self.console.step(f"Released {tag}")

    def follow_ci(self):
        self.shell.require("gh")
        runs = self.shell.run(["gh", "run", "list", "--workflow", RELEASE_WORKFLOW, "--limit", "1",
                               "--json", "databaseId", "--jq", ".[0].databaseId"], capture=True).strip()
        if not runs:
            self.console.fail("the release workflow has not run yet")
        self.shell.run(["gh", "run", "watch", runs, "--exit-status"])

    def start_ci(self):
        self.shell.require("gh")
        self.console.info("A manual run builds the packages without publishing a release.")
        self.shell.run(["gh", "workflow", "run", RELEASE_WORKFLOW, "--ref", RELEASE_BRANCH])


class GoGoSqlCommand:
    def __init__(self):
        self.console = Console()
        self.shell = Shell(self.console)
        self.version = ProjectVersion(self.console, self.shell)
        self.duckdb = DuckDb(self.console)
        self.cargo = Cargo(self.shell, self.console)
        self.linux = LinuxPackager(self.shell, self.console, self.cargo, self.duckdb)
        self.mac = MacPackager(self.shell, self.console, self.cargo, self.duckdb)
        self.windows = WindowsPackager(self.shell, self.console, self.cargo, self.duckdb)
        self.git = Git(self.shell, self.console)
        self.release = GitHubRelease(self.shell, self.console, self.git, Checksums())

    def parser(self):
        parser = argparse.ArgumentParser(prog="gogosql-cmd.py", description=f"{APP_NAME} versioning, checks and packaging")
        commands = parser.add_subparsers(dest="command")
        commands.add_parser("version", help="show the current version")
        bump = commands.add_parser("bump", help="bump the version")
        bump.add_argument("part", choices=["major", "minor", "patch"], nargs="?")
        bump.add_argument("--set", dest="explicit", help="set an explicit version, e.g. 1.2.0")
        bump.add_argument("--git", action="store_true", help="commit and tag the new version")
        bump.add_argument("--push", action="store_true",
                          help="commit every pending change with the new version, tag it and push both (starts the release CI)")
        commands.add_parser("check", help="cargo fmt, clippy and tests, as before a release")
        commands.add_parser("linux", help="AppImage for this machine (on Linux x86_64 or aarch64)")
        mac = commands.add_parser("mac", help="signed dmgs for Apple Silicon and Intel (on macOS)")
        mac.add_argument("--no-notarize", action="store_true")
        commands.add_parser("windows", help="Inno Setup installer (on Windows)")
        local = commands.add_parser("package", help="the package for this system")
        local.add_argument("--no-notarize", action="store_true")
        commands.add_parser("sums", help="write SHA256SUMS for the built packages of the current version")
        release = commands.add_parser("release", help="publish a GitHub release with the locally built packages")
        release.add_argument("--notes", dest="notes_file", help="release notes file (default: generated from commits)")
        release.add_argument("--draft", action="store_true")
        release.add_argument("--prerelease", action="store_true")
        release.add_argument("--force", action="store_true", help="answer yes to every confirmation")
        ci = commands.add_parser("ci", help="follow the latest release CI run, or start one by hand")
        ci.add_argument("--start", action="store_true", help="build the packages on GitHub without publishing")
        it = commands.add_parser("it", help="integration tests against real servers, only for the areas the changes touch")
        it.add_argument("engines", nargs="*", choices=["postgres", "mssql", "mysql", "oracle"],
                        help="limit to these engines")
        it.add_argument("--since", help="also count the changes since this commit or branch (default: uncommitted only)")
        it.add_argument("--area", action="append", default=[], help="limit to an area (repeatable)")
        it.add_argument("--all", action="store_true", help="every test of every engine")
        it.add_argument("--plan", action="store_true", help="show what would run, start nothing")
        shots = commands.add_parser("screenshots", help="regenerate the documentation screenshots in docs/screenshots")
        shots.add_argument("names", nargs="*", help="only these screenshots (file names) or scenarios")
        shots.add_argument("--lang", choices=["en", "it", "es", "fr", "de"], help="interface language (default: en)")
        shots.add_argument("--out", help="output folder (default: docs/screenshots)")
        shots.add_argument("--no-build", action="store_true", help="use the executable already built")
        shots.add_argument("--list", action="store_true", help="list the screenshots and their scenarios")
        return parser

    def run(self, argv):
        arguments = self.parser().parse_args(argv)
        if arguments.command is None:
            return self.menu()
        self.console.automatic = getattr(arguments, "force", False)
        return getattr(self, f"command_{arguments.command}")(arguments)

    def menu(self):
        print(f"{APP_NAME} — version {self.version.current()}")
        actions = [
            ("Bump the version", self.interactive_bump),
            ("Checks (fmt, clippy, tests)", self.cargo.check),
            ("Package for this system", lambda: self.package(self.console.confirm("Notarize (macOS only)?", True))),
            ("Release through the CI (tag and push)", self.release_through_ci),
            ("GitHub release with the locally built packages",
             lambda: self.release.publish(self.version.current(), self.version.files(), draft=self.console.confirm("Draft?", False))),
            ("Follow the release CI", self.release.follow_ci),
            ("Integration tests for the changed areas", lambda: self.integration(["--changed"])),
            ("Regenerate the documentation screenshots", lambda: self.screenshots([])),
            ("Quit", lambda: None),
        ]
        index = self.console.choose("Choice", [label for label, _ in actions])
        actions[index][1]()

    def interactive_bump(self):
        options = [f"patch → {self.version.bumped('patch')}", f"minor → {self.version.bumped('minor')}",
                   f"major → {self.version.bumped('major')}", "explicit version"]
        index = self.console.choose(f"Current version {self.version.current()}", options)
        target = self.console.ask("New version") if index == 3 else self.version.bumped(["patch", "minor", "major"][index])
        self.apply_version(target, self.console.confirm("Git commit and tag?", False))

    def release_through_ci(self):
        options = [f"patch → {self.version.bumped('patch')}", f"minor → {self.version.bumped('minor')}",
                   f"major → {self.version.bumped('major')}", f"keep {self.version.current()}"]
        index = self.console.choose("Release version", options)
        target = self.version.current() if index == 3 else self.version.bumped(["patch", "minor", "major"][index])
        if self.console.confirm(f"Commit, tag v{target} and push? GitHub Actions then publishes the release", False):
            self.apply_version(target, tag=True, push=True)

    def apply_version(self, target, tag, push=False):
        if push:
            self.git.require_release_branch()
        if target != self.version.current():
            self.version.write(target)
        self.console.step(f"Version {target}")
        if push:
            self.git.commit_and_tag(target, self.version.files(), push=True, everything=True)
        elif tag:
            self.git.commit_and_tag(target, self.version.files())

    def package(self, notarize):
        version = self.version.current()
        if sys.platform == "darwin":
            return self.mac.build(version, notarize)
        if os.name == "nt":
            return self.windows.build(version)
        return self.linux.build(version)

    def command_version(self, arguments):
        print(self.version.current())

    def command_bump(self, arguments):
        if not arguments.explicit and not arguments.part:
            return self.interactive_bump()
        self.apply_version(arguments.explicit or self.version.bumped(arguments.part), arguments.git, arguments.push)

    def command_check(self, arguments):
        self.cargo.check()

    def command_linux(self, arguments):
        self.linux.build(self.version.current())

    def command_mac(self, arguments):
        self.mac.build(self.version.current(), not arguments.no_notarize)

    def command_windows(self, arguments):
        self.windows.build(self.version.current())

    def command_package(self, arguments):
        self.package(not arguments.no_notarize)

    def command_sums(self, arguments):
        packages = self.release.packages(self.version.current())
        if not packages:
            self.console.fail(f"no packages for version {self.version.current()} in {ARTIFACTS}")
        self.console.step(f"Ready: {Checksums().write(packages)}")

    def command_release(self, arguments):
        self.release.publish(self.version.current(), self.version.files(), arguments.notes_file,
                             arguments.draft, arguments.prerelease)

    def screenshots(self, options):
        """Runs scripts/screenshots.py, which does the work, so it can also be used on its own."""
        self.console.step("Documentation screenshots")
        self.shell.run([sys.executable, SCREENSHOTS_SCRIPT, *options])

    def integration(self, options):
        """Runs scripts/integration-tests.py, which does the work and can be used on its own."""
        self.console.step("Integration tests")
        self.shell.run([sys.executable, INTEGRATION_SCRIPT, *options])

    def command_it(self, arguments):
        options = [] if arguments.all else ["--changed"] + ([arguments.since] if arguments.since else [])
        for area in arguments.area:
            options += ["--area", area]
        if arguments.plan:
            options.append("--plan")
        self.integration(options + list(arguments.engines))

    def command_screenshots(self, arguments):
        options = list(arguments.names)
        if arguments.lang:
            options += ["--lang", arguments.lang]
        if arguments.out:
            options += ["--out", arguments.out]
        if arguments.no_build:
            options.append("--no-build")
        if arguments.list:
            options.append("--list")
        self.screenshots(options)

    def command_ci(self, arguments):
        if arguments.start:
            self.release.start_ci()
        else:
            self.release.follow_ci()


if __name__ == "__main__":
    try:
        sys.exit(GoGoSqlCommand().run(sys.argv[1:]) or 0)
    except KeyboardInterrupt:
        print("\nInterrupted.")
        sys.exit(130)
