fn main() {
    println!("cargo:rerun-if-changed=app.manifest");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let manifest_dir = std::path::PathBuf::from(
            std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo manifest directory"),
        );
        println!("cargo:rustc-link-arg-bin=gpu-tray=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bin=gpu-tray=/MANIFESTINPUT:{}",
            manifest_dir.join("app.manifest").display()
        );
    }
}
