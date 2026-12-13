# VoxArc 0.2.0

- Balance mic, app and playback channels in the new Mixer. Choose an output to edit all of its sends together. Click **Tune** for detailed effects.
- Add Spotify from **+ App** during playback. Windows groups related audio helpers so a silent duplicate is less likely to hide the playing session.
- Unplugging a mic keeps other inputs live. VoxArc uses the configured backup or silence, then returns automatically when the original mic provides frames.
- Save and compare voice presets, inspect individual paths in Signal check and read EQ response and microphone status from the CLI or MCP.

## Choose a download

- **Windows x64** — run the setup executable, then open VoxArc from Start. The optional USBip driver is installed separately from Routing. Windows can change your default microphone when the virtual mic connects.
- **macOS on Apple silicon** — use the PKG to install VoxArc in Applications. The app is ad hoc signed and the installer is not notarized. Gatekeeper may block it.
- **Linux amd64** — the DEB targets Ubuntu 24.04. Install with `sudo apt install ./VoxArc-0.2.0-linux-amd64.deb`.

Check the downloaded file against SHA256SUMS. These private builds do not carry a publisher certificate. Close older VoxArc windows and CLI bridges before updating. The app starts in standby.

## Limitations

macOS and Linux audio support is experimental. Choose a 48 kHz device and a playback destination. VoxArc Mic, Windows application and speaker loopback, global push keys, system volume and NVIDIA Broadcast integration are Windows features. The virtual USB identity is a prototype. The Windows installer does not bundle the driver, NVIDIA software or VST3 effects.

See the [setup guide](https://github.com/mynameistito/voxarc#readme) and [third-party credits](https://github.com/mynameistito/voxarc/blob/main/THIRD_PARTY.md).
