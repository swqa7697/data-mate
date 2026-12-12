use std::{env, fs};

fn setting(name: &str, fallback: &str) -> String {
    println!("cargo::rerun-if-env-changed={name}");
    env::var(name).unwrap_or_else(|_| fallback.to_owned())
}

fn main() {
    println!("cargo::rerun-if-changed=VERSION");
    let platform = env::var("TARGET").unwrap();
    assert!(
        matches!(
            platform.as_str(),
            "aarch64-apple-darwin" | "x86_64-unknown-linux-gnu"
        ),
        "unsupported platform"
    );

    let version = fs::read_to_string("VERSION").expect("read VERSION");
    let version = version.trim();
    let revision = setting("DATA_MATE_BUILD_REVISION", "unknown");
    let dirty = setting("DATA_MATE_BUILD_DIRTY", "unknown");
    let environment = setting("DATA_MATE_BUILD_ENVIRONMENT", "development");
    assert!(matches!(environment.as_str(), "development" | "production"));
    for (key, value) in [
        ("VERSION", version),
        ("REVISION", &revision),
        ("DIRTY", &dirty),
        ("ENVIRONMENT", &environment),
    ] {
        assert!(
            !value.is_empty()
                && value
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b".-+".contains(&c)),
            "invalid {key}"
        );
        println!("cargo::rustc-env=DATA_MATE_BUILD_{key}={value}");
    }

    if platform.ends_with("linux-gnu") {
        // Keep the native test CLI below the 256 MiB management peer limit
        // without stripping the debug information needed for troubleshooting.
        if env::var("DEBUG").as_deref() == Ok("true") {
            println!("cargo::rustc-link-arg-bin=data-mate=-Wl,--compress-debug-sections=zlib");
        }

        // Release verification permits only the baseline system libraries.
        // Link the unwinder from GCC's static archive before Rust's system libraries.
        let compiler = env::var_os("CC").unwrap_or_else(|| "cc".into());
        let output = std::process::Command::new(compiler)
            .arg("-print-file-name=libgcc_eh.a")
            .output()
            .expect("locate the GCC unwind archive");
        let path = std::path::PathBuf::from(std::str::from_utf8(&output.stdout).unwrap().trim());
        assert!(
            output.status.success() && path.is_absolute() && path.is_file(),
            "missing GCC unwind archive"
        );
        println!(
            "cargo::rustc-link-search=native={}",
            path.parent().unwrap().display()
        );
        println!("cargo::rustc-link-lib=static=gcc_eh");
        for lib in ["pthread", "dl", "m"] {
            println!("cargo::rustc-link-lib={lib}");
        }
    }
}
