from pathlib import Path
import shutil
import subprocess
import tempfile
import tomllib
import unittest
from unittest.mock import call, patch

from preflight import PACKAGES
from release import BRANCH, FILES, ROOT, bump, plan, prepare, publication_tag, render, verified_merge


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

    def published_release(self):
        names = [f"Faderbird-0.3.0-{suffix}" for suffix, _ in PACKAGES.values()]
        names.extend(["SHA256SUMS", "THIRD-PARTY-NOTICES.txt"])
        return dict(tag_name="v0.3.0", draft=False, published_at="2026-12-15T00:00:00Z",
                    assets=[dict(name=name, state="uploaded") for name in names])

    @patch("release.version_info", return_value="0.3.0")
    def test_prepare_waits_for_publication_and_explains_manual_recovery(self, version_info):
        release = self.published_release()
        tag = release["tag_name"]
        missing = subprocess.CalledProcessError(1, "gh", output='{"status":"404","message":"Not Found"}')
        cases = [
            ("no tag", "", None),
            ("tag only", tag, missing),
            ("draft", tag, dict(release, draft=True)),
            ("unpublished", tag, dict(release, published_at=None)),
            ("blank timestamp", tag, dict(release, published_at=" ")),
        ]
        for i, asset in enumerate(release["assets"]):
            others = release["assets"][:i] + release["assets"][i + 1:]
            cases.append((asset["name"], tag, dict(release, assets=others)))
            pending = dict(asset, state="starter")
            cases.append((asset["name"] + " pending", tag, dict(release, assets=others + [pending])))
        for reason, local, response in cases:
            for bump in ("", "patch"):
                with (
                    self.subTest(reason=reason, bump=bump),
                    patch.dict("os.environ", clear=True, GITHUB_REPOSITORY="owner/repo", BUMP=bump),
                    patch("release.command", side_effect=[local]) as command,
                    patch("release.api", side_effect=[response]) as api,
                    patch("release.render") as render_files,
                    patch("builtins.print") as output,
                ):
                    if bump:
                        with self.assertRaisesRegex(ValueError, r"manually push v0\.3\.0.*Never move"):
                            prepare()
                    else:
                        prepare()
                        output.assert_called_once_with("Waiting for v0.3.0 to publish with all release assets")
                    command.assert_called_once_with("git", "tag", "--list", tag)
                    if local:
                        api.assert_called_once_with(f"releases/tags/{tag}")
                    else:
                        api.assert_not_called()
                    render_files.assert_not_called()

    @patch.dict("os.environ", clear=True, GITHUB_REPOSITORY="owner/repo")
    @patch("release.version_info", return_value="0.3.0")
    def test_prepare_rejects_invalid_releases_and_propagates_errors(self, version_info):
        release = self.published_release()
        invalid = [
            None, [], {}, dict(release, tag_name="v0.3.1"), dict(release, draft=0),
            dict(release, published_at=True), dict(release, assets={}),
            dict(release, assets=release["assets"] + [None]),
            dict(release, assets=release["assets"] + [{"name": "extra"}]),
        ]
        invalid.extend({k: v for k, v in release.items() if k != field} for field in release)
        failures = [subprocess.CalledProcessError(1, "gh", output=output)
                    for output in ('{"status":"403"}', '{"status":500}', 'error 404', '')]
        for response in invalid + failures:
            with (
                self.subTest(response=response),
                patch("release.command", side_effect=["v0.3.0"]) as command,
                patch("release.api", side_effect=[response]) as api,
                patch("release.render") as render_files,
            ):
                with self.assertRaises(type(response) if isinstance(response, Exception) else ValueError):
                    prepare()
                command.assert_called_once_with("git", "tag", "--list", "v0.3.0")
                api.assert_called_once_with("releases/tags/v0.3.0")
                render_files.assert_not_called()

    @patch.dict("os.environ", clear=True, GITHUB_REPOSITORY="owner/repo")
    @patch("release.version_info", return_value="0.3.0")
    def test_prepare_continues_after_all_assets_are_uploaded(self, version_info):
        release = self.published_release()
        release["assets"].append(dict(name="extra", state="uploaded"))
        with (
            patch("release.command", side_effect=["v0.3.0", "", "", "base"]),
            patch("release.api", side_effect=[release, [], {"object": {"sha": "base"}}]),
            patch("release.render") as render_files,
            patch("builtins.print") as output,
        ):
            prepare()
            output.assert_called_once_with("No release needed")
            render_files.assert_not_called()

    def open_release_pr(self):
        return dict(number=42, user={"login": "github-actions[bot]"}, head={"sha": "old"},
                    state="open", html_url="https://example.test/pulls/42")

    @patch.dict("os.environ", clear=True, GITHUB_REPOSITORY="owner/repo")
    @patch("release.version_info", return_value="0.3.0")
    def test_prepare_refuses_stale_close_and_update_even_on_last_attempt(self, version_info):
        checks = [
            call("git", "tag", "--list", "v0.3.0"),
            call("git", "ls-remote", "--heads", "origin", f"refs/heads/{BRANCH}"),
            call("git", "fetch", "origin", BRANCH),
            call("git", "log", "-1", "--format=%B", "old"),
            call("git", "rev-list", "--first-parent", "v0.3.0..HEAD"),
            call("git", "rev-parse", "HEAD"),
        ]
        refresh = [call("git", "fetch", "--tags", "origin", "main"),
                   call("git", "switch", "--detach", "FETCH_HEAD")]
        for override in ("auto", "minor"):
            message = f"Prepare Faderbird 0.4.0\n\nBase: 0.3.0\nBump: {override}"
            commands = []
            responses = []
            for head, tip in [("a", "b"), ("b", "c"), ("c", "d")]:
                commands.extend(["v0.3.0", "old", "", message, "", head])
                responses.extend([self.published_release(), [self.open_release_pr()], {"object": {"sha": tip}}])
                if tip != "d":
                    commands.extend(["", ""])
            with (
                self.subTest(override=override),
                patch("release.command", side_effect=commands) as command,
                patch("release.api", side_effect=responses) as api,
                patch("release.render") as render_files,
            ):
                with self.assertRaisesRegex(ValueError, "main moved.*three attempts"):
                    prepare()
                self.assertEqual(command.call_args_list, (checks + refresh) * 2 + checks)
                self.assertEqual(api.call_args_list, [
                    call("releases/tags/v0.3.0"),
                    call(f"pulls?state=open&base=main&head=owner:{BRANCH}"),
                    call("git/ref/heads/main"),
                ] * 3)
                render_files.assert_not_called()

    @patch.dict("os.environ", clear=True, GITHUB_REPOSITORY="owner/repo")
    @patch("release.version_info", return_value="0.3.0")
    def test_prepare_replans_in_first_parent_order_and_keeps_override(self, version_info):
        bot = self.open_release_pr()
        message = "Prepare Faderbird 0.4.0\n\nBase: 0.3.0\nBump: minor"
        heads = iter(["a", "b", "c"])
        tips = iter(["b", "c", "c"])
        commits = iter(["a", "b\na", "c\nb\na"])

        def lookup(path, *args):
            if path == "releases/tags/v0.3.0":
                return self.published_release()
            if path == f"pulls?state=open&base=main&head=owner:{BRANCH}":
                return [bot]
            if path == "git/ref/heads/main":
                return {"object": {"sha": next(tips)}}
            if path == "pulls/42":
                return bot
            sha = {"commits/a/pulls": "a", "commits/b/pulls": "b", "commits/c/pulls": "c"}[path]
            item = pr({"a": 7, "b": 2, "c": 5}[sha], "fix/audio")
            item.update(merged_at="today", merge_commit_sha=sha, base={"ref": "main"})
            return [item]

        def run(*args):
            if args == ("git", "rev-parse", "HEAD"):
                return next(heads)
            if args == ("git", "rev-list", "--first-parent", "v0.3.0..HEAD"):
                return next(commits)
            return {
                ("git", "tag", "--list", "v0.3.0"): "v0.3.0",
                ("git", "ls-remote", "--heads", "origin", f"refs/heads/{BRANCH}"): "old",
                ("git", "log", "-1", "--format=%B", "old"): message,
            }.get(args, "")

        with (
            patch("release.command", side_effect=run) as command,
            patch("release.api", side_effect=lookup) as api,
            patch("release.render") as render_files,
            patch("builtins.print") as output,
        ):
            prepare()
            notes = "### Fixes and improvements\n\n- Change 5 (#5)\n- Change 2 (#2)\n- Change 7 (#7)"
            render_files.assert_called_once_with(ROOT, "0.3.0", "0.4.0", notes)
            self.assertEqual(api.call_args_list.count(call("git/ref/heads/main")), 3)
            self.assertEqual(command.call_args_list.count(call("git", "switch", "--detach", "FETCH_HEAD")), 2)
            self.assertEqual([c.args[-1] for c in command.call_args_list if "commit" in c.args], [message])
            self.assertEqual([c.args[:3] for c in api.call_args_list if "-X" in c.args],
                             [("pulls/42", "-X", "PATCH")])
            output.assert_called_once_with(bot["html_url"])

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
