import importlib.util
from pathlib import Path
import subprocess
import unittest
from unittest.mock import Mock, call, patch


spec = importlib.util.spec_from_file_location(
    "bridge", Path(__file__).resolve().parents[1] / "src/bin/pipewire.py"
)
bridge = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bridge)


class PipeWireTests(unittest.TestCase):
    @patch.object(bridge.select, "select", return_value=([], [], []))
    @patch.object(bridge, "pactl", side_effect=["desktop", "faderbird_mix"])
    def test_disconnect_missed_by_subscription(self, pactl, _select):
        app = Mock()
        app.poll.return_value = None
        with self.assertRaisesRegex(ValueError, "default output"):
            bridge.guard_output(None, app)
        self.assertEqual(pactl.call_count, 2)

    @patch.object(bridge, "pactl")
    def test_restore_respects_manual_moves_and_replaced_streams(self, pactl):
        original = {"client": 5, "sink": 2}
        for active in ({}, {1: {"client": 5, "sink": 4}}, {1: {"client": 6, "sink": 3}}):
            with patch.object(bridge, "streams", return_value=active):
                bridge.restore(1, original, 3)
        pactl.assert_not_called()
        with patch.object(bridge, "streams", return_value={1: {"client": 5, "sink": 3}}):
            bridge.restore(1, original, 3)
        pactl.assert_called_once_with("move-sink-input", "1", "2")

    @patch.object(bridge, "pactl", return_value="12\tmodule-null-sink\tsink_name=other")
    def test_does_not_unload_reused_module_id(self, pactl):
        bridge.unload("12", "module-null-sink", "sink_name=faderbird_apps")
        pactl.assert_called_once_with("list", "short", "modules")

    @patch.object(bridge, "devices", return_value=[])
    @patch.object(bridge, "pactl")
    def test_failed_mic_creation_unloads_sinks_in_reverse_order(self, pactl, _devices):
        modules = (
            "11\tmodule-null-sink\tsink_name=faderbird_apps rate=48000\n"
            "12\tmodule-null-sink\tsink_name=faderbird_mix rate=48000"
        )
        pactl.side_effect = [
            "PulseAudio (on PipeWire)", "desktop", "11", "12",
            subprocess.CalledProcessError(1, "pactl"), modules, "", modules, "",
        ]
        with self.assertRaises(subprocess.CalledProcessError):
            bridge.launch([])
        self.assertEqual(
            [c for c in pactl.call_args_list if c.args[0] == "unload-module"],
            [call("unload-module", "12"), call("unload-module", "11")],
        )

    @patch.object(bridge, "devices", return_value=[{"name": "faderbird_mic"}])
    @patch.object(bridge, "pactl", return_value="PulseAudio (on PipeWire)")
    def test_existing_session_is_untouched(self, pactl, _devices):
        with self.assertRaisesRegex(ValueError, "already exist"):
            bridge.launch([])
        pactl.assert_called_once_with("info")
