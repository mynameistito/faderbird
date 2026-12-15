"""Run the two ignored Windows VST3 tests with the locked crate's gain example."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
TESTS = ("dsp::tests::plugin_gain", "dsp::tests::external_insert")


def cargo(*args):
    print("+ cargo", *args, flush=True)
    result = subprocess.run(("cargo", *args), cwd=ROOT, stdout=subprocess.PIPE, timeout=300)
    if result.returncode and "--message-format=json" in args:
        for message in map(json.loads, result.stdout.splitlines()):
            if message["reason"] == "compiler-message":
                print(message["message"]["rendered"], file=sys.stderr)
    result.check_returncode()
    return result.stdout


def test_binary(package_id):
    output = cargo("test", "--frozen", "--bin", "faderbird", "--no-run", "--message-format=json")
    matches = [
        message["executable"]
        for message in map(json.loads, output.splitlines())
        if message["reason"] == "compiler-artifact"
        and message["package_id"] == package_id
        and message["target"]["kind"] == ["bin"]
        and message["target"]["name"] == "faderbird"
        and message["profile"]["test"] is True
    ]
    if len(matches) != 1:
        raise ValueError(f"Expected one faderbird test artifact, found {len(matches)}")
    binary = Path(matches[0] or "")
    if not binary.is_absolute() or not binary.is_file():
        raise ValueError(f"Missing faderbird test executable: {matches[0]!r}")
    return binary


def run_tests(binary, work, fixture):
    # plugin_gain uses a relative path, while external_insert reads the environment.
    result = subprocess.run(
        [binary, "--ignored", "--exact", "--test-threads", "1", "--color", "never", *TESTS],
        cwd=work,
        env={**os.environ, "FADERBIRD_TEST_VST3": str(fixture)},
        stdout=subprocess.PIPE,
        encoding="utf-8",
        timeout=60,
    )
    print(result.stdout, end="", flush=True)
    result.check_returncode()
    lines = result.stdout.splitlines()
    if not all(f"test {name} ... ok" in lines for name in TESTS) or not any(
        line.startswith("test result: ok. 2 passed;") for line in lines
    ):
        raise ValueError(f"Expected exactly two passing tests: {', '.join(TESTS)}")


def main():
    output = cargo(
        "metadata", "--frozen", "--format-version=1", "--filter-platform", "x86_64-pc-windows-msvc"
    )
    metadata = json.loads(output)
    manifests = [p["manifest_path"] for p in metadata["packages"] if p["name"] == "vst3"]
    if len(manifests) != 1:
        raise ValueError(f"Expected one locked vst3 package, found {len(manifests)}")

    with tempfile.TemporaryDirectory(prefix="faderbird-vst3-") as directory:
        work = Path(directory).resolve()
        cargo(
            "build", "--frozen", "--example", "gain",
            "--manifest-path", manifests[0], "--target-dir", work,
        )
        fixture = work / "target/plugin-test/gain.vst3"
        fixture.parent.mkdir(parents=True)
        shutil.copyfile(work / "debug/examples/gain.dll", fixture)

        run_tests(test_binary(metadata["resolve"]["root"]), work, fixture)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
        sys.exit(f"VST3 check failed. {error}")
