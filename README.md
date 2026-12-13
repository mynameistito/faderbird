<img src="assets/voxarc.png" alt="" width="80">

# VoxArc

A native audio mixer built in Rust with [Rune](https://github.com/anomalyco/rune). Mix microphones, apps and speaker playback into separate destinations with an independent processing chain per source. The engine processes stereo at 48 kHz in 10 ms blocks. VoxArc starts in standby and does not record audio to disk.

## Install

Download an installer and `SHA256SUMS` from the [latest release](https://github.com/mynameistito/voxarc/releases/latest). Close any existing VoxArc window before running a manual upgrade.

| System | Installer | First launch |
| --- | --- | --- |
| Windows x64 | Setup EXE | Open VoxArc from Start. The optional USB driver has its own setup. |
| macOS on Apple silicon | PKG | Open VoxArc from Applications and allow microphone access. |
| Ubuntu 24.04 amd64 | DEB | Run `sudo apt install ./VoxArc-0.2.0-linux-amd64.deb`, then launch VoxArc. |

The private builds lack publisher certificates. The Mac app is ad hoc signed and the installer is not notarized. Windows SmartScreen or macOS Gatekeeper may block installation. Verify the download with `Get-FileHash` on Windows, `shasum -a 256` on macOS or `sha256sum` on Linux.

Open **About** to search by package, version or license. Select a license to read the bundled notices offline. Links marked ↗ open a project page or download its source. See [third-party credits](THIRD_PARTY.md) and the [complete notices](THIRD-PARTY-NOTICES.txt). VoxArc's own code is [MIT licensed](LICENSE).

### Update an existing installation

Open **About → Check for updates**. Your installed version and any newer stable release appear here. Checks run only when requested. For private releases, install [GitHub CLI](https://cli.github.com/) and [sign in](https://cli.github.com/manual/gh_auth_login) to an account that can read this repository. VoxArc uses the CLI's existing login. It does not store a GitHub token. **Releases on GitHub** also works with a signed-in browser.

1. Select **Download and verify**. You can keep mixing during the download. VoxArc checks the exact package name, size, format and GitHub SHA-256, then checks the staged file again before opening it. This verifies the download against the release. It does not provide a publisher signature.
2. On Windows, end your call before choosing **Install and restart**. Setup updates the per-user installation, and VoxArc reopens in standby. Existing CLI and stdio sessions can keep using the previous program image. Reopen them to load the new tool catalog. On macOS and Linux, select **Open installer**, close VoxArc and complete the installation with your system package manager. On Linux, if the installer does not open, paste the provided APT command into a terminal before closing VoxArc and run it after closing.
3. Check your saved microphones, effects and sends before starting the mix again. App channels are session-only. Add them again in **Mixer**. VST3 inserts load bypassed until you enable them.

After handoff, VoxArc keeps the installer for the operating system. Manual checks remove staged installers older than seven days. If a check or verification fails, choose **Check again**. If setup was interrupted, reopen VoxArc from Start or Applications. You can rerun the matching [installer](https://github.com/mynameistito/voxarc/releases/latest) over the existing installation. Close any open VoxArc windows first. Your mix and presets live separately from the program files.

## Platform support

| Feature | Windows | macOS and Linux |
| --- | --- | --- |
| Rune desktop, per-input effects, monitoring, output buses and send levels | WASAPI | Experimental CPAL backend |
| MCP over local HTTP and CLI | Yes | Experimental |
| App capture, speaker loopback, master device volume, echo reference, global push keys | Yes | Use system tools |
| VoxArc Mic | USBip and USB Audio Class 2 | Route to an installed virtual playback device |
| NVIDIA Broadcast | Optional local HTTP gateway | Unavailable |

The portable backend targets Core Audio and ALSA devices supporting 48 kHz float or 16-bit audio. Choose a microphone and a playback destination in **Routing**, then enable a send. On macOS, allow microphone access for the host launching VoxArc. Only Windows has received local hardware testing.

## First call on Windows

Open **Mixer → First call** for a guided setup. Pick a microphone and destination, review the mutes and send, then start the mix yourself. Speak to check that your voice reaches the selected output. You can skip steps or close the guide at any time. Changes you make in the guide also apply in Mixer.

1. Open **VoxArc** from Start. Under **Routing**, select **Install driver and connect** if needed. Approve Windows setup once and wait for **Connected**. The signed [usbip-win2](https://github.com/vadimgrn/usbip-win2/releases/tag/v.0.9.8.1) driver briefly restarts USB hubs during installation. Finish calls and USB transfers first. The vendor recommends a restore point. If Windows requests a restart, reopen VoxArc afterwards.
2. On **Mixer**, select **VoxArc Mic** under **Outputs**. Unmute the microphone you want and turn on its **Send to VoxArc Mic** switch. Press **Start mix**. Speak and check both the channel meter and **Main out**. The channel meter shows the processed sound before routing. Discord receives the VoxArc Mic output. Avoid mixing the raw G321 and its Broadcast feed together.
3. Choose **Microphone (VoxArc Mic)** in your call or recording app. Keep playback on your headphones. Leave VoxArc open. **Stop mix** leaves the virtual mic available and silent. Closing VoxArc disconnects it.
4. If you hear silence, open **Routing**. Check that VoxArc Mic has the correct source switches on and is unmuted. Check solo, push keys and the gate threshold. A disconnected microphone reconnects automatically while the mix is running. If its device ID changes, use **Replace source** to keep the existing channel. Keep the NVIDIA Broadcast return send off when Broadcast uses VoxArc Mic.

## Mix a mic and music

1. In **Mixer**, choose an output in the right column. All of the send switches and send levels now control that destination. The footer shows the main mix. Use **Routing** to add or remove outputs.
2. On Windows, play music and choose **+ App**. Choose **Spotify** or another playing app. Click **Refresh** if playback began after you opened the picker. For a player you paused before a call, select **Show paused**. The picker lists each application tree once, with playing sessions first. The CLI and MCP list paused apps separately under `paused_applications`. Use the exact returned ID to add one. App IDs include the process start time. Use **Replace source** to keep a restarted player’s tuning. If a soloed player closes, VoxArc keeps Solo on to avoid unexpectedly transmitting a microphone. Select **Clear solo** in Mixer for that app. Other inputs stay blocked until you turn off all solos. New sources start with every send off.
3. Set a send level before turning the switch on. Start music low, for example at −18 dB, and adjust it while speaking. Click a number to type an exact value. The short mark on each fader is 0 dB. **Input gain**, **Mute** and **Solo** affect all destinations. The send switch and level apply only to the selected one.
4. Turn on the music send to **VoxArc Mic** when you want people in the call to hear it. Leave the return from the call app off. If you already hear Spotify in your headphones, leave its headphone send off to avoid hearing a second copy.

The left meter shows processed audio before mute. The reading next to a live send estimates this channel's contribution after send and output gain, before the output limiter. The full output meter includes every channel. **Off**, **Muted** and **Gate closed** explain why an input may be moving without contributing to the mix. Choose **Tune** on a row to adjust effects or **Edit** on that channel in Tune for device controls.

### Save a mix or switch setups

Choose **Mixer → Profiles**, name your mix and select **Save**. For example, keep separate mixes for calls and streaming. A profile includes input processing, hotkeys, fallback microphones, outputs, sends and levels. Applications are session-only. A/B comparisons and Broadcast settings stay outside the profile, and VST3 inserts load bypassed.

Stop the mix and select a profile to review its sources and destinations. **Refresh devices** checks for missing hardware. **Recall in Standby** replaces the current mix, including any app channels. Save a profile first if you want to return to the current setup. Missing devices keep their IDs. Check your sends before starting again.

If VoxArc cannot load your saved session, autosave pauses. Repair the file, stop the mix and select **Retry load**. To keep the current mix instead, choose **Back up & replace** and confirm. VoxArc preserves the unreadable file beside the session before replacing it.

### When a microphone disconnects

VoxArc keeps the mix running and retries the saved microphone ID once per second. While it is unavailable, the channel shows **Retrying** and contributes silence. If you configured a **Fallback mic** in **Tune → Edit**, the backup takes over and VoxArc switches back when the original starts delivering audio frames again. The mute, solo, effects and sends belong to the channel and survive the switch. A muted device that is still delivering frames stays selected.

To keep a channel when you change USB ports or restart a player, stop the mix and select **Tune → Edit → Replace source**. Refresh the list and choose a microphone or app of the same type. Review the destinations. Send levels are retained, and the switches start off unless you choose **Restore active sends** before confirming.

Use **Signal check** to distinguish a missing mic from a closed gate. Both `get_status` and `check_signal` expose `offline`, `using_fallback` and the latest `capture_error`. Microphones and speaker captures return automatically. Re-add an app if its stream fails. If the mic gets a new ID after changing USB ports, VoxArc waits for the saved ID. Choose a replacement explicitly before sending it to a call.

**Monitoring and reconnects.** When VoxArc Mic is connected, you can add it to a running playback mix. New sends stay off until you enable them. VoxArc Mic clocks the mix when present. Otherwise, keep the first playback output connected. If a secondary output disappears, its sends and levels stay saved while VoxArc retries the same device. Other outputs keep playing. If the missing device was also the echo reference, inputs using echo cancellation pause until it returns or you select a different reference. Signal check, CLI status and MCP show the affected devices and report `output_error` and `echo_reference_error`.

## Find a silent or distorted signal

Open **Signal check** and select an input. Choose a destination under **Why silent?** to see what is blocking that route and jump to the relevant control. Speak while following the input through its effects, channel controls and sends. A moving input meter with a silent output often means a muted channel, a closed gate or a disabled send. Check that the call app is listening to the same endpoint you are measuring.

Each destination shows **This input · estimated** separately from **Full mix**. The first meter estimates the selected input’s peak after send and output gain, before summing and limiting. A loud app can keep the full mix moving while your microphone is silent. **Input quiet**, **Gate closed**, **Chain quiet** and **Low send** show where to look. This measures signal level, so even background noise can register.

In `check_signal`, `passing` means the path is open. `signal_present` means this input’s estimated peak is at least −80 dBFS on that path. Read `status` for the reason and `contribution_peak_db` for the level. Verify the receiving device and input meter separately in Discord or your recording app.

Full mix readings include every source sent to that mix. Momentary loudness covers 400 ms and short-term loudness covers 3 seconds. Allow a few seconds for the meters to fill. A true peak near or above 0 dBTP can indicate inter-sample clipping even when the sample limiter is working. Reduce the output gain if needed. Run `voxarcctl check --input C1U` or call `check_signal` with the exact device ID to inspect the same path without recording audio.

### Native audio self-test

To verify VoxArc's audio engine natively without audio hardware, open **Signal check** and select **Run self-test** (available both with configured inputs and in the empty state). You can also run the same test directly from the command line without starting the desktop, opening audio devices or starting the MCP server.

```powershell
cargo run --locked --bin voxarc -- --self-test
```

On an installed binary, run `voxarc --self-test` (on Windows release builds, pipe output such as `& "$env:LOCALAPPDATA\Programs\VoxArc\VoxArc.exe" --self-test | Out-Host` to display console text). The command prints a per-check `PASS`/`FAIL` report and exits with code `0` when every check passes or `1` if any check fails.

The self-test feeds deterministic 48 kHz stereo test signals in memory through VoxArc's real DSP chain (`HighPass`, `Gate`, `Eq`, `Compress`, `Limit`), actual bus mixer (`Ceiling`), send routing, input/send/output gain, input and bus mute, solo isolation, multi-input summing with EBU R128 loudness analysis, and stereo-linked output limiting. It has no live routing, recording, driver, VST3 plug-in, network, or device side effects. **Limitation:** because it runs purely on synthetic in-memory signals, it does not verify physical microphones, speakers, virtual mic drivers, VST3 plug-ins, network connections, or OS audio endpoints.

## Voice setup

Choose **Tune** on a microphone or other input, then select a stage. Selecting or editing the G321 leaves the C-1U chain unchanged. **Tune** never unmutes a source. Click a numeric value such as **120 ms**, type a number such as **137.5**, then press Enter or click the check mark. The unit stays fixed. Use the × to cancel. The level graph shows the last 3.2 seconds of stage input in pink and stage output in green, before channel mute and routing. Its vertical scale runs from −80 to 0 dB. Drag the gold line to adjust the threshold or limiter ceiling. A gate earlier in the chain can silence the input to later stages.

The same change over MCP uses `set_effect` with `{"input":"<device ID>","effect":"Expand","parameters":{"Release":137.5}}`. Add `"enabled":true` to enable the stage as part of the change. The tool returns the updated chain. Use `get_chain` to read current parameter limits, units and stage peaks. Each microphone has its own chain.

Start with high-pass at 80 Hz, gate at −44 dB, compression at 3 to 1 and a limiter at −1 dB. These are starting points. Adjust the threshold just above the room noise and below quiet speech. Increase hold or release if words end abruptly. Lower the threshold if the beginnings of words disappear.

- Choose a channel by its name. Click an effect to edit it, use the switch to bypass it, and drag its handle to reorder. Gain and optional mono conversion precede the rack. Balance and delay follow it. Keep the limiter last. The output mix has a linked stereo limiter with a −0.1 dBFS sample ceiling.
- For a noisy room, try noise suppression or NVIDIA Noise Removal first. Studio Voice replaces NVIDIA noise and room echo removal. Avoid two simultaneous denoisers.
- For loudspeakers, choose the actual playback device under **Routing → Echo reference**, then enable echo cancellation on the mic. De-reverb attenuates decaying sound tails. NVIDIA Room Echo Removal is another option. Use **Auto gain** for average speech level or **Normalisation** for a rolling peak target.
- In **Parametric EQ**, choose **Low**, **Mid** or **High** and edit frequency, gain and Q. The curve previews the combined gain from 20 Hz to 20 kHz. The dot shows the combined response at the selected band’s center, which can differ from that band’s gain when bands overlap. Bypassing EQ leaves the preview visible in gray. Select **Levels** for the live graph. The EQ stage in `get_chain` includes each band center and nine reference frequencies as `response_preview` points with `hz` and `gain_db`. The expander, de-esser, low-pass, pitch shift, overdrive and reverb can be adjusted separately.
- **Edit** offers mono conversion, balance, up to one second of delay, a backup microphone and hold-to-talk or hold-to-mute on F7–F10. The selected key is checked globally while mixing. The backup is used if the primary cannot open or its capture stream fails. VoxArc retries the primary while using the backup.
- **VST3 insert** accepts a trusted stereo effect installed under the system Common Files VST3 folder or the current user's Programs/Common/VST3 folder. Select it and enable the insert. While running, automatable controls appear as percentages. Each input has one insert. Plug-ins run inside VoxArc and can crash it. Inserts start bypassed after relaunch. Native plug-in editor windows are not hosted.

### Save and compare voice presets

1. Select **Tune** on your C-1U or G321, then open **Presets** above the signal chain. Name your current sound and choose **Save**.
2. Try **Clear speech** for presence, **Warm voice** for more body or **Busy room** for noise suppression and gentle expansion. Choose **Preview** to hear a sound while mixing. Try more presets, then choose **Keep** or **Revert**. Leaving the preset editor cancels the preview. **Apply** commits a sound immediately. If Broadcast already removes noise, start with one of the first two.
3. Use **Swap A/B** to compare the current sound with the previous tuning. Each input has its own comparison. After a restart, only the active tuning and named presets remain.

Presets copy the order, on/off states and values of the built-in voice effects. Each input keeps its gain, mute, solo, routing, balance, delay, push key and backup device. Echo cancellation and the VST3 insert keep their settings and chain positions. You can reuse the same saved preset across inputs and then adjust each independently.

Custom presets live in `presets.json` alongside `session.json`. Choose **Replace** to overwrite an existing name, or × and **Delete** to remove it. Deleting a preset leaves the current sound intact. The three starter presets are read-only.

## Routing

In **Routing**, select a source at left and add an output on the right. Enable the source in the center column and adjust its **Send level**. Each route has independent gain from −60 to +12 dB. **Output gain** and **Mute** apply to the whole destination. New routes start off.

On Windows, **App audio** lists active playback sessions. Helpers with the same executable path as their parent share one capture tree, so Spotify can switch between them without changing its send. Separate app instances can still have different process IDs. **Speaker audio** captures all playback on an endpoint, including notifications and calls. Both start in stereo with only the limiter active. Avoid capturing an app twice through both its process and its speaker. Direct and indirect speaker return loops are blocked. **Windows volume** changes the device master for every app. Click **Refresh** to read external volume changes.

Add headphones and enable selected sends for monitoring. Keep speaker monitoring off to prevent acoustic feedback. For a call, leave the call app off the outgoing mic mix. This is mix-minus. App capture copies a running process tree's playback without changing its Windows playback destination. App sources are session-only and start with sends off.

VoxArc serves one capture-only stereo USB Audio Class 2 microphone using [usbip-audio](https://github.com/network-audio/usbip-audio) on the loopback interface. Windows connects through usbip-win2 and uses its built-in USB audio class driver. No VB-CABLE device is needed. Existing playback devices, including cables, remain optional destinations. USBip is a shared system driver and stays installed when VoxArc closes.

## NVIDIA Broadcast

VoxArc detects the Windows installation, audio endpoints or local gateway. The Broadcast tab appears when detected. Use **Routing → Refresh** after installing it. Open NVIDIA Broadcast and enable its local HTTP gateway at `http://127.0.0.1:18100/gateway`. The mixer can run independently when the gateway is unavailable.

1. Mix the physical microphones into VoxArc Mic.
2. In **NVIDIA Broadcast → Microphone**, choose **Use VoxArc Mic**. Leave the NVIDIA Broadcast return out of the virtual mic mix. VoxArc remembers an explicit mix choice and restores it after the virtual mic reconnects. Choose a physical mic under **Direct input** to clear that preference.
3. Adjust Noise removal, Room echo removal or Studio voice in the effects panel. Start around 65% noise removal for speech and avoid stacking denoisers. These effects process the whole mix, including music.
4. Select **Microphone (NVIDIA Broadcast)** in Discord for the processed output. Select **Microphone (VoxArc Mic)** to hear the VoxArc chain alone.

To send the Broadcast return to VoxArc Mic or a virtual cable, select a fixed physical microphone in Broadcast first and refresh devices. VoxArc blocks that return while the microphone is unknown or set to System Default.

The connection to NVIDIA uses HTTP only. Refresh after changing devices or effects outside VoxArc. The separate local CLI bridge uses stdio to reach VoxArc's authenticated HTTP server.

## Control VoxArc over MCP

Open **MCP** in VoxArc. The server starts on `http://127.0.0.1:47381/mcp`. Enter a port from 1024 through 65535 and choose **Apply port**. If the port is busy, the existing listener stays active. **Stop server** turns off mixer control until you start the server again. Changing ports or stopping MCP leaves audio running.

- **Local stdio clients** can launch `%LOCALAPPDATA%\Programs\VoxArc\VoxArc.exe` with the single argument `--mcp-stdio`. Expand the path for clients that require an absolute filename. This mode serves tool discovery without opening a second window. Each call reads the current port and key. Leave the desktop app running.
- **Streamable HTTP clients** can use **Copy URL** and **Copy key**. Use the key as a bearer token in the Authorization header. Update these clients after changing the port or choosing **Replace key**. The server accepts native clients only, rejects requests with an Origin header and uses stateless JSON responses. It does not open an event stream.
- The server stores the port, enabled state and Windows DPAPI-protected key in `%LOCALAPPDATA%\VoxArc\mcp.json`. Unix builds store settings under `~/.config/voxarc` and restrict the local MCP file to mode 0600. Programs running as your user can use this key. Only give access to trusted clients. They can unmute, start mixing, route application audio, enable scanned plug-ins and change NVIDIA settings. The MCP tab shows call count and the last command. The tools never return audio samples, key material or a driver installer.

## Use the command line

Go to **MCP → Open CLI** for a connected prompt. When MCP is off, **Start server + CLI** enables it and opens the prompt. Run `help` to see command groups or `exit` to leave. On macOS, allow VoxArc to control Terminal when prompted. This prompt understands VoxArc commands only. Omit the leading `voxarcctl` when using it.

Choose **Install CLI** to add `voxarcctl.exe` to your Windows account in `%USERPROFILE%\.local\bin`. **Reinstall CLI** updates the copy. The desktop app and its server must be running to control live audio. The command uses VoxArc's stdio bridge and follows the active MCP port and key. It never needs a key on the command line.

PowerShell examples

```powershell
voxarcctl status
voxarcctl cli search "microphone gain"
voxarcctl schema effect set
voxarcctl chain --input C1U
voxarcctl check --input C1U
voxarcctl preset list --input C1U
voxarcctl preset save --input C1U --name "Desk mic"
voxarcctl preset apply --input C1U --name "Clear speech"
voxarcctl preset swap --input C1U
voxarcctl effect set --input C1U --effect Expand --param Release=145
voxarcctl input set --input C1U --mute true
voxarcctl input set --input C1U --mute false
voxarcctl send set --input C1U --output voxarc:mic --enabled true --gain-db -3
voxarcctl chain --input G321
voxarcctl devices --json
voxarcctl volume set --output Headphones --percent 40
voxarcctl broadcast mix
voxarcctl broadcast effect --effect noise_removal --enabled true --param strength=0.65
voxarcctl broadcast status --json
voxarcctl tools --json | ConvertFrom-Json
'{"running":true}' | voxarcctl call set_mix - --json
```

The commands accept exact device IDs or unambiguous parts of a device name for input and output. For automation use IDs from `status --json` or `devices --json`. Every MCP tool is available as `voxarcctl call TOOL_NAME` with a single quoted JSON object or a dash for stdin. Raw calls expect exact IDs. Use `--param 'Low gain=-1.5'` for parameters containing spaces and `--control 12=0.5` for VST3 automation. Repeat these flags to set multiple values. Errors go to stderr with a nonzero exit code.

### Command reference

Use `tools/list` for exact argument schemas. The following commands act on the same session as the UI.

| Purpose | Tools |
| --- | --- |
| Inspect the running mix, levels and available device IDs | `get_status`, `list_devices`, `check_signal` |
| Reconnect the installed microphone and start or stop processing | `connect_microphone`, `set_mix` |
| Manage sources, gain, mute, solo, balance, mono, delay, fallback and hotkeys | `add_input`, `set_input`, `remove_input` |
| Manage destinations, monitoring, mix-minus and echo reference | `add_output`, `set_output`, `set_playback_volume`, `remove_output`, `set_send`, `set_echo_reference` |
| Inspect, set, reset and reorder effects, select VST3 and automate controls | `get_chain`, `set_effect`, `move_effect`, `set_plugin` |
| List, save, apply, compare and remove voice presets | `list_presets`, `save_preset`, `apply_preset`, `swap_preset`, `delete_preset` |
| Read and configure NVIDIA devices, effects, camera modes and mix routing | `get_broadcast`, `set_broadcast_device`, `set_broadcast_effect`, `set_broadcast_resolution`, `route_broadcast_mix` |

Use `preset save --input C1U --name "Desk mic" --replace true` to update a saved sound. To remove it use `preset delete --name "Desk mic" --confirm true`. The corresponding MCP arguments are `replace` and `confirm`. Both require an explicit true value to overwrite or delete.

For a silent Discord mic, call `get_status` and find the C-1U input ID. Check its mute flag, sends, solo settings and peak. Use `set_send` with that input ID, output `voxarc:mic` and enabled set to true. Confirm the output has a signal while speaking. Newly added MCP sources start with sends off. Audio changes go to the live worker asynchronously. Check status after topology changes. The server settings, Windows defaults and driver installation stay under local control.

## Development and delivery

Use Python 3.11 or newer, stable Rust with rustfmt and Clippy, and the native dependencies below. Run `python tools/preflight.py` before opening a PR. It checks release metadata, the generated notices, formatting, strict Clippy and tests. On Windows it also exercises the portable audio backend. Install [actionlint](https://github.com/rhysd/actionlint) to lint workflows locally. CI runs that check on every change.

- `python tools/preflight.py --quick` runs the checks that require no Rust compilation.
- `python tools/preflight.py --test` runs Clippy and tests for the current platform.
- Before tagging, pass `--tag vX.Y.Z` with the intended version. After packaging, pass `--package Windows`, `--package macOS` or `--package Linux` to verify the expected filename and file header in `dist`. Use `--package all` for the combined download.

Pull requests and pushes to `main` run formatting, strict Clippy, tests, release builds and native packaging on Windows, macOS and Ubuntu. The [workflow](.github/workflows/build.yml) uploads each installer as a build artifact. After merging a reviewed change, update the package version and [release notes](RELEASE.md) as needed in a reviewed commit. Push a tag matching the package version, such as `v0.2.0`, on the tested commit. The release job verifies all three filenames and checksums, then publishes the installers, SHA-256 manifest and dependency notices in the repository. It uses GitHub's built-in workflow token.

Run `python tools/notices.py` after changing dependencies and review the resulting notices and About inventory. Before public distribution, test on native hardware, arrange signing, review licenses and replace the prototype USB identity. CI does not install drivers.

On macOS install the Xcode command line tools. On Ubuntu see the development packages in [the build workflow](.github/workflows/build.yml). Use stable Rust and run `cargo build --release --locked`. Run `bash packaging/unix.sh` for a native installer or launch `target/release/voxarc` with `voxarcctl` alongside it. The Windows build can exercise the CPAL code using `cargo test --locked --features portable`. It still uses Windows for system integration.

## Build and verify on Windows

Use stable Rust MSVC and the Visual Studio C++ tools on 64-bit Windows. The dependency lockfile and Rune revision are pinned. Run these commands from the project folder.

```powershell
cargo build --release --locked
cargo test --locked
cargo clippy --all-targets -- -D warnings
cargo run -- --snap target/mixer.png --tree target/tree.json
.\Install.ps1
```

Close VoxArc before reinstalling. With Inno Setup 6 installed, run `.\packaging\windows.ps1` to build the per-user EXE under `dist`. On first launch VoxArc adds physical microphones and mutes all but the first. Settings are saved to `%LOCALAPPDATA%\VoxArc\session.json`. To reset, close VoxArc and rename that file.

The separate developer helper `.\Install.ps1` copies the local build and creates a Start menu shortcut. It imports a legacy Blood session and MCP configuration only when the corresponding VoxArc file is absent. It migrates the main cable bus to VoxArc Mic while retaining sends and headphone buses.

The release installer excludes the USBip driver. Choosing driver setup in Routing downloads the pinned 0.9.8.1 x64 release on demand. The app checks SHA-256 and Authenticode before launching the installer. Only the driver installer requests elevation. To verify without installing, run `cargo test verify_package -- --ignored`. The USB identity uses a prototype product ID for local use. Obtain a dedicated VID/PID and review third-party licensing before distribution.

The ignored integration tests use real hardware. The hardware test opens mics, a muted cable mix and a muted headphone mix. The round-trip test plays a quiet test signal only to the cable. Run those tests outside a call. The plug-in test expects the vst3 0.3.0 example gain DLL copied to `target/plugin-test/gain.vst3`. The Broadcast test only reads state.

For the VoxArc Mic hardware checks, leave the app open with its mix stopped. Run `cargo test standby_capture -- --ignored` to check for silent frames from the installed device. Run `cargo test windows_tone -- --ignored` outside calls to attach a temporary test microphone, route a quiet tone through the same implementation, and verify the signal via raw WASAPI. Windows can change its default input after attaching a USB device. Check Sound settings after the test. Windows microphone enhancements or call-app suppression may filter sustained tones in normal mode.
