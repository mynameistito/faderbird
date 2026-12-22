from pathlib import Path
import shutil
import subprocess
import tempfile
import tomllib
import unittest
from unittest.mock import call, patch

from preflight import PACKAGES
from release import BRANCH, FILES, ROOT, bump, plan, prepare, publication_tag, render, verified_merge, version_only_preview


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
        mac_test = native_job("Lint and test macos-15 (all)")
        windows = native_job("Lint and test windows-2025 (all)")
        native = [
            native_job("Package windows-2025"),
            mac_package,
            native_job("Package ubuntu-24.04"),
            windows,
            mac_test,
            native_job("Lint and test ubuntu-24.04 (all)"),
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
            with patch.dict(mac_test, name="Lint and test macos-26 (all)"):
                self.assertTrue(reuse())
        with patch.dict(mac_package, name="Package ubuntu-22.04"):
            with patch.dict(mac_test, name="Lint and test ubuntu-22.04 (all)"):
                self.assertFalse(reuse())
        for replacement in ("Package macos-15", "Lint and test windows-2025 (default)",
                            "Lint and test windows-2022 (portable)", "Lint and test macos-15 (portable)"):
            with self.subTest(replacement=replacement), patch.dict(windows, name=replacement):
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

    def published_release(self, version="0.3.0"):
        assets = [dict(name=f"Faderbird-{version}-{suffix}", state="uploaded", id=i,
                       size=8_000_000, digest="sha256:" + "0123456789abcdef" * 4)
                  for i, (suffix, _) in enumerate(PACKAGES.values(), 101)]
        assets.extend([
            dict(name="SHA256SUMS", state="uploaded", id=201, size=306, digest=None),
            dict(name="THIRD-PARTY-NOTICES.txt", state="uploaded", id=202, size=600_000, digest=None),
        ])
        return dict(tag_name=f"v{version}", draft=False, prerelease=False,
                    published_at="2026-12-15T00:00:00Z", assets=assets)

    def assert_waits(self, response, *expected, local="v0.3.0", pages=()):
        for bump in ("", "patch"):
            with (
                self.subTest(bump=bump, expected=expected),
                patch.dict("os.environ", clear=True, GITHUB_REPOSITORY="owner/repo", BUMP=bump),
                patch("release.version_info", return_value="0.3.0"),
                patch("release.command", side_effect=[local]) as command,
                patch("release.api", side_effect=[response, *pages]) as api,
                patch("release.render") as render_files,
                patch("builtins.print") as output,
            ):
                if bump:
                    with self.assertRaises(ValueError) as error:
                        prepare()
                    message = str(error.exception)
                else:
                    prepare()
                    output.assert_called_once()
                    message = output.call_args.args[0]
                    self.assertIn("Waiting for v0.3.0", message)
                for text in (*expected, "rerun Prepare release"):
                    self.assertIn(text, message)
                self.assertNotIn("rerun the failed Desktop builds", message)
                command.assert_called_once_with("git", "tag", "--list", "v0.3.0")
                if local:
                    self.assertNotIn("push", message)
                    calls = [call("releases/tags/v0.3.0")]
                    calls.extend(call(f"releases?per_page=100&page={i}") for i in range(1, len(pages) + 1))
                    self.assertEqual(api.call_args_list, calls)
                else:
                    api.assert_not_called()
                render_files.assert_not_called()

    def test_prepare_waits_for_publication_and_explains_manual_recovery(self):
        release = self.published_release()
        missing = subprocess.CalledProcessError(1, "gh", output='{"status":"404","message":"Not Found"}')
        self.assert_waits(None, "Tag v0.3.0 is missing", "manually push v0.3.0", "Never move", local="")
        self.assert_waits(missing, "Tag v0.3.0 is awaiting publication", pages=([],))
        draft = dict(release, draft=True, published_at=None)
        self.assert_waits(draft, "is a draft", "publish it")
        self.assert_waits(missing, "v0.3.0 is a draft", "publish it", pages=([draft],))
        self.assert_waits(dict(release, prerelease=True), "is a prerelease", "mark the release as stable")
        for timestamp in (None, "", " "):
            self.assert_waits(dict(release, published_at=timestamp), "is awaiting publication")

    def test_prepare_stops_at_the_exact_tag_and_checks_draft_uploads(self):
        missing = subprocess.CalledProcessError(1, "gh", output='{"status":404}')
        other = self.published_release("0.3.0-rc1")
        self.assert_waits(missing, "Tag v0.3.0 is awaiting publication", pages=([other],))
        first = [{"tag_name": f"v0.4.{i}"} for i in range(100)]
        self.assert_waits(missing, "Tag v0.3.0 is awaiting publication", pages=(first, []))
        draft = dict(self.published_release(), draft=True, published_at=None)
        installer = draft["assets"][0]
        installer["digest"] = None
        second = [other, draft, *first[2:]]
        self.assert_waits(missing, "v0.3.0 is a draft", "publish it",
                          f"{installer['name']} (invalid SHA-256 digest)", pages=(first, second))

    @patch.dict("os.environ", clear=True, GITHUB_REPOSITORY="owner/repo")
    @patch("release.version_info", return_value="0.3.0")
    def test_prepare_propagates_release_list_errors(self, version_info):
        missing = subprocess.CalledProcessError(1, "gh", output='{"status":"404"}')
        failures = [subprocess.CalledProcessError(1, "gh", output=body)
                    for body in ('{"status":404}', '{"status":503}')]
        invalid = [None, {}, [None], [{}], [{"tag_name": 3}], [{"tag_name": " "}], [{"tag_name": "v0.3.0"}]]
        for page in invalid + failures:
            with (
                self.subTest(page=page),
                patch("release.command", side_effect=["v0.3.0"]) as command,
                patch("release.api", side_effect=[missing, page]) as api,
                patch("release.render") as render_files,
            ):
                with self.assertRaises(type(page) if isinstance(page, Exception) else ValueError) as error:
                    prepare()
                if isinstance(page, Exception):
                    self.assertIs(error.exception, page)
                command.assert_called_once_with("git", "tag", "--list", "v0.3.0")
                self.assertEqual(api.call_args_list, [
                    call("releases/tags/v0.3.0"), call("releases?per_page=100&page=1"),
                ])
                render_files.assert_not_called()

    def test_prepare_names_incomplete_uploads_on_the_existing_release(self):
        release = self.published_release()
        guidance = "Restore or complete verified uploads on the existing release v0.3.0"
        for i, asset in enumerate(release["assets"]):
            others = release["assets"][:i] + release["assets"][i + 1:]
            self.assert_waits(dict(release, assets=others), guidance, f"{asset['name']} (missing)")
            pending = dict(asset, state="starter")
            self.assert_waits(dict(release, assets=others + [pending]), guidance,
                              f"{asset['name']} (upload pending)")
        self.assert_waits(dict(release, assets=[]), guidance, *(asset["name"] for asset in release["assets"]))

    def test_prepare_requires_one_updater_compatible_installer_per_platform(self):
        release = self.published_release()
        invalid = {
            "id": (None, 0, -1, 2**64, True, 1.0, "1"),
            "size": (None, 1023, 512 * 1024 * 1024 + 1, True, 1024.0, "1024"),
            "digest": (None, 42, "sha256:" + "a" * 63, "sha256:" + "a" * 65,
                       "SHA256:" + "a" * 64, "sha256:" + "g" * 64, "sha256:" + "\uff11" * 64),
        }
        for asset in release["assets"][:len(PACKAGES)]:
            name = asset["name"]
            for field, values in invalid.items():
                with patch.dict(asset):
                    del asset[field]
                    self.assert_waits(release, f"{name} (invalid")
                for value in values:
                    with self.subTest(name=name, field=field, value=value), patch.dict(asset, {field: value}):
                        self.assert_waits(release, f"{name} (invalid", "verified uploads on the existing release")
            for state in ("uploaded", "starter"):
                duplicate = dict(asset, id=999, state=state)
                self.assert_waits(dict(release, assets=release["assets"] + [duplicate]),
                                  f"{name} (duplicate installer", "keep one verified copy")

    @patch.dict("os.environ", clear=True, GITHUB_REPOSITORY="owner/repo")
    @patch("release.version_info", return_value="0.3.0")
    def test_prepare_rejects_invalid_releases_and_propagates_errors(self, version_info):
        release = self.published_release()
        invalid = [
            None, [], {}, dict(release, tag_name="v0.3.1"), dict(release, draft=0),
            dict(release, prerelease=0), dict(release, prerelease="false"),
            dict(release, published_at=True), dict(release, assets={}),
            dict(release, assets=release["assets"] + [None]),
            dict(release, assets=release["assets"] + [{"name": "extra"}]),
        ]
        invalid.extend({k: v for k, v in release.items() if k != field} for field in release)
        failures = [subprocess.CalledProcessError(1, "gh", output=output)
                    for output in ('{"status":"403"}', '{"status":500}', '{"status":404.0}',
                                   '{"message":"404"}', 'error 404', '')]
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
    def test_prepare_resumes_after_restoring_an_installer_at_the_metadata_limits(self, version_info):
        release = self.published_release()
        restored = release["assets"].pop(0)
        self.assert_waits(release, f"{restored['name']} (missing)")
        restored.update(id=1, size=1024, digest="sha256:" + "ABCDEF09" * 8)
        release["assets"][0].update(id=2**64 - 1, size=512 * 1024 * 1024)
        release["assets"].extend([restored, dict(name="extra", id=99, size=20, state="uploaded", digest=None)])
        missing = subprocess.CalledProcessError(1, "gh", output='{"status":404}')
        for lookup in ([release], [missing, [release]]):
            with (
                self.subTest(via_list=len(lookup) == 2),
                patch("release.command", side_effect=["v0.3.0", "", "", "base"]),
                patch("release.api", side_effect=[*lookup, [], {"object": {"sha": "base"}}]),
                patch("release.render") as render_files,
                patch("builtins.print") as output,
            ):
                prepare()
                output.assert_called_once_with("No release needed")
                render_files.assert_not_called()

    @patch.dict("os.environ", clear=True, GITHUB_REPOSITORY="owner/repo")
    def test_prepare_rechecks_the_new_release_after_refreshing_main(self):
        new = self.published_release("0.4.0")
        new["assets"][0]["digest"] = None
        responses = [self.published_release(), [], {"object": {"sha": "b"}}, new]
        with (
            patch("release.version_info", side_effect=["0.3.0", "0.4.0"]),
            patch("release.command", side_effect=["v0.3.0", "", "", "a", "", "", "v0.4.0"]) as command,
            patch("release.api", side_effect=responses) as api,
            patch("release.render") as render_files,
            patch("builtins.print") as output,
        ):
            prepare()
            self.assertEqual(command.call_args_list[-3:], [
                call("git", "fetch", "--tags", "origin", "main"),
                call("git", "switch", "--detach", "FETCH_HEAD"),
                call("git", "tag", "--list", "v0.4.0"),
            ])
            api.assert_called_with("releases/tags/v0.4.0")
            self.assertIn(new["assets"][0]["name"], output.call_args.args[0])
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

    def test_preview_requires_only_generated_version_edits(self):
        def show(args, cwd):
            return (ROOT / args[-1].removeprefix("HEAD^1:")).read_bytes()

        with (
            tempfile.TemporaryDirectory() as tmp,
            patch("release.ROOT", Path(tmp)),
            patch("release.command", return_value="\n".join(FILES)) as diff,
            patch("release.subprocess.check_output", side_effect=show),
        ):
            root = Path(tmp)
            (root / "packaging").mkdir()
            for name in FILES + ["packaging/release-template.md"]:
                shutil.copy(ROOT / name, root / name)
            old = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf8"))["package"]["version"]
            render(root, old, bump(old, "minor"), "Change (#1)")
            self.assertTrue(version_only_preview())
            diff.return_value += "\nsrc/main.rs"
            self.assertFalse(version_only_preview())
            diff.return_value = "\n".join(FILES)
            with (root / "Cargo.toml").open("a", encoding="utf8") as stream:
                stream.write('\n[dependencies.example]\nversion = "1"\n')
            self.assertFalse(version_only_preview())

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
