fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-changed=src/platform/cef/signpost.c");
        cc::Build::new()
            .file("src/platform/cef/signpost.c")
            .compile("gpui_cef_signpost");
    }
}
