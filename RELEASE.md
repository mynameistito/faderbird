# Faderbird 0.7.1

> [!IMPORTANT]
> These installers have no publisher certificate. The Mac app is ad hoc signed and the PKG is unnotarized. SmartScreen or Gatekeeper may block installation. The Windows virtual microphone still uses a prototype USB identity. This release has automated audio and packaging tests, but live hardware and call apps have not been verified for 0.7.1. A full distribution license review is still pending.

## What changed since 0.7.0

### Fixes and improvements

- fix: keep audio routes, session recovery and desktop controls in sync (#88)
- audio: reduce mixer and meter costs and recover cleanly from bad samples (#87)
- fix: show the Faderbird logo without the dark tile (#82)
- Vectorize stereo send accumulation using contiguous slices (#69)
- Reuse microphone and meter checks within each routing view (#67)
- Clear inaudible recursive DSP state as effects decay (#68)

## Upgrading and recovery

End your call before upgrading.

**Moving from VoxArc** — Download the Faderbird installer manually. VoxArc’s updater looks for the old filenames. Disable launch at sign-in, quit VoxArc and its CLI bridges, then uninstall the old app before installing Faderbird. Keep your settings folder. Faderbird reads the same sessions, profiles and MCP settings. Install the new `faderbird` command in Settings, update scripts and MCP launch paths, and select **Faderbird Mic** again in your call app. The routing ID remains `voxarc:mic`.

**Already using Faderbird** — Open **Settings → About → Check for updates** or quit the app and run the latest installer.

The app opens in standby. Check your routes, add app audio again and enable any VST3 inserts you want to use. Profiles exclude app channels, A/B comparisons and NVIDIA Broadcast settings.

If a saved session is unreadable or contains duplicate device IDs, Faderbird pauses autosave. Stop the mix and wait for standby. Repair the file and choose **Retry load**, or use **Back up & replace** to preserve the original before saving the current mix.

## Choose a download

Compare the installer’s SHA-256 hash with the matching entry in `SHA256SUMS`.

- **Windows x64** — run `Faderbird-0.7.1-windows-x64-setup.exe`. The optional USBip driver installs separately in Routing. Finish calls and USB transfers first. Windows may change its default microphone.
- **macOS on Apple silicon** — open `Faderbird-0.7.1-macos-arm64.pkg` and allow microphone access.
- **Ubuntu 24.04 amd64** — run `sudo apt install ./Faderbird-0.7.1-linux-amd64.deb`.

Audio on macOS and Linux is experimental. Choose a 48 kHz device and a playback destination. Faderbird Mic, app and speaker capture, global push keys, system volume and NVIDIA Broadcast integration require Windows.

[Setup guide](https://github.com/mynameistito/faderbird#readme) · [Changes since 0.7.0](https://github.com/mynameistito/faderbird/compare/v0.7.0...v0.7.1) · [Third-party credits](https://github.com/mynameistito/faderbird/blob/v0.7.1/THIRD_PARTY.md)
