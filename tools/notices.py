"""Generate searchable source links and deduplicated license texts from Cargo.lock."""
import argparse
import json
import sys
import subprocess
from pathlib import Path

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--check", action="store_true", help="Check both generated files without writing them")
options = parser.parse_args()

targets = ("x86_64-pc-windows-msvc", "x86_64-unknown-linux-gnu", "aarch64-apple-darwin")
args = ["cargo", "metadata", "--format-version", "1", "--locked"]
for target in targets:
    args.extend(["--filter-platform", target])
packages = json.loads(subprocess.check_output(args))["packages"]
index = []
notices = {}
for p in sorted(packages, key=lambda p: (p["name"], p["version"])):
    if not p["source"]:
        continue
    name, version = p["name"], p["version"]
    root = Path(p["manifest_path"]).parent
    source = f"https://crates.io/api/v1/crates/{name}/{version}/download"
    if p["source"].startswith("git+"):
        repo = p["source"].split("?")[0][4:]
        source = repo + "/tree/" + p["source"].split("#")[-1]
    index.append("\t".join([name, version, p["license"], source]))
    files = [f for f in root.iterdir() if f.is_file() and f.name.lower().startswith(
        ("licence", "license", "copying", "unlicense", "copyright", "notice"))]
    if not files:
        if p["repository"]:
            project = p["repository"].rstrip("/").split("/")[-1].removesuffix(".git").lower()
            # rust-dispatch is MIT by Steven Sheldon, as is his objc2 release.
            if project == "rust-dispatch":
                project = "objc2"
            files = list(Path("licenses").glob(project + "-*.txt"))
        else:
            files = [next(parent / "LICENSE" for parent in root.parents if (parent / "LICENSE").is_file())]
    if not files:
        raise ValueError(f"Check upstream notices for {name} {version}")
    for f in sorted(files, key=lambda f: (f.name.lower(), f.name)):
        text = f.read_text(encoding="utf-8-sig").strip()
        notices.setdefault(text, []).append(name + " " + version)

# The in-tree microphone profile adapts usbip-audio descriptors and controls.
index.append("usbip-audio\t0.1.0\tMIT\thttps://github.com/network-audio/usbip-audio/tree/58032ab0664ffec1d0c178f40a3a69359c21f597")
index.sort(key=lambda row: row.split("\t")[:2])
notices[Path("licenses/usbip-audio.txt").read_text(encoding="utf-8").strip()] = ["usbip-audio 0.1.0"]

rows = "\n".join(index) + "\n"
header = (
    "Faderbird dependency inventory, including build and platform-specific crates\n"
    "Package | Version | License expression | Corresponding source\n\n"
)
body = "".join(
    "\n" + "=" * 72 + "\n" + ", ".join(names) + "\n\n" + text + "\n"
    for text, names in notices.items()
)
outputs = {
    Path("assets/dependencies.tsv"): rows,
    Path("THIRD-PARTY-NOTICES.txt"): header + rows + body,
}
for path, content in outputs.items():
    data = content.encode("utf-8")
    if options.check:
        if not path.is_file() or path.read_bytes() != data:
            sys.exit(f"{path} is stale. Run python tools/notices.py and commit the generated files.")
    else:
        path.write_bytes(data)
print(f"{len(index)} packages and {len(notices)} distinct notices")
