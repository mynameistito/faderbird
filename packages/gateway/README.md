# Faderbird gateway

`gateway` is a standalone Blood 0.0.22 package. Desktop and MCP code can share Broadcast state and actions. Keep the update flow behind desktop user actions.

## NVIDIA Broadcast

- `broadcast_detected()` checks the Windows installation and local TCP listener. `is_broadcast_endpoint(name)` lets the caller recognize NVIDIA's return in an audio device scan.
- `Broadcast.empty()` provides the initial snapshot. Its `devices` and `state` fields are JSON values and `transport` is `"HTTP"` after a successful request. `mix_device()` and `through_mix()` recognize the explicit Faderbird microphone.
- Use `request_broadcast(snapshot, action, app_version)` on a worker. Actions are `.Refresh`, `.Device { kind, id }`, `.Effect { id, enabled, params }`, and `.Resolution { id, size }`. `BroadcastKind` covers camera, microphone, and speaker. Replace the cached snapshot only on success. The caller owns serialization of requests, UI state, and feedback-loop checks in the audio graph.
- `broadcast_conflicts(id)` lists mutually exclusive effects. `validate_broadcast_effect(state, id, enabled, params)` can validate MCP input before queuing an action. The request validates it again before dispatch.

The gateway connects directly to the fixed loopback port and uses `initialize`, `notifications/initialized`, and `tools/call`. Requests and replies use bounded time and response sizes. The Broadcast APIs need Blood host networking, polling, and clock services. Discovery also uses the filesystem and environment.

`action(snapshot, name, args_json)` accepts the five Broadcast MCP tool names and validates their argument objects. Use `broadcast_json(snapshot)` for the MCP result and `mic_name(snapshot)` and `pending_mic_name(snapshot, action)` when checking the audio graph. The caller checks that Faderbird Mic is attached and that a requested microphone change would preserve an acyclic audio path.

## Desktop worker

Wrap the desktop event loop in `with_worker(app_version, cache, body)` with `std.sys.Host`, `std.tasks.PoolTasks`, and `gateway.InstallerWindows` from the app root. The callback receives a borrowed `Worker`. `worker.submit(move job)` returns false when its queue is full or closed. Pump `worker.poll()` until it returns `None` on each UI tick. HTTPS and NVIDIA RPC run on separate workers.

- Submit `.Broadcast { id, snapshot, action }` and handle `.Broadcast { id, result }`. Correlate completions by ID and replace the app snapshot only on success.
- Submit `.CheckUpdate`, `.DownloadUpdate`, and `.CancelUpdate` in response to desktop actions. The worker emits `.Update { status }` with the phase, detail, and offer metadata. Cancel clears the current offer or any staged or prepared file after the current update operation finishes.
- Submit `.PrepareInstall` after the user confirms installation. The worker verifies and holds the installer, then emits `.SaveBeforeInstall { ticket }`. Flush the latest session in the app and reply with `.FinishInstall { ticket, saved }`. A stale ticket leaves the pending handoff untouched. A failed save discards it.
- Handle `.InstallerStarted { handoff }` according to the platform, including quitting the Windows desktop on success. `.OpenReleases` asks the system to open the fixed GitHub Releases URL and reports `.ReleasesOpened { result }`.

## Synchronous update operations

The desktop worker drives the same operations and resolves Windows tool paths before entering the fork.

1. Resolve the app-owned cache with `update_cache_dir()` or pass an absolute update-cache directory. Call `expire_installers(cache)` during a manual check, then `check_update(app_version)`. `None` means the app is current. An `UpdateOffer` exposes `version()`, `notes()`, `filename()`, `bytes()`, and `megabytes()`.
2. When the user requests a download, call `stage_update(offer, cache)`. Keep the returned `StagedInstaller` for the confirmation screen. `discard_installer(move package)` cleans up a canceled download.
3. When the user confirms installation, call `prepare_installer(move package)`. It reopens and verifies the installer. On Windows it also holds handles that deny writes and deletion of the installer file until handoff.
4. Save the latest desktop session. If it succeeds, call `handoff_installer(move prepared, true)`. Otherwise use `cancel_installer(move prepared)` or pass `false` to handoff to surface `UpdateError.SaveFailed`. Both clean up the staging files.
5. `InstallerHandoff` returns `path`, `launched`, `quit_desktop`, and an optional `apt_command` for display and copy on Linux. Quit the Windows desktop only after a successful handoff. Windows opens interactive setup with `/NORESTART`. macOS opens Installer, and Linux opens a graphical package installer when available. The package is retained for the installer.

Windows desktop startup can hold `DesktopUpdateLock.acquire()` until shutdown and `DesktopUpdateLock.release(move lock)` on shutdown. In a Windows native application, allow the package's FFI and provide `gateway.InstallerWindows` at the application entry point. The same service is required by `prepare_installer`, `cancel_installer`, and `handoff_installer`.

Public GitHub releases use the system curl with HTTPS and certificate verification. The optional private-release fallback uses an already authenticated GitHub CLI. All update operations return `UpdateError`, with a display string from `message()`.
