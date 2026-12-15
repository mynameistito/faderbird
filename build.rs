fn main() {
    // The header is 40 logical pixels. Prepare up to 4x at build time so
    // the first view never has to decode and upload the full 512 px PNG.
    println!("cargo:rerun-if-changed=assets/brand/faderbird.png");
    let mark = image::open("assets/brand/faderbird.png")
        .expect("Faderbird mark")
        .resize_exact(160, 160, image::imageops::FilterType::Lanczos3)
        .into_rgba8();
    let out_dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::write(out_dir.join("faderbird-mark.rgba"), mark.as_raw())
        .expect("write Faderbird mark");

    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        println!("cargo:rerun-if-changed=assets/brand/faderbird.ico");
        println!("cargo:rerun-if-changed=assets/faderbird.rc");
        let version = [
            concat!("FADERBIRD_MAJOR=", env!("CARGO_PKG_VERSION_MAJOR")),
            concat!("FADERBIRD_MINOR=", env!("CARGO_PKG_VERSION_MINOR")),
            concat!("FADERBIRD_PATCH=", env!("CARGO_PKG_VERSION_PATCH")),
            concat!("FADERBIRD_VERSION=", env!("CARGO_PKG_VERSION")),
        ];
        embed_resource::compile("assets/faderbird.rc", version)
            .manifest_required()
            .expect("Windows app resources");
    }
    println!("cargo:rerun-if-env-changed=FADERBIRD_USBIP_INSTALLER");
    let output = out_dir.join("usbip-setup.bin");
    if let Some(path) = std::env::var_os("FADERBIRD_USBIP_INSTALLER") {
        println!("cargo:rerun-if-changed={}", path.to_string_lossy());
        std::fs::copy(path, output).expect("read USBip installer");
    } else {
        std::fs::write(output, []).unwrap();
    }
    // Rune's debug layout and rendering paths need more than MSVC's default stack.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg=/STACK:16777216");
    }
}
