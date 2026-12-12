"""Generate searchable source links and deduplicated license texts from Cargo.lock."""
import json
import subprocess
from pathlib import Path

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
    for f in sorted(files):
        text = f.read_text(encoding="utf-8-sig").strip()
        notices.setdefault(text, []).append(name + " " + version)

rows = "\n".join(index) + "\n"
Path("assets/dependencies.tsv").write_text(rows, encoding="utf8", newline="\n")
with Path("THIRD-PARTY-NOTICES.txt").open("w", encoding="utf8", newline="\n") as out:
    out.write("VoxArc dependency inventory, including build and platform-specific crates\n")
    out.write("Package | Version | License expression | Corresponding source\n\n" + rows)
    for text, names in notices.items():
        out.write("\n" + "=" * 72 + "\n" + ", ".join(names) + "\n\n" + text + "\n")
print(f"{len(index)} packages and {len(notices)} distinct notices")
