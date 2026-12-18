//! Embeds the application manifest (themed controls, per-monitor DPI, long paths, no elevation)
//! using the MSVC linker, so no resource compiler is needed.
fn main() {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{dir}\\mediacompact.manifest");
        println!("cargo:rerun-if-changed=mediacompact.manifest");
    }
}
