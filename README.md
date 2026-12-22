<img src="assets/brand/faderbird.png" alt="" width="80">

# Faderbird

**One mix for you. Another for your audience.**

Faderbird is the new name for VoxArc.

Mix your microphone, music and desktop audio for calls or streams. Send a different mix to your headphones so you can hear the call without sending it back to everyone else.

[Download Faderbird](https://github.com/mynameistito/faderbird/releases/latest) · [Release notes](https://github.com/mynameistito/faderbird/releases) · [First call](#first-call) · [Troubleshooting](#find-a-silent-or-distorted-signal) · [Developer guide](#development-and-delivery)

Faderbird starts in standby on first launch. Later launches resume a previously running mix. Faderbird does not record audio to disk. The native desktop app uses Rust and [Rune](https://github.com/anomalyco/rune). It processes 48 kHz stereo audio in 10 ms blocks.

## Install

Get the installer for your system and `SHA256SUMS` from the [latest release](https://github.com/mynameistito/faderbird/releases/latest). Compare the installer’s SHA-256 hash with its entry in the manifest before running it.

| System | Package | Getting started |
| --- | --- | --- |
| Windows x64 | Setup EXE | Open Faderbird from Start. Set up the optional virtual mic in Routing. |
| macOS on Apple silicon | PKG | Open Faderbird from Applications and allow microphone access. |
| Ubuntu 24.04 amd64 | DEB | In the download folder, run `sudo apt install ./Faderbird-*-linux-amd64.deb` with only the desired version present. |

**Before installing** — The installers lack publisher certificates. SmartScreen or Gatekeeper may block them. The Mac app is ad hoc signed and its installer is unnotarized. Use `Get-FileHash` on Windows, `shasum -a 256` on macOS or `sha256sum` on Linux to check the download.

**Already installed?** End your call before upgrading.

**Restarting Faderbird** — Once audio is running, Faderbird remembers to resume the saved mix on launch. Choose **Stop mix** before quitting to stay in standby. On Windows, select the tray icon near the clock to reopen a hidden window.

**Moving from VoxArc** — Download the Faderbird installer manually. VoxArc’s updater looks for the old filenames. Disable launch at sign-in, quit VoxArc and its CLI bridges, then uninstall the old app before installing Faderbird. Keep your settings folder. Faderbird reads the same sessions, profiles and MCP settings. Install the new `faderbird` command in Settings, update scripts and MCP launch paths, and select **Faderbird Mic** again in your call app. The routing ID remains `voxarc:mic`.

**Already using Faderbird** — Open **Settings → About → Check for updates** or quit the app and run the latest installer.

### Keep Faderbird running on Windows

By default, closing the window keeps your mix running in the system tray. If Faderbird can’t register a tray icon, closing the window quits Faderbird and stops the mix. Click the Faderbird icon near the clock to reopen it. If the icon is hidden, check the overflow menu. To stop audio and exit completely, right-click the icon and choose **Quit** or use **Settings → General → Quit Faderbird**. Quit before running a manual installer.

In **Settings → General**, turn off **Close to system tray** if you prefer the window’s close button to quit. **Start Faderbird when I sign in** is optional and off by default. Signing in resumes a running mix just like opening the app manually. Choose **Start minimized at sign-in** to open in the tray.

<details>
<summary>Upgrade, verification and recovery</summary>

### Update an existing installation

Faderbird checks for updates only when you ask. Public releases download directly over HTTPS. You can also open **Releases on GitHub** to download an installer manually.

1. Select **Download and verify**. You can keep mixing during the download. Faderbird checks the exact package name, size, format and GitHub SHA-256, then checks the staged file again before opening it. This verifies the download against the release. It does not provide a publisher signature.
2. On Windows, end your call and choose **Stop mix** before choosing **Install and restart**. Setup updates the per-user installation, and Faderbird reopens in standby if you stopped the mix. Existing CLI and stdio sessions can keep using the previous program image. Reopen them to load the new tool catalog. On macOS and Linux, select **Open installer**, close Faderbird and complete the installation with your system package manager. On Linux, if the installer does not open, paste the provided APT command into a terminal before closing Faderbird and run it after closing.
3. Check your saved microphones, effects and sends before starting the mix again. App channels are session-only. Add them again in **Mixer**. VST3 inserts load bypassed until you enable them.

After handoff, Faderbird keeps the installer for the operating system. Manual checks remove staged installers older than seven days. If a check or verification fails while the update panel is hidden, choose **Settings → About → View update error** to read the error without retrying. Choose **Check again** to retry.

If setup was interrupted, reopen Faderbird from Start or Applications. You can rerun the matching [installer](https://github.com/mynameistito/faderbird/releases/latest) over the existing installation. Quit Faderbird first, including any copy running in the Windows system tray. Your mix and presets live separately from the program files.

</details>

<details>
<summary>Platform support and audio backends</summary>

## Platform support

| Feature | Windows | macOS and Linux |
| --- | --- | --- |
| Rune desktop, per-input effects, monitoring, output buses and send levels | WASAPI | Experimental CPAL backend |
| MCP over local HTTP and CLI | Yes | Experimental |
| App capture, speaker loopback, master device volume, echo reference, global push keys | Yes | Use system tools |
| Faderbird Mic | USBip and USB Audio Class 2 | Optional PipeWire launcher on Linux, external virtual device on macOS |
| NVIDIA Broadcast | Optional local HTTP gateway | Unavailable |

The portable backend targets Core Audio and ALSA devices supporting 48 kHz float or 16-bit audio. Choose a microphone and a playback destination in **Routing**, then enable a send. On macOS, allow microphone access for the host launching Faderbird. Only Windows has received local hardware testing.

</details>

## First call

On Windows, open **Mixer → First call**. The guide lets you skip steps and keeps any changes you make. You control when audio goes live.

> [!WARNING]
> Finish calls and USB transfers before installing the [Windows driver](https://github.com/vadimgrn/usbip-win2/releases/tag/v.0.9.8.1). Setup briefly restarts USB hubs and can change your default microphone. The vendor recommends a restore point. If Windows requests a restart, reopen Faderbird afterwards. The virtual mic uses a prototype USB identity.

1. **Choose a mic.** Pick the microphone you want to use. If you use NVIDIA Broadcast, choose either the raw mic or its processed feed to avoid doubling your voice.
2. **Connect the output.** Choose **Faderbird Mic**. If prompted, open **Routing → Install driver and connect** and wait for **Connected**.
3. **Send your voice.** In Mixer, select **Faderbird Mic** under **Outputs**, unmute the mic and enable **Send to Faderbird Mic**. Leave sends to Faderbird Mic off for the call app and any speaker capture that includes the call.
4. **Start and verify.** Choose **Start mix**, speak and look for **VERIFIED** in **First call**. The guide needs fresh input from your primary mic and that mic’s own contribution to the selected output, with no gaps in delivery. A loud mix or a backup mic alone won’t count. Speak again after an interruption. Use **Signal check** to trace the route.
5. **Choose the call input.** In your call app, select **Microphone (Faderbird Mic)** and run its microphone test to confirm the app receives the mix. Keep playback on your headphones and leave Faderbird open.

**Stop mix** keeps the virtual mic connected and silent. Closing Faderbird disconnects it.

When Windows signals sleep, Faderbird releases its virtual mic and tries to reconnect it on wake. If reconnection fails, a mix using that mic stops. Playback-only mixes keep running. If Windows still lists a disconnected mic, choose **Repair mic → Restart USBip and connect** and approve the Windows prompt. Faderbird never restarts the shared controller automatically.

If Windows still lists Faderbird Mic after the USBip connection ends, choose **Settings → Routing → Connect Faderbird Mic**. When Faderbird confirms the virtual controller is idle, stop the mix and choose **Restart USBip and connect**. Keep USBip sessions closed until Windows finishes the restart. Approve the Windows prompt to restart only the virtual controller. If another instance is using the mic, close that instance first.

**On Linux with PipeWire (experimental)**

The DEB includes `faderbird-pipewire`. On Ubuntu with PipeWire and its PulseAudio service running, install the client tools with `sudo apt install python3 pulseaudio-utils libasound2-plugins`. Close Faderbird first and keep your usual headphones or speakers selected as the system output.

1. Start playback in the apps you want to mix. Run `faderbird-pipewire list` to see playback stream IDs, channel volumes and names. IDs can change when playback restarts.
2. Optionally run `faderbird-pipewire volume 56 65` to set stream 56 to 65%. This changes system stream volume and stays in effect after exit.
3. Run `faderbird-pipewire run 56 61` with your own IDs, or omit the IDs for a mic-only session. Selected streams leave their usual outputs and share one **Faderbird Apps** input. Leave call playback out to avoid echo.
4. In **Routing**, add **Faderbird Apps** and/or your physical mic as inputs and **Faderbird Mix** as the output. Enable the desired sends in **Mixer** and choose **Start mix**. Add a separate headphone send to hear the apps locally.
5. Select **Faderbird_Mic** in your call app and test it. Keep the terminal open. Quitting Faderbird removes the temporary devices and attempts to return each still-routed stream to its previous output. **Stop mix** alone leaves the devices connected.

The launcher adds temporary devices to Faderbird’s ALSA configuration. Keep your headphones or speakers connected. If PipeWire switches the default output to a bridge device, the launcher closes Faderbird to limit unintended sharing. Audio can pass through during the switch. If the launcher is forcibly killed and devices remain, log out and back in to reset the session.

**On macOS or Linux with an existing virtual device**

1. In **Routing**, choose a 48 kHz microphone and add the playback side of a virtual audio device as your output. Headphones and speakers only provide local monitoring.
2. Select that output in **Mixer**, unmute the mic, enable its send to the output and choose **Start mix**.
3. Speak and check the destination in **Signal check**. Select the virtual device’s matching recording endpoint as the microphone in your call app and run its mic test.

## Find your controls

Start in **Mixer**. Choose an output on the right to see which channels feed it. On a channel, choose **Tune** to change its sound or **Check** to trace its signal to that output. Choosing another destination in **Signal check** also selects it when you return to Mixer.

Choose **Matrix** to check all sends before a call. Each cell shows the switch and its saved gain, even when the send is off. Hover over a channel or output name to see its full device ID. Select a cell to stage a change, or select it again to undo. Arrows mark pending changes.

Choose **Review changes** to see pending routes across all output pages. **Apply** changes the mix immediately and preserves gains, mute and solo. **Cancel**, leaving Matrix or changing the mix elsewhere discards the draft. The regular channel rows still make changes immediately.

**Settings** groups Routing, NVIDIA Broadcast (when detected), MCP and About. The **Routing** shortcut at the bottom opens device setup, echo reference and advanced routing directly.

## Mix a mic and music

1. In **Mixer**, select the destination you want to change. Choose **+ Add** in **Outputs** to add a destination. Its sends start off.
2. On Windows, start playback and choose **+ App**. Select the player, or use **Show paused**. Choose **Refresh** if it started after you opened the list.
3. Set the send level before turning it on. Try −18 dB for music, then adjust it while speaking. Click a number to type an exact value. The short fader mark is 0 dB.
4. Enable the music send to **Faderbird Mic** when you want people to hear it. If you can already hear the player, leave its headphone send off.

Under **Selected output**, choose **Stereo** to keep left and right, **Mono** to send the average of left and right to both channels, or **Swap L/R** to reverse the channels. A sound panned fully to one side plays about 6 dB lower in mono. You can monitor in mono while keeping Faderbird Mic in stereo. New outputs and older sessions and profiles default to Stereo.

The L/R bars below each channel show the processed input before mute and solo. The output bars show the destination mix after channel mode, gain and limiting. The scale runs from −60 to 0 dBFS. Green changes to yellow at −20 dBFS and red at −9 dBFS. White markers hold each side’s peak for one second. Red warns that headroom is low. A muted mic can still move its input bars.

**Input gain**, **Mute** and **Solo** affect every destination. Each send switch and level affects only the selected destination. If a soloed app closes, **Solo** stays on to prevent unexpected microphone audio. Choose **Clear solo** when you’re ready.

In **Mixer**, choose **Remove** on a channel or output, check the name and affected sends, then confirm. Offline devices work the same way. You can also remove inputs from **Tune** and outputs from **Routing**. Stop the mix first if it’s the last input or output. To keep the tuning and change microphones instead, choose **Edit → Replace source** in standby.

### Lower music while you speak

In **Mixer**, select the output that carries your voice and music. Set **Duck media** to the amount you want the music to drop. Try **12 dB** on Faderbird Mic and leave your headphone mix at **0 dB**. Each output accepts 0–24 dB. Zero turns ducking off and is the default, including for older sessions and profiles.

An audible microphone send must exceed −36 dBFS after effects and send gain. A stereo output checks either side. A mono output checks the channel average. A muted, silent, offline, solo-blocked or unrouted mic cannot trigger ducking. A fallback microphone counts as a mic. Any sound above the threshold can trigger it, including background noise.

Only app and speaker playback sends on that output get quieter. **Live reduction** shows how much. The gain eases down, holds for 180 ms across short pauses and returns smoothly. Microphones and other destinations keep their levels. Ducking never changes sends or their saved gains. The output limiter still protects the combined mix.

### Hear what your effects change

1. Choose **Tune** on your microphone and open **Compare** above the signal chain. Confirm the microphone shown next to **Record from**. To change it, go back to **Tune** and select another mic. You can record while live or in standby. Live recording uses the selected mic before effects and stops if it disconnects or switches to a fallback.
2. Select **Record take** and speak for up to ten seconds. Recording uses the selected microphone even if you muted its channel. Stop early with **Stop recording**.
3. Choose headphones under **Listen on**. The picker only lists recognized headphones and headsets. Check the destination before playing. Live playback is blocked if Faderbird captures that output for speaker audio or active echo cancellation. Other apps recording system audio may hear playback. If your device is unidentified, you can still compare the graphs. Use **Play Before** and **Play After** to compare the same performance.
4. Choose **Whole chain** for raw versus processed audio, or select an enabled effect to hear its input and output. Both graphs share the same time and level scales. The comparison skips echo cancellation and VST3 inserts. Changing the tuning refreshes the same take. Whole-chain playback includes any sync delay after the recording ends.

The take stays in memory. Use **Discard take** to clear it and stay in Compare. Leaving Compare or choosing **Record again** also clears it. The comparison never enables a send or starts the live mix.

### Save a mix or switch setups

Choose **Mixer → Profiles**, name your mix and select **Save**. For example, keep separate mixes for calls and streaming. A profile includes input processing, hotkeys, fallback microphones, outputs, sends and levels. Review each output’s channel mode and media ducking before recall. Applications are session-only. A/B comparisons and Broadcast settings stay outside the profile, and VST3 inserts load bypassed.

Stop the mix and select a profile to review its sources and destinations. **Refresh devices** checks for missing hardware. **Recall in Standby** replaces the current mix, including any app channels. Save a profile first if you want to return to the current setup. Missing devices keep their IDs. Check your sends before starting again.

If Faderbird cannot load your saved session, autosave pauses. Repair the file, stop the mix, wait for standby and select **Retry load**. To keep the current mix instead, choose **Back up & replace** and confirm. Faderbird preserves the unreadable file beside the session before replacing it.

## Find a silent or distorted signal

Open **Signal check**, choose your input and select a destination in the **Why silent?** panel. Follow the shortcut to the control blocking that route.

| What you see or hear | What to check |
| --- | --- |
| No input level | Check the device, microphone permission and connection. For a new device ID, use **Tune → Edit → Replace source** in standby. |
| Input moves but the send is quiet | Check mute, solo, push keys, gate threshold and the selected send’s switch and level. |
| Music reaches the call but your voice does not | Compare **This input · estimated** with **Full mix**. Other sources can move the full mix meter. |
| Faderbird shows signal but the call is silent | Select the matching recording device in the call app and run its mic test. |
| Echo or doubling | Turn off sends to the call mix from every source carrying the call’s playback, including **Speaker audio**. Avoid capturing the same sound twice. |
| Distortion | Reduce output gain if true peaks approach 0 dBTP. |

### Native audio self-test

Choose **Signal check → Run self-test**. Nine offline checks cover silence, voice processing, send levels, mutes, solo, summing, output modes, media ducking and limiting. They use synthetic audio and never open a microphone or transmit a signal. Check real devices, drivers, plug-ins and the receiving app separately.

<details>
<summary>Run the self-test from a terminal or source checkout</summary>

With the CLI installed, run `faderbird self-test` on any platform, or `self-test` in the Faderbird shell. This runs the desktop app’s offline checks even when the window is closed and MCP is off. Each check prints `PASS` or `FAIL`. Exit code `0` means all checks passed. A failed check returns `1`.

You can also run the desktop executable directly.

**Windows PowerShell** (default installation)

```powershell
& "$env:LOCALAPPDATA\Programs\Faderbird\Faderbird.exe" --self-test | Out-Host
```

**macOS**

```sh
/Applications/Faderbird.app/Contents/MacOS/faderbird --self-test
```

**Ubuntu**

```sh
/usr/bin/faderbird --self-test
```

**From a source checkout**

```powershell
cargo run --locked --bin faderbird -- --self-test
```

</details>

<details>
<summary>Read signal levels, loudness and true peaks</summary>

Each destination shows **This input · estimated** separately from **Full mix**. The first meter estimates the selected input’s peak after send gain, media ducking, output mode and output gain, before summing and limiting. A loud app can keep the full mix moving while your microphone is silent. **Input quiet**, **Gate closed**, **Chain quiet** and **Low send** show where to look. **Mono quiet** means the channel average fell below the signal threshold. Opposite-phase signals can cancel each other. Try **Stereo** on that output to compare. This measures signal level, so even background noise can register.

In `check_signal`, `passing` means the path is open. `signal_present` means this input’s estimated peak is at least −80 dBFS on that path. Read `status` for the reason and `contribution_peak_db` for the level. Verify the receiving device and input meter separately in Discord or your recording app.

Full mix readings include every source sent to that mix. Momentary loudness covers 400 ms and short-term loudness covers 3 seconds. Allow a few seconds for the meters to fill. A true peak near or above 0 dBTP can indicate inter-sample clipping even when the sample limiter is working. Reduce the output gain if needed. Run `faderbird check --input C1U` or call `check_signal` with the exact device ID to inspect the same path without recording audio.

</details>

<details>
<summary>Reconnect a microphone or replace a source</summary>

### When a microphone disconnects

Faderbird keeps the mix running and retries the saved microphone ID once per second. While it is unavailable, the channel shows **Retrying** and contributes silence. If you configured a **Fallback mic** in **Tune → Edit**, the backup takes over and Faderbird switches back when the original starts delivering audio frames again. The mute, solo, effects and sends belong to the channel and survive the switch. A muted device that is still delivering frames stays selected. First Call labels the backup and requires a fresh signal from the primary to verify it. Status and Signal check report the capturing device as `active_source` while controls keep using the channel’s original ID.

To keep a channel when you change USB ports or restart a player, stop the mix and select **Tune → Edit → Replace source**. Refresh the list and choose a microphone or app of the same type. Review the destinations. Send levels are retained, and the switches start off unless you choose **Restore active sends** before confirming.

Use **Signal check** to distinguish a missing mic from a closed gate. Both `get_status` and `check_signal` expose `offline`, `using_fallback` and the latest `capture_error`. Microphones and speaker captures return automatically. Re-add an app if its stream fails. If the mic gets a new ID after changing USB ports, Faderbird waits for the saved ID. If a unique same-name mic appears with a different ID, stop the mix and choose **+ Mic → Review replacement**. Verify the mic and choose whether to restore sends before confirming.

**Monitoring and reconnects.** When Faderbird Mic is connected, you can add it to a running playback mix. New sends stay off until you enable them. Faderbird Mic clocks the mix when present. Otherwise, keep the first playback output connected. If a secondary output disappears, its sends and levels stay saved while Faderbird retries the same device. Other outputs keep playing. If the missing device was also the echo reference, inputs using echo cancellation pause until it returns or you select a different reference. Signal check, CLI status and MCP show the affected devices and report `output_error` and `echo_reference_error`.

</details>

## Mixer reference

<details>
<summary>Voice effects, EQ and presets</summary>

## Voice setup

Choose **Tune** on a microphone or other input, then select a stage. Each input has its own effects. **Tune** never unmutes a source. Click a numeric value such as **120 ms**, type a number such as **137.5**, then press Enter or click the check mark. The unit stays fixed. Use the × to cancel. The **Before** trace and **After** bars show the last 3.2 seconds at the selected stage, before channel mute and routing. Both plots run from −80 to 0 dBFS. A positive change means the stage made the signal louder. Drag the gold line in either plot to adjust the threshold or limiter ceiling. A gate earlier in the chain can silence the input to later stages.

The same change over MCP uses `set_effect` with `{"input":"<device ID>","effect":"Expand","parameters":{"Release":137.5}}`. Add `"enabled":true` to enable the stage as part of the change. The tool returns the updated chain. Use `get_chain` to read current parameter limits, units and stage peaks. Each microphone has its own chain.

Start with high-pass at 80 Hz, gate at −44 dB, compression at 3 to 1 and a limiter at −1 dB. These are starting points. Adjust the threshold just above the room noise and below quiet speech. Increase hold or release if words end abruptly. Lower the threshold if the beginnings of words disappear.

- Choose a channel by its name. Click an effect to edit it, use the switch to bypass it, and drag its handle to reorder. Gain and optional mono conversion precede the rack. Balance and delay follow it. Keep the limiter last. The output mix has a linked stereo limiter with a −0.1 dBFS sample ceiling.
- For a noisy room, try noise suppression or NVIDIA Noise Removal first. Studio Voice replaces NVIDIA noise and room echo removal. Avoid two simultaneous denoisers.
- For loudspeakers, choose the actual playback device under **Routing → Echo reference**, then enable echo cancellation on the mic. De-reverb attenuates decaying sound tails. NVIDIA Room Echo Removal is another option. Use **Auto gain** for average speech level or **Normalisation** for a rolling peak target.
- In **Parametric EQ**, choose **Low**, **Mid** or **High** and edit frequency, gain and Q. The curve previews the combined gain from 20 Hz to 20 kHz. The dot shows the combined response at the selected band’s center, which can differ from that band’s gain when bands overlap. Bypassing EQ leaves the preview visible in gray. Select **Levels** for the live graph. The EQ stage in `get_chain` includes each band center and nine reference frequencies as `response_preview` points with `hz` and `gain_db`. The expander, de-esser, low-pass, pitch shift, overdrive and reverb can be adjusted separately.
- **Edit** offers mono conversion, balance, up to one second of delay, a backup microphone and hold-to-talk or hold-to-mute on F7–F10. The selected key is checked globally while mixing. The backup is used if the primary cannot open or its capture stream fails. Faderbird retries the primary while using the backup.
- **VST3 insert** accepts a trusted stereo effect installed under the system Common Files VST3 folder or the current user's Programs/Common/VST3 folder. Select it and enable the insert. While running, automatable controls appear as percentages. Each input has one insert. When mute, solo or a push key blocks the input, the insert receives silence. Tune and Signal check label the dry signal used for the insert and downstream meters. Status, Signal check and the effect chain expose this as `plugin_meter_dry`. Plug-ins run inside Faderbird and can crash it. Inserts start bypassed after relaunch. Native plug-in editor windows are not hosted.

### Save and compare voice presets

1. Select **Tune** on your input, then open **Presets** above the signal chain. Name your current sound and choose **Save**.
2. Try **Clear speech** for presence, **Warm voice** for more body or **Busy room** for noise suppression and gentle expansion. Choose **Preview** to hear a sound while mixing. Anyone on an active send can hear it too. Try more presets, then choose **Keep** or **Revert**. Leaving the preset editor cancels the preview. **Apply** commits a sound immediately. If Broadcast already removes noise, start with one of the first two.
3. Use **Swap A/B** to compare the current sound with the previous tuning. Each input has its own comparison. After a restart, only the active tuning and named presets remain.

Presets copy the order, on/off states and values of the built-in voice effects. Each input keeps its gain, mute, solo, routing, balance, delay, push key and backup device. Echo cancellation and the VST3 insert keep their settings and chain positions. You can reuse the same saved preset across inputs and then adjust each independently.

Custom presets live in `presets.json` alongside `session.json`. Choose **Replace** to overwrite an existing name, or × and **Delete** to remove it. Deleting a preset leaves the current sound intact. The three starter presets are read-only.

</details>

<details>
<summary>Routing, monitoring and loopback</summary>

## Routing

In **Routing**, select a source at left and add an output on the right. Enable the source in the center column and adjust its **Send level**. Each route has independent gain from −60 to +12 dB. **Output gain** and **Mute** apply to the whole destination. New routes start off.

On Windows, **App audio** lists active playback sessions. Helpers with the same executable path as their parent share one capture tree, so Spotify can switch between them without changing its send. Separate app instances can still have different process IDs. **Speaker audio** captures all playback on an endpoint, including notifications and calls. Both start in stereo with only the limiter active. Avoid capturing an app twice through both its process and its speaker. Direct and indirect speaker return loops are blocked. **Windows volume** changes the device master for every app. Click **Refresh** to read external volume changes.

Add headphones and enable selected sends for monitoring. Keep speaker monitoring off to prevent acoustic feedback. For a call, leave the call app off the outgoing mic mix. This is mix-minus. App capture copies a running process tree's playback without changing its Windows playback destination. App sources are session-only and start with sends off.

Faderbird serves one capture-only stereo USB Audio Class 2 microphone on loopback. The [USB/IP server](src/microphone/usbip.rs) accepts a single connection for the local controller. The [device profile](src/microphone/uac2.rs) defines the USB identity, controls and fixed 48 kHz stereo format. Both ship inside Faderbird. Faderbird connects directly to the signed usbip-win2 0.9.8.1 controller. Windows uses its built-in USB audio class driver. Closing the local connection releases the one-shot attachment without launching usbip.exe during shutdown. No VB-CABLE device is needed. Existing playback devices, including cables, remain optional destinations. USBip is a shared system driver and stays installed when Faderbird closes.

</details>

<details>
<summary>NVIDIA Broadcast</summary>

## NVIDIA Broadcast

Faderbird detects the Windows installation, audio endpoints or local gateway. The Broadcast tab appears when detected. Use **Routing → Refresh** after installing it. Open NVIDIA Broadcast and enable its local HTTP gateway at `http://127.0.0.1:18100/gateway`. The mixer can run independently when the gateway is unavailable.

1. Mix the physical microphones into Faderbird Mic.
2. In **Settings → NVIDIA Broadcast → Microphone**, choose **Use Faderbird Mic**. Leave the NVIDIA Broadcast return out of the virtual mic mix. Faderbird remembers an explicit mix choice and restores it after the virtual mic reconnects. Choose a physical mic under **Direct input** to clear that preference.
3. Adjust Noise removal, Room echo removal or Studio voice in the effects panel. Start around 65% noise removal for speech and avoid stacking denoisers. These effects process the whole mix, including music.
4. Select **Microphone (NVIDIA Broadcast)** in Discord for the processed output. Select **Microphone (Faderbird Mic)** to hear the Faderbird chain alone.

To send the Broadcast return to Faderbird Mic or a virtual cable, select a fixed physical microphone in Broadcast first and refresh devices. Faderbird blocks that return while the microphone is unknown or set to System Default.

The connection to NVIDIA uses HTTP only. Refresh after changing devices or effects outside Faderbird. The separate local CLI bridge uses stdio to reach Faderbird's authenticated HTTP server.

</details>

## Automation

Only connect trusted clients. They can start the mix, unmute inputs and send audio to other apps.

<details>
<summary>Connect an MCP client</summary>

## Control Faderbird over MCP

Open **Settings → MCP** in Faderbird. The server starts on `http://127.0.0.1:47381/mcp`. Enter a port from 1024 through 65535 and choose **Apply port**. If the port is busy, the existing listener stays active. **Stop server** stops the listener immediately. If Faderbird cannot save that choice, it warns that the server may start again when the app reopens. Use **Retry saving stop** or `faderbird ui press retrySavingStop` after the file is writable. Changing ports or stopping MCP leaves audio running.

- **Local stdio clients** can launch `%LOCALAPPDATA%\Programs\Faderbird\Faderbird.exe` with the single argument `--mcp-stdio`. Expand the path for clients that require an absolute filename. This mode serves tool discovery without opening a second window. Each call reads the current port and key. Leave the desktop app running.
- **Streamable HTTP clients** can use **Copy URL** and **Copy key**. Use the key as a bearer token in the Authorization header. Update these clients after changing the port or choosing **Replace key**. The server accepts native clients only, rejects requests with an Origin header and uses stateless JSON responses. It does not open an event stream.
- The server stores the port, enabled state and Windows DPAPI-protected key in `%LOCALAPPDATA%\VoxArc\mcp.json`. Unix builds store settings under `~/.config/voxarc` and restrict the local MCP file to mode 0600. Programs running as your user can use this key. Only give access to trusted clients. They can unmute, start mixing, route application audio, enable scanned plug-ins and change NVIDIA settings. The MCP tab shows call count and the last command. The tools never return audio samples, key material or a driver installer.

</details>

<details>
<summary>Use faderbird and browse the command reference</summary>

## Use the command line

Go to **Settings → MCP → Open CLI** for a connected prompt. When MCP is off, **Start server + CLI** enables it and opens the prompt. Run `help` to see command groups or `exit` to leave. On macOS, allow Faderbird to control Terminal when prompted. This prompt understands Faderbird commands only. Omit the leading `faderbird` when using it.

Choose **Install CLI** to add `faderbird.exe` to your Windows account in `%USERPROFILE%\.local\bin`. When you choose **Launch Faderbird** in the standard Windows installer, the app refreshes an existing CLI only if its hash matches the saved installation receipt. Ordinary launches leave the CLI unchanged. If the refresh fails, choose **Reinstall CLI**.

The public Windows command requires the standard desktop installation in `%LOCALAPPDATA%\Programs\Faderbird`. For a custom install or a development build, use **Open CLI** to run the bundled command beside that desktop. The desktop app and its server must be running to control live audio. The command uses Faderbird's stdio bridge and follows the active MCP port and key. It never needs a key on the command line.

In these PowerShell examples, replace `C1U`, `G321` and `Headphones` with names from `faderbird devices`. Run commands individually. Some examples unmute inputs, start audio or change system volume.

```powershell
faderbird status
faderbird cli search "microphone gain"
faderbird schema effect set
faderbird chain --input C1U
faderbird check --input C1U
faderbird preset list --input C1U
faderbird preset save --input C1U --name "Desk mic"
faderbird preset apply --input C1U --name "Clear speech"
faderbird preset swap --input C1U
faderbird effect set --input C1U --effect Expand --param Release=145
faderbird input set --input C1U --mute true
faderbird input set --input C1U --mute false
faderbird output set --output voxarc:mic --mode mono
faderbird output set --output voxarc:mic --mode stereo
faderbird send set --input C1U --output voxarc:mic --enabled true --gain-db -3
faderbird send set --input C1U --output voxarc:mic --gain-db -6
faderbird output set --output voxarc:mic --duck-db 12
faderbird status
faderbird chain --input G321
faderbird devices --json
faderbird volume set --output Headphones --percent 40
faderbird broadcast mix
faderbird broadcast effect --effect noise_removal --enabled true --param strength=0.65
faderbird broadcast status --json
faderbird tools --json | ConvertFrom-Json
'{"running":true}' | faderbird call set_mix - --json
```

Use `status --json` for left and right dBFS readings and held peaks under `inputs[].processed_stereo` and `outputs[].stereo`. Silence is null. `check_signal` also reports the stereo values for the selected input and each output route. The original peak field for inputs remains post-mute.

`faderbird status` and `faderbird check --input C1U` show mix readiness, Faderbird Mic, autosave and **Why silent?** guidance. Add `--json` for the same fields as `get_status` and `check_signal`.

- Wait for both `running` and `stopping` to be false before a standby-only change. While `stopping` is true the audio worker is still closing devices.
- `microphone.state` is `unsupported`, `setup_needed`, `installing`, `connecting`, `offline` or `connected`. Check `microphone.configured` to see whether the mix uses Faderbird Mic. A playback-only mix can run without it.
- `autosave.state` is `idle`, `pending`, `retrying` after a failed write, or `paused` after a failed load. Check `autosave.pending` for queued writes. Recovery details and confirmations stay in the desktop app.
- `inputs[].why_silent` in status and `why_silent` in check give the main output ID, status, summary and suggested desktop action, if any. Check `routes[].why_silent` for other destinations. `first_quiet_effect` on the input or check result identifies the first enabled stage that drops the signal below −80 dBFS in a quiet chain. It uses the effect ID from `get_chain`, or null when no stage can be identified.

To switch several sends together, read `faderbird status --json` or call `get_status` first. Copy exact IDs from `inputs[].id` and `outputs[].id`. For each input, set `expected_enabled` to `true` if its `sends` array contains that output ID, otherwise `false`. Check `send_gain_db` for the saved level. Set `enabled` to the state you want.

This PowerShell example takes a call app out of the virtual mic mix and sends it to headphones. Replace both placeholder IDs, check the current switches, and review the routes before running it. **Applying can send live audio immediately.**

```powershell
faderbird status --json
'{"patches":[{"input":"CALL_APP_ID","output":"voxarc:mic","expected_enabled":true,"enabled":false},{"input":"CALL_APP_ID","output":"HEADPHONES_ID","expected_enabled":false,"enabled":true}]}' | faderbird send apply - --json
```

For an input with a backup mic, review both IDs and the current capture state before enabling a send. Copy the input’s `capture_review` object, including its revision, from status into the patch as `expected_capture`. If the backup ID changes or the mic switches, even briefly, review again. You can still turn off sends for a closed app.

MCP `set_sends` accepts the same JSON object. A missing ID, duplicate cell, stale switch or feedback loop rejects the whole batch. Read status again before retrying. A successful call returns the updated status and keeps all send levels, mute and solo settings.

For a mode change, use the exact `outputs[].id` from `faderbird status --json` or `get_status`. Choose `--mode stereo`, `--mode mono` or `--mode swap`. The equivalent MCP call is `set_output` with `{"output":"<output ID>","mode":"swap"}`. You can include `gain_db` and `mute` in the same call. An invalid mode leaves all settings unchanged. Read `outputs[].mode` in status or `routes[].mode` in `check_signal`.

Use `faderbird output set --output voxarc:mic --duck-db 0` to disable ducking. In MCP, call `set_output` with `{"output":"voxarc:mic","duck_db":12}` to set a 12 dB drop. In `get_status` and `status --json`, `outputs[].duck_db` is the configured amount and `outputs[].duck_reduction_db` is the live reduction. Both use positive dB values. In `check_signal`, each route’s `duck_reduction_db` applies to the selected input only and is zero for microphones and blocked sends.

| CLI | MCP |
| --- | --- |
| `output set --output voxarc:mic --duck-db 12` | `set_output` |
| `profile list [--name Desk]` | `list_profiles` |
| `profile save --name Desk [--replace true]` | `save_profile` |
| `profile recall --name Desk --confirm true` | `recall_profile` |
| `profile delete --name Desk --confirm true` | `delete_profile` |
| `input replace --input OLD_ID --replacement NEW_ID [--restore-sends true --expected-send ID …]` | `replace_input` |
| `send apply '{...}'` or `send apply -` | `set_sends` |
| `output set --output OUTPUT_ID --mode mono` | `set_output` |
| `preset preview --input C1U --name "Clear speech"` | `preview_preset` |
| `preset finish --input C1U --name "Clear speech" --keep false` | `finish_preset_preview` |

Run `devices` before reviewing hardware or replacing a source. Use the exact replacement ID. Replacement and profile recall require standby. Replacement keeps mute and tuning and disables sends by default. Audition changes live sound and opens Tune. Leaving the preview cancels it.

To retain active sends, review the old input’s `sends` array in `faderbird status --json` first. Pass each reviewed destination ID once with `--expected-send`. For example, if the only reviewed sends are Faderbird Mic and your headphones, use the following command with the exact IDs.

```powershell
faderbird input replace --input OLD_ID --replacement NEW_ID --restore-sends true --expected-send voxarc:mic --expected-send HEADPHONES_ID
```

For MCP, pass `restore_sends: true` and the reviewed `get_status` array as `expected_sends`. Order does not matter. A missing list, duplicate ID or changed set of active destinations cancels the replacement. Review the new status before retrying. For an empty list, omit restoration or pass `--expected-sends '[]'` with `--restore-sends true`.

The `--input` and `--output` flags accept exact device IDs or unambiguous parts of a device name. For automation use IDs from `status --json` or `devices --json`. Every MCP tool is available as `faderbird call TOOL_NAME` with a single quoted JSON object or a dash for stdin. Raw calls, `send apply` and output mode changes require exact IDs. Use `--param 'Low gain=-1.5'` for parameters containing spaces and `--control 12=0.5` for VST3 automation. Repeat these flags to set multiple values. Errors go to stderr with a nonzero exit code.

### Local desktop controls

Run `faderbird ui list` to read the open Faderbird window’s accessible controls as JSON. This works with MCP stopped. Use the CLI from the same installation as the window. In `faderbird shell`, omit the leading `faderbird`.

- **Windows** uses UI Automation. Run `faderbird ui open` to restore the tray window or launch Faderbird normally if closed. Wait for the window before listing controls. No other UI command starts the app.
- **Linux (experimental)** requires an open window in your desktop session with AT-SPI enabled. On Ubuntu, the optional packages are `python3-gi`, `gir1.2-atspi-2.0` and `at-spi2-core`. The helper uses `/usr/bin/python3` in isolated mode. A virtual environment does not supply these bindings.
- **macOS (experimental)** requires an open Faderbird window. In **System Settings → Privacy & Security**, allow the terminal or other host you trust to use **Accessibility** and **Automation → System Events** when prompted. The helper uses the system’s `osascript`.

| Command | Effect |
| --- | --- |
| `faderbird ui press ID` | Press a button or toggle a switch. For example, `faderbird ui press nav0` opens Mixer. |
| `faderbird ui set ID VALUE` | Set editable text, a number within a slider’s range, or a switch to `on` or `off`. |
| `faderbird ui focus ID` | Request focus for a control. |
| `faderbird ui scroll ID` | Scroll the control into view if the platform supports it. |

For `ID`, use the listed `selector` or an exact, unique name such as `"name:Open CLI"`. Refresh the list after changing views. Temporary `node:` selectors belong to the current view. The list includes switch, selection and numeric state when available. Password controls are excluded. Disabled controls and ambiguous matches fail. A successful dispatch means the request was sent. Check the resulting state before continuing.

Listing, pressing and setting never request foreground focus or simulate keystrokes. The desktop still handles confirmations. Recording, driver actions, server keys, settings and updates stay local. Neither the desktop tree nor these UI actions are exposed over MCP.

### Command reference

Use `tools/list` for exact argument schemas. The following commands act on the same session as the UI.

| Purpose | Tools |
| --- | --- |
| Inspect the running mix, levels and available device IDs | `get_status`, `list_devices`, `check_signal` |
| Reconnect the installed microphone and start or stop processing | `connect_microphone`, `set_mix` |
| Manage sources, gain, mute, solo, balance, mono, delay, fallback and hotkeys | `add_input`, `set_input`, `replace_input`, `remove_input` |
| Manage destinations, monitoring, mix-minus and echo reference | `add_output`, `set_output`, `set_playback_volume`, `remove_output`, `set_send`, `set_sends`, `set_echo_reference` |
| Inspect, set, reset and reorder effects, select VST3 and automate controls | `get_chain`, `set_effect`, `move_effect`, `set_plugin` |
| List, save, preview, apply, compare and remove voice presets | `list_presets`, `save_preset`, `preview_preset`, `finish_preset_preview`, `apply_preset`, `swap_preset`, `delete_preset` |
| Review, save, recall and remove mix profiles | `list_profiles`, `save_profile`, `recall_profile`, `delete_profile` |
| Read and configure NVIDIA devices, effects, camera modes and mix routing | `get_broadcast`, `set_broadcast_device`, `set_broadcast_effect`, `set_broadcast_resolution`, `route_broadcast_mix` |

Use `preset save --input C1U --name "Desk mic" --replace true` to update a saved sound. To remove it use `preset delete --name "Desk mic" --confirm true`. The corresponding MCP arguments are `replace` and `confirm`. Both require an explicit true value to overwrite or delete.

For a silent Discord mic, call `get_status` and find your microphone’s input ID. Check its mute flag, sends, solo settings and peak. Use `set_send` with that input ID, output `voxarc:mic` and enabled set to true. Confirm the output has a signal while speaking. Newly added MCP sources start with sends off. Audio changes go to the live worker asynchronously. Check status after topology changes. The server settings, Windows defaults and driver installation stay under local control.

</details>

## Development and delivery

<details>
<summary>Build, test and publish Faderbird</summary>

Use Python 3.11 or newer, stable Rust with rustfmt and Clippy, and the native dependencies below. Run `python tools/preflight.py` before opening a PR. It checks release metadata, the generated notices, formatting, strict Clippy and tests. On Windows it also exercises the portable audio backend. Install [actionlint](https://github.com/rhysd/actionlint) to lint workflows locally. CI runs that check on every change.

- `python tools/preflight.py --quick` runs the checks that require no Rust compilation.
- `python tools/preflight.py --test` runs Clippy and tests for the current platform.
- On x64 Windows with MSVC, run `python -B tools/check_vst3.py` after `cargo test --locked`, as **Desktop builds** does. The [VST3 helper](tools/check_vst3.py) builds the locked `vst3` crate’s gain example in a temporary directory. It runs only `dsp::tests::plugin_gain` and `dsp::tests::external_insert` there. Both must pass.
- Before tagging, pass `--tag vX.Y.Z` with the intended version. After packaging, check the installers in `dist` with the matching option below or `--package all` for the combined download. Each installer must be 1 KiB to 512 MiB inclusive.

| Preflight option | Required filename | Header |
| --- | --- | --- |
| `--package Windows` | `Faderbird-X.Y.Z-windows-x64-setup.exe` | PE |
| `--package macOS` | `Faderbird-X.Y.Z-macos-arm64.pkg` | XAR |
| `--package Linux` | `Faderbird-X.Y.Z-linux-amd64.deb` | Debian |

### Find CI results and installers

The [Desktop builds](https://github.com/mynameistito/faderbird/actions/workflows/build.yml) workflow runs **Preflight** first. On ordinary pull requests, a successful preflight starts three packaging jobs and three lint and test jobs. Windows tests both audio backends in one job and runs the VST3 gain check. Open the PR run and scroll to **Artifacts** to download test installers for seven days. Windows and Linux PR installers use faster compression and can be larger than release downloads.

When a PR from this repository lands on `main` via a merge commit, **Plan push builds** can reuse all seven successful results. The merged files must match the PR, the PR must have tested against the previous tip of `main`, and all six native jobs must have reported exact Rust cache hits. In that case the skipped jobs on `main` are expected. The PR run holds the test results and installers.

Squash merges, rebase merges, missing checks, mismatched or duplicate native jobs and cold caches trigger a full rebuild. Changes to workflows, tooling, packaging, Cargo configuration, `build.rs`, `Install.ps1`, `assets/faderbird.rc` or `assets/brand` also trigger a full rebuild. To build fresh installers without publishing, choose **Actions → Desktop builds → Run workflow** on `main`. Release builds always run the full checks.

### Prepare a desktop release

After a PR merges into `main`, **Prepare release** updates one generated PR from all merged PRs since the current version tag. Use a short, user-facing PR title. It becomes a release note. The highest bump wins.

| Change | Automatic bump | Override label |
| --- | --- | --- |
| Breaking change (`breaking` label or a `type!:` or `type(scope)!:` title such as `fix!:`) | Major | `release:major` |
| Feature (`feat/`, `feature/`, `feat:` or `enhancement`) | Minor | `release:minor` |
| Fix or other change | Patch | `release:patch` |
| Documentation or CI (`docs/`, `ci/`, `docs:`, `ci:` or `documentation`) | None | `release:none` |

Use one override label per PR. `skip-changelog` hides the note while retaining the bump. Direct pushes do not contribute PR notes. If you change labels after merging, run **Prepare release** again.

**Manual bump** — Open **Actions → Prepare release → Run workflow**, select `main`, then choose `patch`, `minor` or `major`. An exact version such as `0.4.2` takes priority. The override persists across merges for this release. Choose `keep` to refresh without changing the override. Choose `auto` with the version field empty to recalculate from PRs. If none qualify, the workflow closes its generated PR and clears the override. You can also use `gh workflow run prepare-release.yml --ref main -f bump=patch`.

Automatic release previews run preflight and check that the notes are current. They skip native jobs when the diff contains only release notes and the exact generated version edits in the manifest, lockfile and macOS plist. To test installers before merging, run **Desktop builds** on `automation/faderbird-release` with the metadata-only option unchecked.

Review the version and [release notes](RELEASE.md) in the generated PR. Change the source PR titles or labels and regenerate to correct individual entries. Edit the [template](packaging/release-template.md) on main for standing guidance. Avoid committing to the generated branch. The workflow stops if it detects manual edits.

**Merging the generated PR publishes the release.** The [desktop workflow](.github/workflows/build.yml) runs strict linting, tests, the native self-test and packaging on Windows, macOS and Ubuntu. After all three builds pass, it tags the merge commit and publishes the installers, SHA-256 manifest and dependency notices. If main advances before you merge, wait for the PR to refresh. Publication checks its base again and stops on stale notes. Once published, the workflow checks for any PRs merged during packaging.

Automatic runs of **Prepare release** wait for the current version to be fully published. The workflow rejects manual bumps until then.

- **Pending publication.** If the release lookup returns 404 or `published_at` is null or blank, check the `release` job in **Desktop builds**.
- **Missing tag.** Check **Desktop builds**. Push `vX.Y.Z` at the verified release commit only if the tag is missing from `origin`. Never move an existing tag.
- **Incomplete uploads.** On the existing release, restore missing or invalid files from the tagged build. Check for `SHA256SUMS`, `THIRD-PARTY-NOTICES.txt` and exactly one installer per platform. Each installer needs a valid asset ID, size and SHA-256 digest.
- **Draft or prerelease.** Verify the files, then publish the release as stable.

Rerun **Prepare release** once the stable release is complete.

Run `python tools/notices.py` after changing dependencies and review the resulting notices and About inventory. Before public distribution, test on native hardware, arrange signing, review licenses and replace the prototype USB identity. CI does not install drivers.

On macOS install the Xcode command line tools. On Ubuntu see the development packages in [the build workflow](.github/workflows/build.yml). Use stable Rust and run `cargo build --release --locked`. Run `bash packaging/unix.sh` for a native installer or launch `target/release/faderbird` with `faderbird-cli` alongside it. The Windows build can exercise the CPAL code using `cargo test --locked --features portable`. It still uses Windows for system integration.

## Build and verify on Windows

Use stable Rust MSVC and the Visual Studio C++ tools on 64-bit Windows. The dependency lockfile and Rune revision are pinned. Run these commands from the project folder.

```powershell
cargo build --release --locked
cargo test --locked
cargo clippy --all-targets -- -D warnings
cargo run -- --snap target/mixer.png --tree target/tree.json
.\Install.ps1
```

Quit Faderbird before reinstalling. With Inno Setup 6 installed, run `.\packaging\windows.ps1` to build the per-user EXE under `dist`. On first launch Faderbird adds physical microphones and mutes all but the first. Settings are saved to `%LOCALAPPDATA%\VoxArc\session.json`. To reset, quit Faderbird and rename that file.

The separate developer helper `.\Install.ps1` copies the local build and creates a Start menu shortcut. It imports a legacy Blood session and MCP configuration only when the corresponding Faderbird file is absent. It migrates the main cable bus to Faderbird Mic while retaining sends and headphone buses.

The release installer excludes the USBip driver. Choosing driver setup in Routing downloads the pinned 0.9.8.1 x64 release on demand. The app checks SHA-256 and Authenticode before launching the installer. Only the driver installer requests elevation. To verify without installing, run `cargo test verify_package -- --ignored`. The USB identity uses a prototype product ID for local use. Obtain a dedicated VID/PID and review third-party licensing before distribution.

**Never run all ignored tests together.** Run hardware tests outside calls. The hardware test opens mics, a muted cable mix and a muted headphone mix. The round-trip test plays a quiet test signal only to the cable. The NVIDIA Broadcast test only reads local state. `verify_published_installer` downloads and verifies the latest installer from GitHub.

For the Faderbird Mic hardware checks, leave the app open with its mix stopped. Run `cargo test standby_capture -- --ignored` to check for silent frames from the installed device. Run `cargo test windows_tone -- --ignored` outside calls to attach a temporary test microphone, route a quiet tone through the same implementation, and verify the signal via raw WASAPI. Windows can change its default input after attaching a USB device. Check Sound settings after the test. Windows microphone enhancements or call-app suppression may filter sustained tones in normal mode.

**Optional timings.** Use release mode and list the matching tests first.

```powershell
cargo test --release --locked --bin faderbird benchmark_ -- --ignored --list
```

Run the next command only if the list contains exactly these four tests.

- `audio::benchmark::benchmark_mixer_pipeline`
- `audio::tests::benchmark_mixer_sends`
- `dsp::tests::benchmark_dsp_chain`
- `signal::tests::benchmark_loudness_windows`

```powershell
cargo test --release --locked --bin faderbird benchmark_ -- --ignored --nocapture
```

</details>

## License and credits

Open **Settings → About** to search by package, version or license. Select a license to read the bundled notices offline. Links marked ↗ open a project page or download its source. See [third-party credits](THIRD_PARTY.md) and the [complete notices](THIRD-PARTY-NOTICES.txt). Faderbird's own code is [MIT licensed](LICENSE).
