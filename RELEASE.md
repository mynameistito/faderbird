# VoxArc 0.2.0

- Choose an output in **Mixer** to line up faders and balance its sends. Open **Tune** for individual effects.
- Add Spotify from **+ App**. Use **Show paused** to set up a player before the music starts.
- Unplugging a mic keeps other inputs live. VoxArc switches back when the mic reconnects.
- Check for updates from **About**. Verify the download while mixing and choose when to install.
- Save and compare voice presets, inspect individual paths in Signal check and read EQ response and microphone status from the CLI or MCP.
- Keep mixing when a secondary monitor goes offline. VoxArc reconnects the same endpoint and pauses inputs that depend on a missing echo reference.

## Choose a download

- **Windows x64** — run the setup executable, then open VoxArc from Start. The optional USBip driver is installed separately from Routing. Windows can change your default microphone when the virtual mic connects.
- **macOS on Apple silicon** — use the PKG to install VoxArc in Applications. The app is ad hoc signed and the installer is not notarized. Gatekeeper may block it.
- **Linux amd64** — the DEB targets Ubuntu 24.04. Install with `sudo apt install ./VoxArc-0.2.0-linux-amd64.deb`.

Check the downloaded file against SHA256SUMS. These private builds do not carry a publisher certificate. Close older VoxArc windows before a manual upgrade. The app starts in standby. Re-add app audio after restart. In-app updates from the private repository use your [GitHub CLI login](https://cli.github.com/manual/gh_auth_login).

## Limitations

macOS and Linux audio support is experimental. Choose a 48 kHz device and a playback destination. VoxArc Mic, Windows application and speaker loopback, global push keys, system volume and NVIDIA Broadcast integration are Windows features. The virtual USB identity is a prototype. The Windows installer does not bundle the driver, NVIDIA software or VST3 effects.

See the [setup guide](https://github.com/mynameistito/voxarc#readme) and [third-party credits](https://github.com/mynameistito/voxarc/blob/main/THIRD_PARTY.md).
