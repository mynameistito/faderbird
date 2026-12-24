# Faderbird gateway

`gateway` is a standalone Blood 0.0.22 package. Desktop and MCP code can share Broadcast state and actions. Keep the update flow behind desktop user actions.

## NVIDIA Broadcast

- `broadcast_detected()` checks the Windows installation and local TCP listener. `is_broadcast_endpoint(name)` lets the caller recognize NVIDIA's return in an audio device scan.
- `Broadcast.empty()` provides the initial snapshot. Its `devices` and `state` fields are JSON values and `transport` is `"HTTP"` after a successful request. `mix_device()` and `through_mix()` recognize the explicit Faderbird microphone.
- Use `request_broadcast(snapshot, action, app_version)` on a worker. Actions are `.Refresh`, `.Device { kind, id }`, `.Effect { id, enabled, params }`, and `.Resolution { id, size }`. `BroadcastKind` covers camera, microphone, and speaker. Replace the cached snapshot only on success. The caller owns serialization of requests, UI state, and feedback-loop checks in the audio graph.
- `broadcast_conflicts(id)` lists mutually exclusive effects. `validate_broadcast_effect(state, id, enabled, params)` can validate MCP input before queuing an action. The request validates it again before dispatch.

The gateway connects directly to the fixed loopback port and uses `initialize`, `notifications/initialized`, and `tools/call`. Requests and replies use bounded time and response sizes. The Broadcast APIs need Blood host networking, polling, and clock services. Discovery also uses the filesystem and environment.

## Desktop updates

1. Resolve the app-owned cache with `update_cache_dir()` or pass an absolute update-cache directory. Call `expire_installers(cache)` during a manual check, then `check_update(app_version)` on a worker. `None` means the app is current. An `UpdateOffer` exposes `version()`, `notes()`, `filename()`, `bytes()`, and `megabytes()`.
2. When the user requests a download, call `stage_update(offer, cache)` on a worker. Keep the returned `StagedInstaller` for the confirmation screen. `discard_installer(move package)` cleans up a canceled download.
3. When the user confirms installation, call `prepare_installer(move package)` on a worker. It reopens and verifies the installer. On Windows it also holds handles that deny writes and deletion of the installer file until handoff.
4. Save the latest desktop session. If it succeeds, call `handoff_installer(move prepared, true)`. Otherwise use `cancel_installer(move prepared)` or pass `false` to handoff to surface `UpdateError.SaveFailed`. Both clean up the staging files.
5. `InstallerHandoff` returns `path`, `launched`, `quit_desktop`, and an optional `apt_command` for display and copy on Linux. Quit the Windows desktop only after a successful handoff. Windows opens interactive setup with `/NORESTART`. macOS opens Installer, and Linux opens a graphical package installer when available. The package is retained for the installer.

Windows desktop startup can hold `DesktopUpdateLock.acquire()` until shutdown and `DesktopUpdateLock.release(move lock)` on shutdown. In a Windows native application, allow the package's FFI and provide `gateway.InstallerWindows` at the application entry point. The same service is required by `prepare_installer`, `cancel_installer`, and `handoff_installer`.

Public GitHub releases use the system curl with HTTPS and certificate verification. The optional private-release fallback uses an already authenticated GitHub CLI. All update operations return `UpdateError`, with a display string from `message()`.
