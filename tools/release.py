"""Prepare a single reviewable desktop release from merged pull requests."""

from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

from preflight import PACKAGES, ROOT, version_info

BRANCH = "automation/faderbird-release"
LEVELS = ("none", "patch", "minor", "major")
FILES = ["Cargo.toml", "Cargo.lock", "packaging/Info.plist", "RELEASE.md"]


def command(*args):
    return subprocess.check_output(args, cwd=ROOT, text=True, encoding="utf8").strip()


def api(path, *args):
    repo = os.environ["GITHUB_REPOSITORY"]
    return json.loads(command("gh", "api", f"repos/{repo}/{path}", *args))


def version_tuple(value):
    if not re.fullmatch(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", value):
        raise ValueError(f"Expected X.Y.Z, got {value!r}")
    parts = tuple(map(int, value.split(".")))
    if max(parts) > 65535:
        raise ValueError("Installer version exceeds 65535")
    return parts


def bump(previous, choice):
    current = version_tuple(previous)
    if choice in LEVELS[1:]:
        index = 3 - LEVELS.index(choice)
        parts = list(current)
        parts[index] += 1
        parts[index + 1:] = [0] * (2 - index)
        choice = ".".join(map(str, parts))
    if version_tuple(choice) <= current:
        raise ValueError(f"Version must be newer than {previous}")
    return choice


def classify(pr):
    labels = {label["name"].lower() for label in pr["labels"]}
    branch = pr["head"]["ref"].split("/")[0].lower()
    title = pr["title"].lower()
    if "release:none" in labels:
        return "none"
    for level in reversed(LEVELS[1:]):
        if f"release:{level}" in labels:
            return level
    if "breaking" in labels or re.match(r"\w+(?:\([^)]*\))?!:", title):
        return "major"
    if "enhancement" in labels or branch in {"feat", "feature"} or title.startswith("feat:"):
        return "minor"
    if "bug" in labels or branch == "fix":
        return "patch"
    if "documentation" in labels or branch in {"docs", "ci"} or title.startswith(("docs:", "ci:")):
        return "none"
    return "patch"


def plan(previous, prs, override="auto"):
    groups = {level: [] for level in LEVELS[1:]}
    highest = 0
    for pr in prs:
        level = classify(pr)
        highest = max(highest, LEVELS.index(level))
        if level == "none" or any(x["name"] == "skip-changelog" for x in pr["labels"]):
            continue
        title = " ".join(pr["title"].split())
        title = re.sub(r"([\\`*_[\]<>])", r"\\\1", title)
        groups[level].append(f"- {title} (#{pr['number']})")
    if override == "auto" and not highest:
        return None
    version = bump(previous, LEVELS[highest] if override == "auto" else override)
    sections = []
    for level, heading in [("major", "Breaking changes"), ("minor", "New features"),
                           ("patch", "Fixes and improvements")]:
        if groups[level]:
            sections.append(f"### {heading}\n\n" + "\n".join(groups[level]))
    return version, "\n\n".join(sections) or "Maintenance release."


def update_versions(root, previous, version):
    manifest = root / "Cargo.toml"
    text = manifest.read_text(encoding="utf8")
    before, header, rest = text.partition("[package]")
    package, next_section, tail = rest.partition("\n[")
    field = f'version = "{previous}"'
    if not header or package.splitlines().count(field) != 1:
        raise ValueError("Expected a single package version in Cargo.toml")
    package = package.replace(field, f'version = "{version}"', 1)
    manifest.write_text(before + header + package + next_section + tail, encoding="utf8", newline="\n")
    for name, prefix, suffix, count in [
        ("Cargo.lock", 'name = "faderbird"\nversion = "', '"', 1),
        ("packaging/Info.plist", "<string>", "</string>", 2),
    ]:
        path = root / name
        text = path.read_text(encoding="utf8")
        needle = prefix + previous + suffix
        if text.count(needle) != count:
            raise ValueError(f"Unexpected version fields in {name}")
        path.write_text(text.replace(needle, prefix + version + suffix), encoding="utf8", newline="\n")


def render(root, previous, version, changes):
    update_versions(root, previous, version)
    template = (root / "packaging/release-template.md").read_text(encoding="utf8")
    notes = template.format(previous=previous, version=version, changes=changes)
    (root / "RELEASE.md").write_text(notes, encoding="utf8", newline="\n")
    version_info(root, "v" + version)


def version_only_preview():
    # HEAD^1 is main for both the PR merge ref and the generated commit.
    changed = command("git", "diff", "--no-renames", "--name-only", "HEAD^1", "HEAD")
    if set(changed.splitlines()) != set(FILES):
        return False
    with tempfile.TemporaryDirectory() as directory:
        base = Path(directory)
        for name in FILES:
            path = base / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(subprocess.check_output(["git", "show", f"HEAD^1:{name}"], cwd=ROOT))
        update_versions(base, version_info(base), version_info(ROOT))
        return all((base / name).read_bytes() == (ROOT / name).read_bytes()
                   for name in FILES if name != "RELEASE.md")


def merged_prs(previous):
    commits = command("git", "rev-list", "--first-parent", f"v{previous}..HEAD").splitlines()
    seen = set()
    # Fetch independent lookups together, but keep first-parent order in the notes.
    with ThreadPoolExecutor(max_workers=4) as pool:
        results = pool.map(api, (f"commits/{sha}/pulls" for sha in commits))
        for sha, prs in zip(commits, results):
            for pr in prs:
                if (pr["merged_at"] and pr["base"]["ref"] == "main"
                        and pr["merge_commit_sha"] == sha and pr["number"] not in seen):
                    seen.add(pr["number"])
                    yield pr


def require_fresh(head, base):
    if api(f"commits/{head}")["parents"][0]["sha"] != base:
        raise ValueError("Release notes are stale. Regenerate the PR against current main.")


def prepare():
    # Recompute against a moving base before touching the generated branch.
    for attempt in range(3):
        if prepare_once(attempt == 2):
            return


def require_open(pr):
    if pr["state"] != "open":
        raise ValueError("Release PR closed during preparation. Check the published version "
                         "before requesting a new bump.")


def upload_issue(matches, installer):
    if not matches:
        return "missing"
    if installer and len(matches) != 1:
        return "duplicate installer, keep one verified copy"
    if not any(asset["state"] == "uploaded" for asset in matches):
        return "upload pending"
    if installer:
        # Keep installer checks in sync with Release::offer in src/updates.rs.
        asset = matches[0]
        if type(asset.get("id")) is not int or not 0 < asset["id"] < 2**64:
            return "invalid asset ID"
        if type(asset.get("size")) is not int or not 1024 <= asset["size"] <= 512 * 1024 * 1024:
            return "invalid size"
        digest = asset.get("digest")
        if not isinstance(digest, str) or not re.fullmatch(r"sha256:[0-9a-fA-F]{64}", digest):
            return "invalid SHA-256 digest"
    return None


def listed_release(tag):
    # The by-tag endpoint omits drafts. Writers can see them in the release list.
    page = 1
    per_page = 100
    while True:
        releases = api(f"releases?per_page={per_page}&page={page}")
        if not isinstance(releases, list):
            raise ValueError(f"Malformed release list for {tag}")
        for release in releases:
            name = release.get("tag_name") if isinstance(release, dict) else None
            if not isinstance(name, str) or not name.strip():
                raise ValueError(f"Malformed release tag in list for {tag}")
            if name == tag:
                return release
        if len(releases) < per_page:
            return None
        page += 1


def publication_issue(previous):
    version_tuple(previous)
    tag = f"v{previous}"
    local = command("git", "tag", "--list", tag)
    if local == "":
        return (f"Tag {tag} is missing. Check Desktop builds. If the tag is also absent on origin, "
                f"manually push {tag} at the verified release commit. Never move an existing tag.")
    if local != tag:
        raise ValueError(f"Expected local tag {tag}, got {local!r}")
    pending = f"Tag {tag} is awaiting publication. Check the release job in Desktop builds."
    try:
        release = api(f"releases/tags/{tag}")
    except subprocess.CalledProcessError as error:
        # Only an explicit 404 means the tag may be awaiting publication.
        try:
            details = json.loads(error.stdout or "null")
        except json.JSONDecodeError:
            details = None
        if not isinstance(details, dict) or str(details.get("status")) != "404":
            raise
        release = listed_release(tag)
        if release is None:
            return pending

    if not isinstance(release, dict) or release.get("tag_name") != tag:
        raise ValueError(f"Expected a release for {tag}")
    if (not all(isinstance(release.get(key), bool) for key in ("draft", "prerelease"))
            or "published_at" not in release
            or not isinstance(release["published_at"], str | None)
            or not isinstance(release.get("assets"), list)):
        raise ValueError(f"Malformed release for {tag}")
    installers = {f"Faderbird-{previous}-{suffix}" for suffix, _ in PACKAGES.values()}
    required = {name: [] for name in sorted(installers | {"SHA256SUMS", "THIRD-PARTY-NOTICES.txt"})}
    for asset in release["assets"]:
        if not isinstance(asset, dict) or not all(
            isinstance(asset.get(key), str) and asset[key].strip() for key in ("name", "state")
        ):
            raise ValueError(f"Malformed release asset for {tag}")
        if asset["name"] in required:
            required[asset["name"]].append(asset)

    problems = []
    for name, matches in required.items():
        if issue := upload_issue(matches, name in installers):
            problems.append(f"{name} ({issue})")
    guidance = []
    if problems:
        guidance.append(f"Check {', '.join(problems)}. Restore or complete verified uploads "
                        f"on the existing release {tag} using files from the tagged build.")
    if release["draft"]:
        guidance.append(f"{tag} is a draft. Verify the files and publish it as a stable release.")
    elif release["prerelease"]:
        guidance.append(f"{tag} is a prerelease. Verify the files and mark the release as stable.")
    elif not (release["published_at"] or "").strip():
        guidance.append(pending)
    return " ".join(guidance)


def prepare_once(final_attempt):
    previous = version_info(ROOT)
    manual = os.environ.get("BUMP", "")
    repo = os.environ["GITHUB_REPOSITORY"]
    owner = repo.split("/")[0]
    if issue := publication_issue(previous):
        message = f"{issue} Then rerun Prepare release."
        if manual:
            raise ValueError(message)
        print(f"Waiting for v{previous}. {message}")
        return True
    remote = command("git", "ls-remote", "--heads", "origin", f"refs/heads/{BRANCH}")
    old = remote.split()[0] if remote else ""
    prs = api(f"pulls?state=open&base=main&head={owner}:{BRANCH}")
    if prs and (prs[0]["user"]["login"] != "github-actions[bot]" or prs[0]["head"]["sha"] != old):
        raise ValueError("Expected the current bot-managed release PR")
    override = manual or "auto"
    if old:
        command("git", "fetch", "origin", BRANCH)
        message = command("git", "log", "-1", "--format=%B", old)
        match = re.fullmatch(r"Prepare Faderbird [0-9.]+\n\nBase: ([0-9.]+)\nBump: ([a-z0-9.]+)", message)
        if not match:
            raise ValueError(f"Refusing to overwrite manual edits on {BRANCH}")
        if prs and match[1] == previous and not manual:
            override = match[2]
    result = plan(previous, merged_prs(previous), override)
    if command("git", "rev-parse", "HEAD") != api("git/ref/heads/main")["object"]["sha"]:
        if final_attempt:
            raise ValueError("main moved during all three attempts. Rerun Prepare release.")
        command("git", "fetch", "--tags", "origin", "main")
        command("git", "switch", "--detach", "FETCH_HEAD")
        return False
    if not result:
        if prs:
            # Closing the bot PR also clears its override. Never delete a branch.
            closed = api(f"pulls/{prs[0]['number']}", "-X", "PATCH", "-f", "state=closed")
            if closed["merged_at"]:
                raise ValueError("Release already merged. Cannot reset its bump.")
        print("No release needed")
        return True
    version, changes = result
    if command("git", "tag", "--list", f"v{version}"):
        raise ValueError(f"v{version} already exists")
    render(ROOT, previous, version, changes)
    command("cargo", "metadata", "--locked", "--no-deps", "--format-version", "1")
    title = f"Prepare Faderbird {version}"
    message = f"{title}\n\nBase: {previous}\nBump: {override}"
    command("git", "add", "--", *FILES)
    command("git", "-c", "user.name=github-actions[bot]", "-c",
            "user.email=41898282+github-actions[bot]@users.noreply.github.com", "commit", "-m", message)
    command("git", "push", f"--force-with-lease=refs/heads/{BRANCH}:{old}",
            "origin", f"HEAD:refs/heads/{BRANCH}")
    body = (f"Merging publishes v{version} after all desktop builds pass. "
            "Review RELEASE.md before merging. This branch is generated.\n\n" + changes)
    fields = ("-f", f"title={title}", "-f", f"body={body}")
    if prs:
        path = f"pulls/{prs[0]['number']}"
        require_open(api(path))
        pr = api(path, "-X", "PATCH", *fields)
    else:
        pr = api("pulls", "-f", f"head={BRANCH}", "-f", "base=main", *fields)
    require_open(pr)
    print(pr["html_url"])
    command("gh", "workflow", "run", "build.yml", "--ref", BRANCH, "-f", "generated_preview=true")
    return True


def publication_tag(repo, sha, prs, version):
    for pr in prs:
        if (pr["merged_at"] and pr["merge_commit_sha"] == sha
                and pr["base"]["ref"] == "main" and pr["head"]["ref"] == BRANCH
                and pr["head"]["repo"] and pr["head"]["repo"]["full_name"] == repo
                and pr["user"]["login"] == "github-actions[bot]"):
            # Squash and merge commits both have the previous main tip as first parent.
            require_fresh(pr["head"]["sha"], api(f"commits/{sha}")["parents"][0]["sha"])
            return f"v{version}"
    return None


def verified_merge(repo, sha, prs):
    """Reuse only the green PR run for this exact head and main parent."""
    parents = command("git", "show", "-s", "--format=%P", sha).split()
    if len(parents) != 2 or parents[0] != os.environ["BEFORE"]:
        return False
    base, head = parents
    pr = next((p for p in prs if p["merged_at"] and p["merge_commit_sha"] == sha
               and p["base"]["ref"] == "main" and p["head"]["sha"] == head
               and p["head"]["repo"] and p["head"]["repo"]["full_name"] == repo), None)
    if not pr or command("git", "diff", "--name-only", head, sha):
        return False
    # Exercise production packaging and refresh main's dependency caches.
    if command("git", "diff", "--name-only", base, sha, "--", ".github", "packaging",
               "Cargo.toml", "Cargo.lock", ".cargo", "tools", "build.rs", "Install.ps1",
               "assets/faderbird.rc", "assets/brand"):
        return False
    runs = api(f"actions/workflows/build.yml/runs?event=pull_request&head_sha={head}&per_page=1")
    run = next(iter(runs["workflow_runs"]), None)
    if not run or run["conclusion"] != "success" or run["head_sha"] != head:
        return False
    jobs = api(f"actions/runs/{run['id']}/jobs")["jobs"]
    if not any(job["name"] == "Preflight" and job["conclusion"] == "success" for job in jobs):
        return False
    native = [job for job in jobs if job["name"].startswith(("Package ", "Lint and test "))]
    names = Counter(job["name"] for job in native)
    expected = Counter()
    for platform in ("windows", "ubuntu", "macos"):
        packages = [name for name in names if re.fullmatch(rf"Package {platform}-[\w.-]+", name)]
        if len(packages) != 1:
            return False
        runner = packages[0].removeprefix("Package ")
        expected[packages[0]] = 1
        expected[f"Lint and test {runner} (all)"] = 1
    if names != expected:
        return False
    marker = f"Warm cache for PR {pr['number']} on {base}"
    return all(
        job["conclusion"] == "success" and any(
            step["name"] == marker and step["conclusion"] == "success" for step in job["steps"]
        ) for job in native
    )


if __name__ == "__main__":
    if sys.argv[1:] == ["preview"]:
        if version_only_preview():
            print("metadata_only=true")
        sys.exit(0)
    if sys.argv[1:] == ["fresh"]:
        require_fresh(os.environ["RELEASE_HEAD"], api("git/ref/heads/main")["object"]["sha"])
        sys.exit(0)
    if os.environ.get("GITHUB_REF") != "refs/heads/main":
        sys.exit("Run Prepare release on main")
    if sys.argv[1:] == ["publish"]:
        sha = os.environ["GITHUB_SHA"]
        repo = os.environ["GITHUB_REPOSITORY"]
        prs = api(f"commits/{sha}/pulls")
        tag = publication_tag(repo, sha, prs, version_info(ROOT))
        if tag:
            print(f"tag={tag}")
        else:
            try:
                if verified_merge(repo, sha, prs):
                    print("reuse=true")
            except (subprocess.CalledProcessError, KeyError, ValueError, TypeError):
                print("Could not verify PR checks. Running full builds.", file=sys.stderr)
    else:
        prepare()
