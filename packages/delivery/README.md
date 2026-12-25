# Faderbird delivery

From the checkout root, build the delivery tool with Blood 0.0.22.

```sh
blood build delivery.main -o target/delivery
./target/delivery preflight
blood check
blood lint
blood test --all-reaching
```

Use `target/delivery.exe` on Windows. For a native installer, build the desktop and CLI to `target/release/faderbird` and `target/release/faderbird-cli` respectively, with the `.exe` extension on Windows. Linux also needs the `faderbird.pipewire.main` entry point at `target/release/faderbird-pipewire`.

Run `delivery package` from the checkout root to assemble the host installer in `dist`. On Windows, first build `brand.main` to `target/release/faderbird-brand.exe` and run `delivery brand-windows` to apply the icon and Windows version metadata. Install Inno Setup 6 or set `ISCC` to its compiler path. On macOS, the package uses the system signing, icon and package tools. On Linux, the package uses `dpkg-deb` and `dpkg-shlibdeps`.

Release preparation updates the app manifest, the desktop and MCP version constants, the macOS bundle versions, and `RELEASE.md`. When external packages change, update `assets/dependencies.tsv` and `THIRD-PARTY-NOTICES.txt` alongside `package.lock`. The inventory takes one tab-separated row per package with its name, version, license expression, and source URL.

The Windows package includes a Blood helper that removes a matching sign-in entry on uninstall. The installer verifies the helper before running it. The helper resolves its own directory so it also works through a junction and after the desktop or CLI has been removed.

The hosted workflows prepare and publish releases. `delivery test-upgrade` requires a disposable hosted Windows runner because it exercises the installer and the per-user sign-in registration.
