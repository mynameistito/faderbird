# Third-party software

Faderbird's original code is released under the [MIT license](LICENSE). Third-party components retain their own licenses. [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt) lists the packages, versions, declared license expressions, corresponding sources and notice texts for the locked builds. This includes build-time and platform-specific dependencies. Some packages appear in more than one version. In **About**, search by name, version or license. Select the license to read all bundled texts for that exact package and version offline. The [source index](assets/dependencies.tsv) and the links marked ↗ point to upstream projects and source archives.

## Component guide

| Project | Role | Source in Faderbird |
| --- | --- | --- |
| [Rune and pinned forks](https://github.com/anomalyco/rune/tree/531f0acc7e701e1e73e1bb6ef69c98769a2bada2) | Native application, UI, rendering and text | [Main](src/main.rs), [UI](src/ui.rs), [Cargo patches](Cargo.toml) |
| [WASAPI](https://github.com/HEnquist/wasapi-rs) and [windows-rs](https://github.com/microsoft/windows-rs) | Windows device capture, loopback, playback, master volume and DPAPI | [Windows audio](src/audio/windows.rs), [MCP](src/mcp/mod.rs) |
| [CPAL](https://github.com/RustAudio/cpal) | Core Audio and ALSA | [Portable audio](src/audio/portable.rs) |
| [Sonora](https://github.com/dignifiedquire/sonora) | WebRTC-derived noise suppression and echo cancellation | [DSP](src/dsp.rs) |
| [VST3 host](https://github.com/HelgeSverre/rust-vst3-host) and [vst3-rs](https://github.com/coupler-rs/vst3-rs) | Third-party effect inserts | [DSP](src/dsp.rs) |
| [ebur128](https://github.com/sdroege/ebur128) | Loudness and true peak | [Signal analysis](src/signal.rs) |
| [usbip-audio](https://github.com/network-audio/usbip-audio/tree/58032ab0664ffec1d0c178f40a3a69359c21f597) | Source for adapted USB audio descriptors and controls (maintained in-tree) | [Device profile](src/microphone/uac2.rs) |
| [Axum](https://github.com/tokio-rs/axum), [Tokio](https://github.com/tokio-rs/tokio), [ureq](https://github.com/algesten/ureq) | Local HTTP, MCP and Broadcast control | [Protocol](src/mcp/protocol.rs), [Broadcast](src/broadcast.rs) |

The Linux build includes unmodified **Spellbook 0.4.2**, distributed under MPL-2.0. The [complete corresponding source archive](https://crates.io/api/v1/crates/spellbook/0.4.2/download) is available free of charge. The MPL text is included in the notices.

On macOS, the Objective-C bindings include both [objc2 0.5.2](https://github.com/madsmtm/objc2/blob/4fc083f1c6d6784577e38b0ee8dbd344481e2fd2/LICENSE.txt) and [objc2 0.6.5](https://github.com/madsmtm/objc2/blob/d7d2fa23ceaa5e6096c923b081040e5d81b3b9df/LICENSE.md). The newer upstream licensing notes explain the license choices for the generated framework crates and their relationship to the Apple SDK. Review those notes and the applicable Xcode terms before public distribution.

## Optional software and build tools

- The Windows virtual mic requires the separate [usbip-win2 0.9.8.1](https://github.com/vadimgrn/usbip-win2/releases/tag/v.0.9.8.1) driver ([BSD 2-Clause license](https://github.com/vadimgrn/usbip-win2/blob/v.0.9.8.1/LICENSE.txt)). Driver setup is opt-in. The [setup script](src/setup.ps1) checks the pinned SHA-256 digest and Windows signature.
- [NVIDIA Broadcast](https://www.nvidia.com/en-us/geforce/broadcasting/broadcast-app/) is accessed via its installed HTTP service. Open **About → NVIDIA EULA** to read the installed copy of `EULA.txt` on Windows. No NVIDIA SDK or models are shipped.
- [TDR Nova](https://www.tokyodawn.net/tdr-nova/) is an optional VST3 tested locally. [Tokyo Dawn’s installation guide](https://docs.tokyodawn.net/installing-and-registering-your-tdr-plugins/) explains when TDR Collector displays the freeware license. It is not part of Faderbird. VST is a trademark of Steinberg Media Technologies GmbH.
- [GitHub CLI](https://cli.github.com/) ([MIT license](https://github.com/cli/cli/blob/trunk/LICENSE)) provides optional access to private release assets using your existing login. It is installed separately. See the [update client](src/updates/github.rs).
- [Inno Setup](https://jrsoftware.org/isinfo.php) creates the Windows installer. Copyright © Jordan Russell. Portions copyright © Martijn Laan. [Inno Setup license](https://jrsoftware.org/files/is/license.txt) and [Faderbird installer source](packaging/windows.iss).
- [resvg-js](https://github.com/thx/resvg-js) was used to rasterize the original [Faderbird mark](assets/brand/faderbird.svg). The release uses the generated PNG and ICO.

## Updating the inventory

Run `python tools/notices.py` with Python 3.11 or newer after changing dependencies. Review the diff in the inventory and the generated source links. The [licenses directory](licenses/) supplies upstream notices for crates that omit the text from their archives. Check these against the crate's recorded upstream revision when updating. Keep the original texts and include new notices in the same pull request.
