VoxArc 0.1.0 is the first private desktop release. It includes per-source DSP, independent output mixes, a live signal check, optional VST3 processing, a searchable software inventory, MCP and voxarcctl.

## Choose a download

- **Windows x64** — run the setup executable, then open VoxArc from Start. The optional USBip driver is installed separately from Routing. Windows can change your default microphone when the virtual mic connects.
- **macOS on Apple silicon** — use the PKG to install VoxArc in Applications. The app is ad hoc signed and the installer is not notarized. Gatekeeper may block it.
- **Linux amd64** — the DEB targets Ubuntu 24.04. Install with `sudo apt install ./VoxArc-0.1.0-linux-amd64.deb`.

Check the downloaded file against SHA256SUMS. These private builds do not carry a publisher certificate. Close older VoxArc windows and CLI bridges before updating. The app starts in standby.

## Limitations

macOS and Linux audio support is experimental. Choose a 48 kHz device and a playback destination. VoxArc Mic, Windows application and speaker loopback, global push keys, system volume and NVIDIA Broadcast integration are Windows features. The virtual USB identity is a prototype. The Windows installer does not bundle the driver, NVIDIA software or VST3 effects.

See the [setup guide](https://github.com/mynameistito/voxarc#readme) and [third-party credits](https://github.com/mynameistito/voxarc/blob/main/THIRD_PARTY.md).
