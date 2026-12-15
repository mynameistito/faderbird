from pathlib import Path
import shutil
import tempfile
import tomllib
import unittest
from unittest.mock import patch

from release import BRANCH, FILES, ROOT, bump, plan, publication_tag, render, verified_merge


def pr(number, branch, *labels):
    return dict(number=number, title=f"Change {number}", head={"ref": branch},
                labels=[{"name": name} for name in labels])


class DesktopRelease(unittest.TestCase):
    @patch.dict("os.environ", BEFORE="base")
    @patch("release.command")
    @patch("release.api")
    def test_only_reuse_identical_green_merges_with_warm_caches(self, api, command):
        item = pr(7, "fix/audio")
        item.update(merged_at="today", merge_commit_sha="merge", base={"ref": "main"})
        item["head"].update(sha="head", repo={"full_name": "owner/repo"})
        run = dict(id=9, head_sha="head", conclusion="success")

        def native_job(name):
            return dict(name=name, conclusion="success",
                        steps=[dict(name="Warm cache for PR 7 on base", conclusion="success")])

        mac_package = native_job("Package macos-15")
        mac_test = native_job("Lint and test macos-15 (default)")
        portable = native_job("Lint and test windows-2025 (portable)")
        native = [
            native_job("Package windows-2025"),
            mac_package,
            native_job("Package ubuntu-24.04"),
            native_job("Lint and test windows-2025 (default)"),
            mac_test,
            native_job("Lint and test ubuntu-24.04 (default)"),
            portable,
        ]
        preflight = dict(name="Preflight", conclusion="success")
        jobs = [*native, preflight]

        def reuse(checks=None, parents="base head", changed="", inputs=""):
            command.side_effect = [parents, changed, inputs]
            api.side_effect = [{"workflow_runs": [run]}, {"jobs": jobs if checks is None else checks}]
            return verified_merge("owner/repo", "merge", [item])

        self.assertTrue(reuse())
        self.assertTrue(reuse(list(reversed(jobs))))
        self.assertTrue(reuse([*jobs, dict(name="Release", conclusion="skipped")]))
        self.assertFalse(reuse(native))  # Native jobs alone cannot replace preflight.
        with patch.dict(preflight, conclusion="skipped"):
            self.assertFalse(reuse())
        self.assertFalse(reuse(parents="base"))
        self.assertFalse(reuse(parents="other head"))
        self.assertFalse(reuse(changed="src/audio.rs"))
        self.assertFalse(reuse(inputs="Cargo.lock"))
        with patch.dict(run, conclusion="failure"):
            self.assertFalse(reuse())

        with patch.dict(mac_package, name="Package macos-26"):
            self.assertFalse(reuse())
            with patch.dict(mac_test, name="Lint and test macos-26 (default)"):
                self.assertTrue(reuse())
        with patch.dict(mac_package, name="Package ubuntu-22.04"):
            with patch.dict(mac_test, name="Lint and test ubuntu-22.04 (default)"):
                self.assertFalse(reuse())
        for replacement in ("Package macos-15", "Lint and test windows-2025 (default)",
                            "Lint and test windows-2022 (portable)", "Lint and test macos-15 (portable)"):
            with self.subTest(replacement=replacement), patch.dict(portable, name=replacement):
                self.assertFalse(reuse())
        for extra in ("Package macos-26", "Lint and test ubuntu-24.04 (portable)"):
            with self.subTest(extra=extra):
                self.assertFalse(reuse([*jobs, native_job(extra)]))

        for job in native:
            with self.subTest(job=job["name"]):
                self.assertFalse(reuse([other for other in jobs if other is not job]))
                with patch.dict(job, steps=[]):
                    self.assertFalse(reuse())
                marker = job["steps"][0]
                for conclusion in ("skipped", "failure"):
                    with patch.dict(job, conclusion=conclusion):
                        self.assertFalse(reuse())
                    with patch.dict(marker, conclusion=conclusion):
                        self.assertFalse(reuse())
                for name in ("Warm cache for PR 7 on old", "Warm cache for PR 8 on base"):
                    with patch.dict(marker, name=name):
                        self.assertFalse(reuse())

    @patch.dict("os.environ", BEFORE="base")
    @patch("release.command")
    @patch("release.api")
    def test_packaging_inputs_require_full_builds(self, api, command):
        item = pr(7, "fix/branding")
        item.update(merged_at="today", merge_commit_sha="merge", base={"ref": "main"})
        item["head"].update(sha="head", repo={"full_name": "owner/repo"})

        for pathspec, changed in (
            (".github", ".github/workflows/build.yml"),
            ("packaging", "packaging/windows.iss"),
            ("Cargo.toml", "Cargo.toml"),
            ("Cargo.lock", "Cargo.lock"),
            (".cargo", ".cargo/config.toml"),
            ("tools", "tools/preflight.py"),
            ("build.rs", "build.rs"),
            ("Install.ps1", "Install.ps1"),
            ("assets/faderbird.rc", "assets/faderbird.rc"),
            ("assets/brand", "assets/brand/faderbird.png"),
        ):
            with self.subTest(changed=changed):
                command.side_effect = ["base head", "", changed]
                self.assertFalse(verified_merge("owner/repo", "merge", [item]))
                args = command.call_args.args
                self.assertEqual(args[:6], ("git", "diff", "--name-only", "base", "merge", "--"))
                self.assertIn(pathspec, args[6:])
                api.assert_not_called()

    def test_highest_bump_and_hidden_changes(self):
        prs = [pr(1, "docs/install"), pr(2, "fix/mic"), pr(3, "feat/mixer"),
               pr(4, "ci/build"), pr(5, "fix/hidden", "skip-changelog")]
        version, notes = plan("0.3.0", prs)
        self.assertEqual(version, "0.4.0")
        self.assertIn("(#2)", notes)
        self.assertIn("(#3)", notes)
        for number in [1, 4, 5]:
            self.assertNotIn(f"(#{number})", notes)
        self.assertEqual(plan("0.3.0", prs + [pr(6, "other", "release:major")])[0], "1.0.0")
        self.assertIsNone(plan("0.3.0", [pr(1, "feat/foo", "release:none")]))

    def test_manual_release_and_version_bounds(self):
        self.assertEqual(plan("0.3.0", [], "patch")[0], "0.3.1")
        self.assertEqual(plan("0.3.0", [pr(1, "fix/a")], "0.6.1")[0], "0.6.1")
        for choice in ["0.2.9", "0.3.0", "v0.3.1", "0.03.1", "0.3.1-rc.1", "0.3.65536"]:
            with self.assertRaises(ValueError):
                bump("0.3.0", choice)
        with self.assertRaises(ValueError):
            bump("0.3.65535", "patch")

    def test_render_matches_installers_and_only_bumps_our_package(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "packaging").mkdir()
            for name in FILES + ["packaging/release-template.md"]:
                shutil.copy(ROOT / name, root / name)
            old = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf8"))["package"]["version"]
            new = bump(old, "minor")
            lock = tomllib.loads((root / "Cargo.lock").read_text(encoding="utf8"))
            render(root, old, new, "A fix (#7)")
            for package in lock["package"]:
                if package["name"] == "faderbird":
                    package["version"] = new
            self.assertEqual(tomllib.loads((root / "Cargo.lock").read_text(encoding="utf8")), lock)
            notes = (root / "RELEASE.md").read_text(encoding="utf8")
            for suffix in ["windows-x64-setup.exe", "macos-arm64.pkg", "linux-amd64.deb"]:
                self.assertIn(f"Faderbird-{new}-{suffix}", notes)
            self.assertIn("A fix (#7)", notes)
            self.assertIn(f"compare/v{old}...v{new}", notes)
            path = root / "Cargo.toml"
            with path.open("a", encoding="utf8") as stream:
                stream.write('\n[dependencies.example]\nversion = "0.12.0"\n')
            render(root, new, "0.12.0", "Match a dependency")
            render(root, "0.12.0", "0.12.1", "Patch")
            manifest = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf8"))
            self.assertEqual(manifest["dependencies"]["example"]["version"], "0.12.0")

    @patch("release.api")
    def test_only_bot_release_merge_can_publish(self, api):
        item = pr(1, BRANCH)
        item.update(merged_at="today", merge_commit_sha="abc", base={"ref": "main"},
                    user={"login": "github-actions[bot]"})
        item["head"]["repo"] = {"full_name": "owner/repo"}
        item["head"]["sha"] = "generated"
        api.return_value = {"parents": [{"sha": "base"}]}

        def tag():
            return publication_tag("owner/repo", "abc", [item], "0.4.0")
        self.assertEqual(tag(), "v0.4.0")
        api.side_effect = [{"parents": [{"sha": "base"}]}, {"parents": [{"sha": "stale"}]}]
        with self.assertRaisesRegex(ValueError, "stale"):
            tag()
        for obj, field, value in [(item, "merge_commit_sha", "other"), (item, "merged_at", None),
                                  (item["head"], "ref", "feat/foo"), (item["user"], "login", "other"),
                                  (item["head"]["repo"], "full_name", "fork/repo")]:
            with self.subTest(field=field):
                original = obj[field]
                obj[field] = value
                self.assertIsNone(tag())
                obj[field] = original
