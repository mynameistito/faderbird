fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        println!("cargo:rerun-if-changed=assets/voxarc.ico");
        println!("cargo:rerun-if-changed=assets/voxarc.rc");
        embed_resource::compile("assets/voxarc.rc", embed_resource::NONE)
            .manifest_required()
            .expect("Windows app icon");
    }
    println!("cargo:rerun-if-env-changed=VOXARC_USBIP_INSTALLER");
    let output =
        std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("usbip-setup.bin");
    if let Some(path) = std::env::var_os("VOXARC_USBIP_INSTALLER") {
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
