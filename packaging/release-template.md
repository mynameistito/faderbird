# VoxArc {version}

> [!IMPORTANT]
> These installers have no publisher certificate. The Mac app is ad hoc signed and the PKG is unnotarized. SmartScreen or Gatekeeper may block installation. The Windows virtual microphone still uses a prototype USB identity. This release has automated audio and packaging tests, but live hardware and call apps have not been verified for {version}. A full distribution license review is still pending.

## What changed since {previous}

{changes}

## Upgrading and recovery

End your call before upgrading.

- **0.4.1 and later** — Open **Settings → About → Check for updates**.
- **0.2.0 through 0.4.0** — Open **About → Check for updates**.
- **0.1.0 or any manual upgrade** — Download the installer for your system below, quit VoxArc and any CLI bridges, then run the installer. On Windows, use **Quit VoxArc** in **Settings → General** if closing the window sends it to the tray.

The app opens in standby. Check your routes, add app audio again and enable any VST3 inserts you want to use. Profiles exclude app channels, A/B comparisons and NVIDIA Broadcast settings.

If a saved session is unreadable or contains duplicate device IDs, VoxArc pauses autosave. Stop the mix and wait for standby. Repair the file and choose **Retry load**, or use **Back up & replace** to preserve the original before saving the current mix.

## Choose a download

Compare the installer’s SHA-256 hash with the matching entry in `SHA256SUMS`.

- **Windows x64** — run `VoxArc-{version}-windows-x64-setup.exe`. The optional USBip driver installs separately in Routing. Finish calls and USB transfers first. Windows may change its default microphone.
- **macOS on Apple silicon** — open `VoxArc-{version}-macos-arm64.pkg` and allow microphone access.
- **Ubuntu 24.04 amd64** — run `sudo apt install ./VoxArc-{version}-linux-amd64.deb`.

Audio on macOS and Linux is experimental. Choose a 48 kHz device and a playback destination. VoxArc Mic, app and speaker capture, global push keys, system volume and NVIDIA Broadcast integration require Windows.

[Setup guide](https://github.com/mynameistito/voxarc#readme) · [Changes since {previous}](https://github.com/mynameistito/voxarc/compare/v{previous}...v{version}) · [Third-party credits](https://github.com/mynameistito/voxarc/blob/v{version}/THIRD_PARTY.md)
