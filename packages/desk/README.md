# Faderbird desktop

The desk package renders the native Blood desktop. It borrows a mixer snapshot and returns tool requests for the application to dispatch. The test harness uses synthetic device names and meter values and applies session edits in memory.

## Window integration

Add `desk` and `mixmodel` to the same Blood workspace. The application entry point provides `ui.WindowHost` and, if it uses the Windows HWND, `desk.WindowsHandle`. Set `allow_ffi: true` on the application's dependency on `desk`. Declare `ffi: Ffi {}` in the application's manifest if it does not already declare other FFI symbols. The desk manifest declares access to the native UI and its resize callback.

- `desk.View.open(software_rendering: bool = false) -> Option<desk.View>` opens the window on the calling thread. Pass true when launching with WARP to skip idle software redraws.
- `view.tick(state, repaint, wait_ms) -> desk.Frame` waits up to `wait_ms` for native events, presents changed frames and drains `actions` in event order. Pass `repaint: true` when the snapshot changes. The defaults request a redraw with no wait. Dispatch each `Action { name, args }` through the application. `args` always contains a JSON object. Feed updated mixer state and errors back through the next snapshot.
- `view.desktop_request(state, request)` resolves a local CLI selector against the current window. A request may list controls, move focus, scroll, press or change a value. Dispatch returned actions through the same checks as keyboard and pointer input.
- `Frame.open` reports whether the native shell exists. `Frame.close_requested` is a close-window event. Call `view.hide()` to keep the window and mix alive in the tray, or `view.close()` to release it. Call `view.show()` from the same thread to restore the window.
- `view.native_handle() -> u64` returns the Windows HWND while open. On other targets and after close it returns zero.
- `view.start_setup()` opens First call at the microphone step for setup launches.
- `view.copy_text(text: str) -> bool` writes to the native clipboard. Resolve the URL or key in the application when dispatching `ui_mcp_copy` and pass the resolved text directly to this method.
- `desk.State` defaults every field. Supply the current `session` and `devices` first, then populate diagnostic projections such as `input_meters` and `output_meters` as those become available. These projections use exact IDs. `InputMeter.backup_review` takes the same `mixmodel.CaptureReview` the action dispatcher validates.

## Application-only actions

The other action names and argument shapes follow the mixer MCP tools. The desktop emits the following additional requests for features owned by the application.

| Action | JSON fields |
| --- | --- |
| `ui_install_microphone`, `ui_repair_microphone` | None |
| `ui_set_desktop` | One of `login`, `minimized`, `close_to_tray`, `software_rendering` as a boolean |
| `ui_quit` | None |
| `ui_mcp_configure` | `running` as a boolean, optional integer `port` and boolean `replace_key` |
| `ui_mcp_copy` | `item` is `url` or `key` |
| `ui_mcp_open_cli`, `ui_mcp_install_cli` | None |
| `ui_self_test` | None |
| `ui_compare_record` | `input` and nullable `effect` |
| `ui_compare_render` | `input` and nullable `effect` for the current take |
| `ui_compare_play` | `input`, `output`, nullable `effect` and boolean `after` |
| `ui_compare_stop` | None. Stop the active recording or playback. |
| `ui_compare_discard` | None. Clear the current take, including when the user leaves comparison. |
| `ui_retry_session_load`, `ui_retry_session_save`, `ui_recover_session` | None |
| `ui_check_updates`, `ui_cancel_update`, `ui_open_release`, `ui_open_licenses` | None |
| `ui_download_update` | `version` of the currently offered release |
| `ui_install_update` | `version` of the verified release and `confirm: true` |
| `ui_copy_install_command` | None. Copy the available command through `view.copy_text`. |

The application validates devices, live state, and reviewed routes when it dispatches actions. Comparison playback uses a currently connected, eligible headphone output.

Project the update worker into `State.updater`. Set `phase: .Verified` only after verification succeeds. The install confirmation applies to that release version. Project comparison worker activity into `State.comparison` with the source ID, state flags, and before/after envelope data.

## Native fixture

From the repository root with Blood 0.0.22 and its native compiler toolchain, run `blood run desk.main`. The desktop fixture exercises window lifecycle, editing, routing, and layout without opening audio devices. To capture a fixture, build `desk.main` and run the resulting binary with `--snap target/tune.png tune --1x`. Add `--minimum` for the smallest supported client area.
