# Faderbird 0.11.0

> [!IMPORTANT]
> These installers have no publisher certificate. The Mac app is ad hoc signed and the PKG is unnotarized. SmartScreen or Gatekeeper may block installation. The Windows virtual microphone still uses a prototype USB identity. This release has automated audio and packaging tests, but live hardware and call apps have not been verified for 0.11.0. A full distribution license review is still pending.

## What changed since 0.10.0

### New features

- feat: switch Faderbird branding to blood red (#104)

### Fixes and improvements

- chore: show GitHub Sponsors on the project page (#109)

## Upgrading and recovery

End your call before upgrading.

**Moving from VoxArc** — Download the Faderbird installer manually. VoxArc’s updater looks for the old filenames. Disable launch at sign-in, quit VoxArc and its CLI bridges, then uninstall the old app before installing Faderbird. Keep your settings folder. Faderbird reads the same sessions, profiles and MCP settings. Install the new `faderbird` command in Settings, update scripts and MCP launch paths, and select **Faderbird Mic** again in your call app. The routing ID remains `voxarc:mic`.

**Already using Faderbird** — Open **Settings → About → Check for updates** or quit the app and run the latest installer.

First launch starts in standby. A previously running mix can resume automatically. Choose **Stop mix** before quitting to stay in standby. Check your routes, add app audio again and enable any VST3 inserts you want to use. Profiles exclude app channels, A/B comparisons and NVIDIA Broadcast settings.

If a saved session is unreadable or contains duplicate device IDs, Faderbird pauses autosave. Stop the mix and wait for standby. Repair the file and choose **Retry load**, or use **Back up & replace** to preserve the original before saving the current mix.

## Choose a download

Compare the installer’s SHA-256 hash with the matching entry in `SHA256SUMS`.

- **Windows x64** — run `Faderbird-0.11.0-windows-x64-setup.exe`. The optional USBip driver installs separately in Routing. Finish calls and USB transfers first. Windows may change its default microphone.
- **macOS on Apple silicon** — open `Faderbird-0.11.0-macos-arm64.pkg` and allow microphone access.
- **Ubuntu 24.04 amd64** — run `sudo apt install ./Faderbird-0.11.0-linux-amd64.deb`.

Audio on macOS and Linux is experimental. Choose a 48 kHz device and a playback destination. Faderbird Mic, app and speaker capture, global push keys, system volume and NVIDIA Broadcast integration require Windows.

[Setup guide](https://github.com/mynameistito/faderbird#readme) · [Changes since 0.10.0](https://github.com/mynameistito/faderbird/compare/v0.10.0...v0.11.0) · [Third-party credits](https://github.com/mynameistito/faderbird/blob/v0.11.0/THIRD_PARTY.md)
