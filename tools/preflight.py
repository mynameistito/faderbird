"""Local and CI checks. Run from any directory with Python 3.11 or newer."""

import argparse
import os
from pathlib import Path
import re
import shutil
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
    if first.removeprefix("# ").split()[:2] != ["VoxArc", version]:
        raise ValueError(f"Start RELEASE.md with '# VoxArc {version}'")
    return version


def package_path(folder, version, platform):
    suffix, signature = PACKAGES[platform]
    path = folder / f"VoxArc-{version}-{suffix}"
    with path.open("rb") as stream:
        if stream.read(len(signature)) != signature or not stream.read(1):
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


def test():
    configurations = [()]
    if sys.platform == "win32":
        configurations.append(("--features", "portable"))
    for extra in configurations:
        run("cargo", "clippy", "--locked", "--all-targets", *extra, "--", "-D", "warnings")
        run("cargo", "test", "--locked", *extra)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    stage = parser.add_mutually_exclusive_group()
    stage.add_argument("--quick", action="store_true", help="Check metadata, notices and formatting")
    stage.add_argument("--test", action="store_true", help="Run strict Clippy and Rust tests")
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
            test()


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        sys.exit(f"Preflight failed. {error}")
