use object::{LittleEndian, Object, ObjectSection};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};
#[test]
#[ignore = "requires an authenticated, publisher-signed release candidate"]
fn native_release() {
    assert_eq!(env::var("DATA_MATE_NATIVE_TEST").as_deref(), Ok("1"));
    let path = PathBuf::from(
        env::var_os("DATA_MATE_DISTRIBUTION_CANDIDATE").expect("missing signed candidate"),
    );
    assert!(path.is_absolute());
    let meta = fs::read_to_string(path.parent().unwrap().join(if cfg!(target_os = "linux") {
        "release_linux_amd64.txt"
    } else {
        "release.txt"
    }))
    .unwrap();
    let bootstrap = |p: &Path| {
        Command::new("/bin/bash")
            .args(["-c", r#"source "$1"; verify_signature "$2""#, "verify"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/install-release.sh"))
            .arg(p)
            .status()
            .unwrap()
            .success()
    };
    assert!(data_mate_core::release::verify_artifact(&path, &meta));
    assert!(bootstrap(&path));
    let mut bytes = fs::read(&path).unwrap();
    #[cfg(target_os = "linux")]
    let offset = object::read::elf::ElfFile64::<LittleEndian>::parse(&*bytes)
        .unwrap()
        .section_by_name(".text")
        .unwrap()
        .file_range()
        .unwrap()
        .0;
    #[cfg(target_os = "macos")]
    let offset = object::read::macho::MachOFile64::<LittleEndian>::parse(&*bytes)
        .unwrap()
        .section_by_name("__text")
        .unwrap()
        .file_range()
        .unwrap()
        .0;
    bytes[offset as usize] ^= 1;
    let tmp = tempfile::tempdir().unwrap();
    let broken = tmp.path().join("altered");
    fs::write(&broken, bytes).unwrap();
    fs::set_permissions(&broken, fs::metadata(&path).unwrap().permissions()).unwrap();
    if cfg!(target_os = "linux") {
        fs::copy(
            path.with_added_extension("sig"),
            broken.with_added_extension("sig"),
        )
        .unwrap();
    }
    assert!(!data_mate_core::release::verify_artifact(&broken, &meta));
    assert!(!bootstrap(&broken));
}

#[test]
fn bootstrap_preserves_exit_status_and_removes_staging() {
    let bootstrap = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/install-release.sh");
    for invocation in [
        r#"/bin/bash "$1" --invalid-option"#,
        r#"/bin/bash -s -- --invalid-option < "$1""#,
    ] {
        let result = Command::new("/bin/bash")
            .args(["-c", invocation, "bootstrap"])
            .arg(&bootstrap)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2));
    }
    for (scenario, expected) in [
        ("success", 0),
        ("download-failure", 37),
        ("install-failure", 23),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let result=Command::new("/bin/bash").args(["-c",r##"
source "$1"
scenario="$2"
scratch="$3"
fetch() {
  printf '%s' "$stage" > "$scratch/stage"
  if [[ "$scenario" == download-failure ]]; then return 37; fi
  fetched_url=https://github.com/swqa7697/data-mate/releases/tag/v1.2.3
  if [[ "$2" == "$stage/$binary_name" ]]; then
    printf '#!/bin/bash\nif [[ "$1" == __release-metadata ]]; then exit 0; fi\nexit %s\n' "$candidate_status" > "$2"
  else
    : > "$2"
  fi
}
metadata() { :; }
verify_checksums() { :; }
verify_signature() { :; }
/usr/bin/file() {
  if [[ "$platform" == darwin_arm64 ]]; then
    printf 'Mach-O 64-bit executable arm64\n'
  else
    printf 'ELF 64-bit LSB executable, x86-64\n'
  fi
}
candidate_status=0
if [[ "$scenario" == install-failure ]]; then candidate_status=23; fi
main
"##,"bootstrap"]).arg(&bootstrap).arg(scenario).arg(directory.path()).output().unwrap();
        let staging = fs::read_to_string(directory.path().join("stage")).unwrap();
        assert!(!Path::new(&staging).try_exists().unwrap(), "{scenario}");
        assert_eq!(
            result.status.code(),
            Some(expected),
            "{scenario}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(
            result.stdout.is_empty() && result.stderr.is_empty(),
            "{scenario}"
        );
    }
}
