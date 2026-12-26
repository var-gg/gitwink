fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-changed=src/onboarding/launch.m");
        cc::Build::new()
            .file("src/onboarding/launch.m")
            .flag("-fobjc-arc")
            .flag("-fblocks")
            .compile("gitwink_launch");
        println!("cargo:rustc-link-lib=framework=AppKit");
    }
    tauri_build::build()
}
