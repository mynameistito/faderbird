"""Exercise backend selection, release metadata and installer validation."""

from pathlib import Path
import struct
import tempfile
import unittest
from unittest.mock import call, patch

from preflight import PACKAGES, main, package_path, version_info


class BackendChecks(unittest.TestCase):
    def test_cli_runs_strict_checks_for_the_selected_backends(self):
        default_checks = [
            call("cargo", "clippy", "--locked", "--all-targets", "--", "-D", "warnings"),
            call("cargo", "test", "--locked"),
        ]
        portable_checks = [
            call(
                "cargo", "clippy", "--locked", "--all-targets", "--features", "portable", "--", "-D", "warnings"
            ),
            call("cargo", "test", "--locked", "--features", "portable"),
        ]
        for platform, arguments, expected in (
            ("win32", [], default_checks + portable_checks),
            ("win32", ["--test"], default_checks + portable_checks),
            ("win32", ["--test", "default"], default_checks),
            ("win32", ["--test", "portable"], portable_checks),
            ("linux", ["--test"], default_checks),
            ("darwin", ["--test", "default"], default_checks),
        ):
            with self.subTest(platform=platform, arguments=arguments):
                with (
                    patch("preflight.sys.platform", platform),
                    patch("preflight.sys.argv", ["preflight.py", *arguments]),
                    patch("preflight.version_info"),
                    patch("preflight.quick") as quick,
                    patch("preflight.run") as run,
                ):
                    main()
                self.assertEqual(quick.call_count, int(not arguments))
                self.assertEqual(run.call_args_list, expected)


class ReleaseGate(unittest.TestCase):
    def test_tag_and_release_notes_must_match_the_package(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            (root / "Cargo.toml").write_text('[package]\nversion = "0.12.0"\n', encoding="utf8")
            notes = root / "RELEASE.md"
            notes.write_text("# Faderbird 0.12.0\n", encoding="utf8")
            self.assertEqual(version_info(root, "v0.12.0"), "0.12.0")
            with self.assertRaisesRegex(ValueError, "tag"):
                version_info(root, "v0.2.0")
            notes.write_text("# Faderbird 0.1.0\n", encoding="utf8")
            with self.assertRaisesRegex(ValueError, "RELEASE.md"):
                version_info(root)

    def test_missing_empty_and_wrong_format_packages_fail(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            fixtures = {
                "Windows": b"MZ" + bytes(58) + struct.pack("<I", 64) + b"PE\0\0" + bytes(20),
                "macOS": struct.pack(">4sHHQQI", b"xar!", 28, 1, 20, 80, 1) + bytes(48),
                "Linux": b"!<arch>\n" + b"debian-binary".ljust(48) + b"4".ljust(10) + b"\x60\n2.0\ncontrol.tar",
            }
            for platform, (suffix, signature) in PACKAGES.items():
                with self.subTest(platform=platform):
                    path = root / f"Faderbird-1.2.3-{suffix}"
                    with self.assertRaises(FileNotFoundError):
                        package_path(root, "1.2.3", platform)
                    for data in (b"", b"<html>Not found</html>", signature, signature + b"x", signature + bytes(128)):
                        path.write_bytes(data)
                        with self.assertRaises(ValueError):
                            package_path(root, "1.2.3", platform)
                    path.write_bytes(fixtures[platform])
                    self.assertEqual(package_path(root, "1.2.3", platform), path)
