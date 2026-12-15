fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo::rerun-if-changed=native/keychain.h");
        println!("cargo::rerun-if-changed=native/keychain.c");
        cc::Build::new()
            .file("native/keychain.c")
            .flag("-Wno-deprecated-declarations")
            .compile("datamate_keychain");
        println!("cargo::rustc-link-lib=framework=Security");
        println!("cargo::rustc-link-lib=framework=CoreFoundation");
    }
}
