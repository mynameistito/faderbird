"""Local and CI checks. Run from any directory with Python 3.11 or newer."""

import argparse
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[1]
PACKAGES = {
    "Windows": ("windows-x64-setup.exe", b"MZ"),
    "macOS": ("macos-arm64.pkg", b"xar!"),
    "Linux": ("linux-amd64.deb", b"!<arch>\n"),
}


def version_info(root, tag=None):
    with (root / "Cargo.toml").open("rb") as manifest:
        version = tomllib.load(manifest)["package"]["version"]
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version) or any(
        int(n) > 65535 for n in version.split(".")
    ):
        raise ValueError(f"Expected a three-part installer version, got {version!r}")
    if tag is not None and tag != "v" + version:
        raise ValueError(f"Release tag {tag!r} does not match v{version}")
    first = (root / "RELEASE.md").read_text(encoding="utf8").split("\n", 1)[0]
    if first.removeprefix("# ").split()[:2] != ["Faderbird", version]:
        raise ValueError(f"Start RELEASE.md with '# Faderbird {version}'")
    return version


def installer_header(stream, platform):
    # Match the updater's release asset limits in src/updates.rs.
    size = os.fstat(stream.fileno()).st_size
    if not 1024 <= size <= 512 * 1024 * 1024:
        return False
    # Fail on truncated headers even if the file has the expected magic bytes.
    header = stream.read(72)
    if len(header) < 72 or not header.startswith(PACKAGES[platform][1]):
        return False
    if platform == "Windows":
        offset = int.from_bytes(header[60:64], "little")
        if not 64 <= offset <= size - 24:
            return False
        stream.seek(offset)
        return stream.read(4) == b"PE\0\0"
    if platform == "macOS":
        length, version, compressed, plain = struct.unpack_from(">HHQQ", header, 4)
        return version == 1 and length >= 28 and plain > 0 and 0 < compressed < size - length
    # Debian archives must start with the version member before control and data.
    return (
        header[8:24].rstrip(b" /") == b"debian-binary"
        and header[56:66].strip() == b"4"
        and header[66:] == b"\x60\n2.0\n"
        and size > 72
    )


def package_path(folder, version, platform):
    path = folder / f"Faderbird-{version}-{PACKAGES[platform][0]}"
    with path.open("rb") as stream:
        if not installer_header(stream, platform):
            raise ValueError(f"Missing or invalid {platform} installer header in {path}")
    return path


def run(*command):
    print("+", *command, flush=True)
    subprocess.run(command, cwd=ROOT, check=True)


def quick():
    run(sys.executable, "-B", "-m", "unittest", "discover", "-s", "tools", "-p", "test_*.py")
    run("cargo", "fmt", "--all", "--", "--check")
    run(sys.executable, "tools/notices.py", "--check")
    if shutil.which("actionlint"):
        run("actionlint")
    else:
        print("Local workflow lint skipped. Install actionlint to run it locally.")


def test(backend="all"):
    configurations = []
    if backend != "portable":
        configurations.append(())
    if backend == "portable" or (backend == "all" and sys.platform == "win32"):
        configurations.append(("--features", "portable"))
    for extra in configurations:
        run("cargo", "clippy", "--locked", "--all-targets", *extra, "--", "-D", "warnings")
        run("cargo", "test", "--locked", *extra)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    stage = parser.add_mutually_exclusive_group()
    stage.add_argument("--quick", action="store_true", help="Check metadata, notices and formatting")
    stage.add_argument(
        "--test",
        nargs="?",
        const="all",
        choices=("all", "default", "portable"),
        help="Run strict Clippy and Rust tests for all supported or one selected backend",
    )
    stage.add_argument("--package", choices=[*PACKAGES, "all"], help="Validate installers in dist")
    parser.add_argument("--tag", help="Require this tag to match the package version")
    args = parser.parse_args()
    tag = args.tag
    if tag is None and os.getenv("GITHUB_REF_TYPE") == "tag":
        tag = os.environ["GITHUB_REF_NAME"]
    version = version_info(ROOT, tag)
    if args.package:
        platforms = PACKAGES if args.package == "all" else [args.package]
        for platform in platforms:
            print(package_path(ROOT / "dist", version, platform))
    else:
        if not args.test:
            quick()
        if not args.quick:
            test(args.test or "all")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        sys.exit(f"Preflight failed. {error}")
