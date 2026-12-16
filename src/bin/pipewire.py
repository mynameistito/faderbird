#!/usr/bin/python3 -I
"""Opt-in Linux bridge between PipeWire-Pulse and Faderbird's ALSA mixer."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import select
import signal
import subprocess
import sys
import tempfile
import time


# ALSA hint IOIDs keep the two one-way PCMs in the right CPAL pickers.
CONFIG = """
pcm.faderbird_apps {
    type asym
    capture.pcm { type pulse device "faderbird_apps.monitor" }
    hint { show on description "Faderbird Apps|IOIDInput" }
}
pcm.faderbird_mix {
    type asym
    playback.pcm { type pulse device "faderbird_mix" }
    hint { show on description "Faderbird Mix|IOIDOutput" }
}
"""


def pactl(*args):
    return subprocess.check_output(
        ["pactl", *args], text=True, env=dict(os.environ, LC_ALL="C.UTF-8"), timeout=5
    ).strip()


def devices(kind):
    return json.loads(pactl("-f", "json", "list", kind))


def streams():
    return {s["index"]: s for s in devices("sink-inputs")}


def cleanup(action, *args):
    try:
        action(*args)
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        print(f"PipeWire cleanup failed: {error}", file=sys.stderr)


def unload(index, name, target):
    # Module IDs can be reused after a server restart.
    for line in pactl("list", "short", "modules").splitlines():
        fields = line.split("\t")
        if len(fields) >= 3 and fields[:2] == [index, name] and target in fields[2].split():
            pactl("unload-module", index)
            return


def restore(index, original, apps):
    current = streams().get(index)
    if current and current["sink"] == apps and current["client"] == original["client"]:
        pactl("move-sink-input", str(index), str(original["sink"]))


def guard_output(events, app):
    # Subscription startup can miss a headset disconnect. Recheck even in silence.
    while app.poll() is None:
        if pactl("get-default-sink") in {"faderbird_apps", "faderbird_mix"}:
            raise ValueError("Bridge became the default output. Closing Faderbird.")
        deadline = time.monotonic() + 1
        while (remaining := deadline - time.monotonic()) > 0 and select.select([events], [], [], remaining)[0]:
            batch = events.read1(65536)
            if not batch:
                raise ValueError("Lost the PipeWire subscription. Closing Faderbird.")
            if b" on server " in batch:
                break
    return app.returncode


def launch(selected):
    if "PipeWire" not in pactl("info"):
        raise ValueError("Start pipewire-pulse in your desktop session first.")
    names = {d["name"] for kind in ("sinks", "sources") for d in devices(kind)}
    if names & {"faderbird_apps", "faderbird_mix", "faderbird_mic"}:
        raise ValueError("Faderbird PipeWire devices already exist. Close the previous session.")
    default = pactl("get-default-sink")
    # Without another sink, PipeWire can route all desktop audio into the bridge.
    if not default or default == "auto_null":
        raise ValueError("Connect a playback device before starting Faderbird.")
    active = streams()
    if not set(selected) <= active.keys():
        raise ValueError("A playback stream disappeared. Run faderbird-pipewire list again.")

    with ExitStack() as stack:
        def load(name, target, *args):
            index = pactl("load-module", name, target, *args)
            stack.callback(cleanup, unload, index, name, target)

        for suffix in ("apps", "mix"):
            load("module-null-sink", f"sink_name=faderbird_{suffix}",
                 f"sink_properties='device.description=Faderbird_{suffix} priority.session=0 node.virtual=true'",
                 "rate=48000", "channels=2")
        load("module-remap-source", "source_name=faderbird_mic",
             "master=faderbird_mix.monitor",
             "source_properties='device.description=Faderbird_Mic priority.session=0'")
        sinks = {s["name"]: s["index"] for s in devices("sinks")}
        if not {"faderbird_apps", "faderbird_mix"} <= sinks.keys() or not any(
            s["name"] == "faderbird_mic" for s in devices("sources")
        ):
            raise ValueError("PipeWire did not create the requested devices.")
        if pactl("get-default-sink") != default:
            raise ValueError("Default playback device changed. Check your audio settings.")
        apps = sinks["faderbird_apps"]
        for index in dict.fromkeys(selected):
            pactl("move-sink-input", str(index), "faderbird_apps")
            stack.callback(cleanup, restore, index, active[index], apps)

        folder = stack.enter_context(tempfile.TemporaryDirectory())
        config = Path(folder) / "alsa.conf"
        config.write_text(CONFIG, encoding="utf8")
        binary = Path(__file__).resolve().with_name("faderbird")
        base = os.environ.get("ALSA_CONFIG_PATH") or "/usr/share/alsa/alsa.conf"
        env = dict(os.environ, ALSA_CONFIG_PATH=f"{base}:{config}")
        monitor = stack.enter_context(subprocess.Popen(
            ["pactl", "subscribe"], stdout=subprocess.PIPE,
            env=dict(os.environ, LC_ALL="C.UTF-8"),
        ))
        stack.callback(monitor.terminate)
        app = stack.enter_context(subprocess.Popen([binary], env=env))
        stack.callback(app.terminate)
        return guard_output(monitor.stdout, app)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("list", help="show current playback stream IDs and volumes")
    volume = commands.add_parser("volume", help="change a stream's system volume")
    volume.add_argument("stream", type=int)
    volume.add_argument("percent", type=int, metavar="0-100")
    start = commands.add_parser("run", help="launch with a virtual mic and optional app streams")
    start.add_argument("streams", type=int, nargs="*")
    args = parser.parse_args()
    if args.command == "list":
        for index, stream in streams().items():
            props = stream["properties"]
            levels = ",".join(v["value_percent"] for v in stream["volume"].values())
            print(index, levels, props.get("application.name", "?"), props.get("media.name", ""))
    elif args.command == "volume":
        if not 0 <= args.percent <= 100 or args.stream not in streams():
            parser.error("choose an active stream ID and a volume from 0 to 100")
        pactl("set-sink-input-volume", str(args.stream), f"{args.percent}%")
    else:
        return launch(args.streams)


if __name__ == "__main__":
    def stop(signum, _frame):
        sys.exit(128 + signum)

    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGHUP, stop)
    try:
        sys.exit(main())
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        sys.exit(f"faderbird-pipewire: {error}")
