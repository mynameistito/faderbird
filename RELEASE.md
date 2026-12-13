# VoxArc 0.3.0

Save separate mixes for calls and streaming, try voice presets without losing your tuning, and find out why a microphone is silent.

> [!IMPORTANT]
> These installers have no publisher certificate. The Mac app is ad hoc signed and the PKG is unnotarized. SmartScreen or Gatekeeper may block installation. The Windows virtual microphone still uses a prototype USB identity. This release has automated audio and packaging tests, but live hardware and call apps have not been verified for 0.3.0. A full distribution license review is still pending.

## What changed since 0.2.0

- **Mixer → First call** walks you through choosing a mic, routing it, and checking the signal. You decide when to unmute and start the mix.
- **Signal check → Why silent?** shows what is blocking the selected route and takes you to the relevant control. **Run self-test** checks seven parts of the audio engine offline. You can also run `voxarc --self-test`.
- **Mixer → Profiles** saves a named mix, including its effects, hotkeys, destinations and send levels. Stop the mix to review missing devices and recall a profile. VST3 inserts load bypassed after recall. Save the current setup first if you want to return to it.
- **Tune → Presets** lets you preview several sounds, then **Keep** one or **Revert** to your original tuning. While mixing, listeners on active sends can hear the preview.
- **Tune → Edit → Replace source** lets you swap a disconnected mic or restarted app in standby. Tuning and levels stay in place. Sends stay off unless you explicitly restore them.
- **Routing** now lets you set levels before enabling a send and find paused apps on Windows. Device refresh runs separately from plug-in scans. Controls stay bound to the original device when the list changes.

## Upgrading and recovery

Use **About → Check for updates** or close VoxArc before running a downloaded installer. The app opens in standby. Check your routes, add app audio again and enable any VST3 inserts you want to use. Profiles exclude app channels, A/B comparisons and NVIDIA Broadcast settings.

If a saved session is unreadable or contains duplicate device IDs, VoxArc pauses autosave. Stop the mix and wait for standby. Repair the file and choose **Retry load**, or use **Back up & replace** to preserve the original before saving the current mix.

## Choose a download

Compare the installer’s SHA-256 hash with the matching entry in `SHA256SUMS`.

- **Windows x64** — run `VoxArc-0.3.0-windows-x64-setup.exe`. The optional USBip driver installs separately in Routing. Finish calls and USB transfers first. Windows may change its default microphone.
- **macOS on Apple silicon** — open `VoxArc-0.3.0-macos-arm64.pkg` and allow microphone access.
- **Ubuntu 24.04 amd64** — run `sudo apt install ./VoxArc-0.3.0-linux-amd64.deb`.

Audio on macOS and Linux is experimental. Choose a 48 kHz device and a playback destination. VoxArc Mic, app and speaker capture, global push keys, system volume and NVIDIA Broadcast integration require Windows.

[Setup guide](https://github.com/mynameistito/voxarc#readme) · [Changes since 0.2.0](https://github.com/mynameistito/voxarc/compare/v0.2.0...v0.3.0) · [Third-party credits](https://github.com/mynameistito/voxarc/blob/v0.3.0/THIRD_PARTY.md)
