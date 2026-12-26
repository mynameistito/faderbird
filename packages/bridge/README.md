# Faderbird bridge

The standalone Blood 0.0.22 package exposes console commands, MCP over HTTP and stdio, discovery, and a JSON-RPC tool catalog. The desktop app provides the tool implementations.

## Desktop integration

- Create a `bridge.Server` with `Server.new()`. Resolve the default settings path with `bridge.Config.path()` and call `Server.init(mut server, path)` once. The default is `127.0.0.1:47381`.
- Call `Server.poll(mut server)` periodically on the app control loop. A poll does bounded, nonblocking socket I/O and returns at most one validated `bridge.Request` containing `ticket: u64`, `name: str`, and `args: str`. The arguments are a JSON object.
- Send completion with `Server.respond(mut server, ticket, result)`. Use `.Ok(json)` for a JSON value or `.Err(bridge.Error { message })` for a tool error. A false return means the ticket expired or the connection was replaced. Tool dispatch has a 22-second reply window. Keep polling to deliver queued responses.
- Use `Server.configure(mut server, path, bridge.ConfigureOptions { port, enabled })` to change settings. Set `rotate_key: true` to replace the access key on the current port. Binding and persistence happen synchronously. Failed rebinds preserve the active listener. Stop closes the listener before saving, and `stop_pending` records a failed save.
- Call `Server.close(move server)` at shutdown. The app owns the server and should serialize access from its control loop.

The listener accepts up to 32 connections. Each HTTP body or stdio line is limited to 128 KiB, and forwarded HTTP responses are limited to 16 MiB.

`Server.poll` needs `std.sys.Net` and `std.sys.Clock`. Configuration needs `std.sys.Fs`, `std.sys.Random`, `std.sys.Net`, `bridge.ProtectData`, and `std.Unsafe`. Supply `bridge.ProtectData` and `std.Unsafe` at the executable entry alongside the host layers. When consuming this package as a dependency, allow its declared Windows FFI.

## Console and stdio

`bridge.cli(args: Vec<str>) -> u8` handles commands, the interactive shell, and the `--mcp-stdio` entry. Provide a `bridge.Desktop` layer whose `run(args: Vec<str>) -> u8` operation handles validated `ui` arguments. The argument vector starts with the operation, for example `["press", "startMix", "--json"]`. The desktop layer owns the terminal output and exit status for that operation.

`bridge.cli_at(args, path)` and `bridge.stdio(path)` take an explicit settings path for tests and embedded callers. The stdio endpoint handles discovery locally and loads the current port and key on each tool call. The HTTP client uses a direct loopback connection with a 25-second deadline. Windows discovery uses the existing DPAPI-protected settings format. Unix settings are published with mode 0600.

## Verification

From the workspace root, run `blood test packages/bridge --engine native`, `blood check packages/bridge`, and `blood lint packages/bridge`. The native tests create isolated settings, generate their own credentials, and open ephemeral loopback ports.
