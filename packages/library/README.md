# Library

`library` is the Blood 0.0.22 persistence package for the Faderbird mixer. It uses the VoxArc session JSON, version 1 profile document, and array of saved presets. The package uses `mixmodel` for session decoding and validation.

Names retain the earlier Unicode lowercase matching, including contextual Greek sigma. See the [Unicode data notice](UNICODE-NOTICE.txt).

## Settings and filesystem

Use `SettingsPaths.platform_default()` with `std.sys.Env` to locate the existing settings under `%LOCALAPPDATA%\VoxArc` on Windows or `$HOME/.config/voxarc` on macOS and Linux. For an alternate directory, call `SettingsPaths.in_dir(dir)` and pass its `session`, `profiles`, and `presets` paths to the respective stores. Both helpers only compute paths.

Tests should provide `std.sys.SystemFs` and `std.sys.SystemEnv`, create a directory with `std.r#test.TempDir.with_prefix`, and supply its path to `SettingsPaths.in_dir`. To test without disk I/O, use `std.sys.MemFs` and pass paths directly to the store operations. See [the isolated tests](src/__tests__/library_tests.blood).

```blood
let paths = library.SettingsPaths.in_dir(settings_directory)
let (store, outcome) = library.SessionStore.open(paths.session)
let profiles = library.Profiles.open(paths.profiles)
let presets = library.Presets.open(paths.presets)
```

File operations require `std.sys.Fs`. Fallible operations return `library.Error { message: str }`. When declaring `library` as a dependency, grant it `.Fs` and include `.Env` if calling `SettingsPaths.platform_default`.

## Sessions and recovery

| API | Behavior |
| --- | --- |
| `parse_session(json: str) -> mixmodel.Session` | Decode and normalize a saved session. |
| `load_from(path: str) -> LoadOutcome` | Return `.Loaded(session)`, `.Missing`, or `.Failed(message)`. |
| `save_to(path: str, session: mixmodel.Session)` | Export a session to an explicit path. Session-only app sources are excluded. |
| `SessionStore.open(path: str) -> (SessionStore, LoadOutcome)` | Load once and record whether autosave needs recovery. |
| `SessionStore.ephemeral() -> SessionStore` | Start a store without a persistence path. |
| `store.save(session)` | Save immediately when recovery allows it. |
| `store.resume_mix() -> bool` and `store.remember_mix(running: bool)` | Read and update the sibling `session.running` marker. |
| `store.schedule(now_ms: u64)` and `store.pending_at() -> Option<u64>` | Debounce writes by 350 ms and expose the current deadline. |
| `store.flush_due(now_ms, session) -> bool` | Run due work. The result signals that the autosave warning should be refreshed. |
| `store.flush_now(now_ms, session) -> bool` | Flush pending changes immediately. The success result indicates whether a prior warning was cleared. |
| `store.flush_for_update(now_ms, session)` and `store.flush_on_exit(now_ms, session)` | Flush pending work from the updater or application exit. A failed update flush is returned to the caller. |
| `store.retry_load(now_ms) -> LoadOutcome` | Retry from disk after repair. If a previously unreadable file is gone, reschedule any deferred edit. |
| `store.backup_and_replace(session) -> Option<str>` | After caller confirmation, keep an exclusive backup of any original bytes and publish the replacement. Return the backup path when one was made. |

Supply monotonic milliseconds to every deadline operation, for example `std.sys.Clock.now() / 1000000`. Failed saves retry after 5 seconds. Use `store.is_blocked()`, `store.load_error()`, `store.save_error()`, and `store.file_name()` for local UI. `store.autosave_status()` returns a JSON-serializable state, pending flag, and message for clients. `store.confirm_replace` holds the local UI confirmation state and is reset when retrying or replacing.

Atomic publication stages an exclusive sibling file, writes and flushes it, closes it, and renames it over the destination. Existing symlinks to regular files are followed and checked again before publication. Dangling links and invalid stores surface as errors.

## Profiles

`Profiles.open(path)` loads the version 1 document. Use `problem() -> Option<str>`, `items() -> Vec<Profile>`, `len() -> u64`, `is_empty() -> bool`, and `find(name) -> Option<Profile>` to query it. An unreadable file pauses mutations until the file is repaired and the store reopened.

- `profiles.save(session, name, replace: bool) -> SaveSummary` returns the saved name, whether it replaced an existing entry, and counts of excluded app sources and bypassed plugins.
- `profiles.remove(name) -> str` removes and returns the saved name.
- `profiles.prepare_recall(name) -> mixmodel.Session` returns a validated full mix with VST3 inserts bypassed.
- `Profile.validate_name(name)` checks the original 1–32 character name rule. `Profile.snapshot(session)` returns `(session, excluded_apps, bypassed_plugins)`. `profile.matches_session(session) -> bool` compares the persistent settings.
- `profile.review(devices, options: ProfileReviewOptions) -> ProfileReview` supplies endpoint availability, fallback and send information, plugin counts, and `missing_count()`. Set `options.virtual_mic_available` and `options.native_playback_capture` from the backend's capabilities.

## Presets

`Presets.open(path)` loads saved presets and the three built-ins. Use `problem() -> Option<str>`, `items() -> Vec<Preset>`, `find(name) -> Option<Preset>`, and `current(channel) -> Option<str>` to query it. `Preset.validate_name(name)`, `preset.built_in()`, `preset.effects()`, and `preset.matches(channel)` describe and check individual presets. `factory_presets()` returns the three built-ins.

- `presets.save(channel, name, replace: bool)` and `presets.remove(name)` edit the persisted library. An unreadable file pauses mutations until it is repaired and reopened.
- `presets.apply(mut channel, name) -> Option<Vec<mixmodel.Stage>>` applies a preset. Keep the previous tuning returned on change with the channel in application state. Pass it to `library.swap_tuning(mut channel, previous)` to switch A/B and receive the other tuning. Use `presets.alternate(previous) -> str` to label it and `library.tuning(channel)` to read the current portable chain.
- `presets.preview(channel, name) -> Option<PresetPreview>` creates a preview for a different tuning. Use `presets.overlay_preview(mut live_session, input_index, preview) -> bool` on a live copy of the mix. `presets.preview_valid(channel, preview) -> bool` checks the source, original chain, and current preset. `presets.commit_preview(mut channel, preview)` applies a valid preview and returns the prior tuning on change.

Echo and plugin stages stay in their original slots when portable effects are applied, previewed, or swapped. Callers own temporary preview and A/B state.

## Profile and preset tool dispatch

`Sounds.open(paths: SettingsPaths) -> Sounds` opens both stores. It exposes `profiles: Profiles`, `presets: Presets`, `preview: Option<PresetPreview>`, and `alternates: Map<str, Vec<mixmodel.Stage>>`. Use `Sounds` when dispatching the profile and preset tools or when the two stores share transient state.

```blood
let sounds = library.Sounds.open(paths)
let reply = sounds.dispatch(mut session, devices, context, tool_name, arguments_json)?
let live_session = sounds.effective(session)
```

`dispatch(mut session: mixmodel.Session, devices: mixmodel.Devices, ctx: mixmodel.Context, name: str, args: str) -> Reply` needs `std.sys.Fs` and fails with `library.Error`. Each tool accepts its named JSON object schema. The returned `.Data(json)` contains the tool response. For `.Status`, supply a status report. For `.Chain(input_id)`, supply the input's effect-chain report.

| Tools | Reply |
| --- | --- |
| `list_profiles`, `save_profile`, `delete_profile` | `.Data` |
| `list_presets`, `save_preset`, `delete_preset` | `.Data` |
| `recall_profile`, `preview_preset`, `finish_preset_preview` | `.Status` |
| `apply_preset`, `swap_preset` | `.Chain` |

Use the committed `session` for autosave and `sounds.effective(session)` for live audio. Call `sounds.revalidate(session) -> bool` after other session edits. It prunes alternates for removed inputs and returns whether it canceled an invalid preview. `sounds.cancel()` ends only the preview. `sounds.reset()` discards preview and A/B state when reloading a session. Successful profile recall also resets both.

Desktop confirmations can check each profile or preset's `revision` before dispatch. A successful save assigns a fresh revision. Use `sounds.preview_generation` to distinguish auditions of the same preset on the same input. These values are local to the open library and stay out of saved files and MCP replies.

## Verification

From the Blood workspace root, run `blood test packages/library`, `blood check packages/library`, and `blood lint packages/library`.
