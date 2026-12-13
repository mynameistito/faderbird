"""Exercise the release gate with temporary metadata and broken downloads."""

from pathlib import Path
import tempfile
import unittest

from preflight import PACKAGES, package_path, version_info


class ReleaseGate(unittest.TestCase):
    def test_tag_and_release_notes_must_match_the_package(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            (root / "Cargo.toml").write_text('[package]\nversion = "0.12.0"\n', encoding="utf8")
            notes = root / "RELEASE.md"
            notes.write_text("# VoxArc 0.12.0\n", encoding="utf8")
            self.assertEqual(version_info(root, "v0.12.0"), "0.12.0")
            with self.assertRaisesRegex(ValueError, "tag"):
                version_info(root, "v0.2.0")
            notes.write_text("# VoxArc 0.1.0\n", encoding="utf8")
            with self.assertRaisesRegex(ValueError, "RELEASE.md"):
                version_info(root)

    def test_missing_empty_and_wrong_format_packages_fail(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            for platform, (suffix, signature) in PACKAGES.items():
                with self.subTest(platform=platform):
                    path = root / f"VoxArc-1.2.3-{suffix}"
                    with self.assertRaises(FileNotFoundError):
                        package_path(root, "1.2.3", platform)
                    for data in (b"", b"<html>Not found</html>", signature):
                        path.write_bytes(data)
                        with self.assertRaises(ValueError):
                            package_path(root, "1.2.3", platform)
                    path.write_bytes(signature + b"payload")
                    self.assertEqual(package_path(root, "1.2.3", platform), path)
