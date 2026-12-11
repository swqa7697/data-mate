use super::*;
use crate::publish::{NAMES, release_assets};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    ops::{Deref, DerefMut},
    os::unix::fs::PermissionsExt,
    path::Path,
};
use tempfile::TempDir;

const CHANGELOG: &str = "# Changelog\n\n## [Unreleased]\n\n### Added\n\n- New behavior.\n\n## [1.2.3] - 2026-09-01\n\n### Fixed\n\n- Previous behavior.\n";

struct Fixture {
    app: App,
    temp: TempDir,
}

impl Deref for Fixture {
    type Target = App;
    fn deref(&self) -> &App {
        &self.app
    }
}
impl DerefMut for Fixture {
    fn deref_mut(&mut self) -> &mut App {
        &mut self.app
    }
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("work");
        fs::create_dir(&root).unwrap();
        let mut app = App::new(root.clone()).unwrap();
        app.terminal = true;
        app.answer = "1234".into();
        // Only temporary repositories can be reached by these commands.
        for (k, v) in [
            ("PATH", env::var("PATH").unwrap().as_str()),
            ("HOME", temp.path().to_str().unwrap()),
            ("GIT_ALLOW_PROTOCOL", "file"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_TERMINAL_PROMPT", "0"),
            ("GIT_AUTHOR_NAME", "Release Test"),
            ("GIT_AUTHOR_EMAIL", "release@example.invalid"),
            ("GIT_COMMITTER_NAME", "Release Test"),
            ("GIT_COMMITTER_EMAIL", "release@example.invalid"),
        ] {
            app.env.insert(k.into(), v.into());
        }
        let f = Self { app, temp };
        f.git_ok(&["init", "-b", "main"]);
        f.git_ok(&["config", "commit.gpgsign", "false"]);
        f.git_ok(&["config", "tag.gpgsign", "false"]);
        f.git_ok(&[
            "config",
            "core.hooksPath",
            root.join("absent-hooks").to_str().unwrap(),
        ]);
        f.write("VERSION", "1.2.3\n");
        f.write("CHANGELOG.md", CHANGELOG);
        f.git_ok(&["add", "--", "VERSION", "CHANGELOG.md"]);
        f.git_ok(&["commit", "-m", "fixture"]);
        let remote = f.temp.path().join("origin.git");
        f.git_ok(&["init", "--bare", remote.to_str().unwrap()]);
        f.git_ok(&["remote", "add", "origin", remote.to_str().unwrap()]);
        f.git_ok(&["push", "-u", "origin", "main"]);
        f
    }

    fn write(&self, name: &str, text: &str) {
        fs::write(self.root.join(name), text).unwrap();
    }
    fn git_ok(&self, args: &[&str]) -> String {
        self.git(args).unwrap().trim().into()
    }
    fn snapshot(&self) -> Vec<String> {
        [
            vec!["status", "--porcelain=v1"],
            vec!["diff", "HEAD"],
            vec!["rev-parse", "HEAD"],
            vec!["show-ref"],
        ]
        .iter()
        .map(|args| self.git_ok(args))
        .collect()
    }

    fn fake_github(&mut self, dir: &Path, mode: &str) -> PathBuf {
        let base = self.temp.path().join("fake-gh");
        fs::create_dir(&base).unwrap();
        let assets = release_assets(dir).unwrap();
        let mut draft = serde_json::json!({"tag_name":"v1.2.3","draft":true,"target_commitish":self.git_ok(&["rev-parse","HEAD"]),
            "assets":NAMES.iter().map(|name| &assets[*name]).collect::<Vec<_>>()});
        if mode == "digest" {
            draft["assets"][0]["digest"] = "sha256:wrong".into();
        }
        fs::write(base.join("draft.json"), draft.to_string()).unwrap();
        draft["draft"] = false.into();
        draft["immutable"] = true.into();
        fs::write(base.join("published.json"), draft.to_string()).unwrap();
        let listing = match mode {
            "existing" | "draft" => {
                serde_json::json!([[{"tag_name":"v1.2.3","draft":mode == "draft"}]])
            }
            _ => serde_json::json!([[]]),
        };
        fs::write(base.join("list.json"), listing.to_string()).unwrap();
        executable(&base.join("gh"), include_str!("../testdata/gh.sh"));
        let mut paths = vec![base.clone()];
        paths.extend(env::split_paths(&OsString::from(&self.env["PATH"])));
        self.env.insert(
            "PATH".into(),
            env::join_paths(paths).unwrap().into_string().unwrap(),
        );
        self.env.insert("FAKE_GH_MODE".into(), mode.into());
        base
    }
}

fn executable(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn release_preparation() {
    for (part, version) in [("major", "2.0.0"), ("minor", "1.3.0"), ("patch", "1.2.4")] {
        let mut f = Fixture::new();
        let branch = format!("release/{version}");
        f.git_ok(&["switch", "-c", &branch]);
        f.git_ok(&["config", "push.followTags", "true"]);
        f.git_ok(&["tag", "-a", "v0.9.0", "-m", "unrelated tag"]);
        f.bump(part, "2026-09-24").unwrap();
        assert_eq!(f.read("VERSION").unwrap(), version);
        assert_eq!(
            f.read("CHANGELOG.md").unwrap(),
            CHANGELOG.replacen(
                "## [Unreleased]",
                &format!("## [Unreleased]\n\n## [{version}] - 2026-09-24"),
                1
            )
        );
        let before = f.snapshot();
        f.answer = "n".into();
        assert!(f.execute(&["commit"]).is_err());
        assert_eq!(f.snapshot(), before);
        f.answer = "yes".into();
        f.execute(&["commit"]).unwrap();
        assert_eq!(
            f.git_ok(&["log", "-1", "--format=%s"]),
            format!("release data-mate: {version}")
        );
        assert_eq!(
            f.git_ok(&["diff", "--name-only", "HEAD^", "HEAD"]),
            "CHANGELOG.md\nVERSION"
        );
        assert_eq!(
            f.git_ok(&["rev-parse", "HEAD"]),
            f.git_ok(&["rev-parse", &format!("origin/{branch}")])
        );
        assert!(f.git_ok(&["ls-remote", "--tags", "origin"]).is_empty());
    }
}

#[test]
fn preparation_refusals_preserve_work() {
    for scenario in [
        "dirty-release",
        "invalid-version",
        "empty-notes",
        "duplicate-section",
        "already-released",
        "unrelated-staged",
        "renamed-file",
        "main",
        "master",
        "detached",
        "remote-differs",
        "version-not-increased",
        "noninteractive",
    ] {
        let mut f = Fixture::new();
        let mut args = vec!["bump", "patch"];
        match scenario {
            "dirty-release" => f.write("VERSION", "1.2.5\n"),
            "invalid-version" | "empty-notes" | "duplicate-section" | "already-released" => {
                match scenario {
                    "invalid-version" => f.write("VERSION", "01.2.3\n"),
                    "empty-notes" => f.write("CHANGELOG.md", "## [Unreleased]\n\n### Added\n"),
                    "duplicate-section" => {
                        f.write("CHANGELOG.md", &format!("{CHANGELOG}\n## [Unreleased]\n"))
                    }
                    _ => f.write(
                        "CHANGELOG.md",
                        &format!("{CHANGELOG}\n## [1.2.4]\n\n- Already released.\n"),
                    ),
                }
                f.git_ok(&["add", "--", "VERSION", "CHANGELOG.md"]);
                f.git_ok(&["commit", "-m", "invalid fixture"]);
            }
            _ => {
                f.git_ok(&["switch", "-c", "release/1.2.4"]);
                f.bump("patch", "2026-09-24").unwrap();
                args = vec!["commit", "--yes"];
                match scenario {
                    "unrelated-staged" => {
                        f.write("unrelated file", "keep");
                        f.git_ok(&["add", "--", "unrelated file"]);
                    }
                    "renamed-file" => {
                        f.git_ok(&["mv", "CHANGELOG.md", "renamed changelog"]);
                    }
                    "main" => {
                        f.git_ok(&["switch", "main"]);
                    }
                    "master" => {
                        f.git_ok(&["switch", "-c", "master"]);
                    }
                    "detached" => {
                        f.git_ok(&["checkout", "--detach"]);
                    }
                    "remote-differs" => {
                        f.git_ok(&["push", "origin", "HEAD:refs/heads/release/1.2.4"]);
                        f.git_ok(&["commit", "--allow-empty", "-m", "unrelated local commit"]);
                    }
                    "version-not-increased" => f.write("VERSION", "1.2.3\n"),
                    "noninteractive" => {
                        f.terminal = false;
                        args = vec!["commit"];
                    }
                    _ => unreachable!(),
                }
            }
        }
        let before = f.snapshot();
        assert!(f.execute(&args).is_err(), "{scenario}");
        assert_eq!(f.snapshot(), before, "{scenario}");
    }
}

#[test]
fn tag_and_release_validation() {
    for scenario in [
        "success",
        "captcha",
        "noninteractive",
        "dirty",
        "wrong-branch",
        "stale-main",
        "existing-local",
        "existing-remote",
        "already-tagged",
    ] {
        let mut f = Fixture::new();
        match scenario {
            "captcha" => f.answer = "9999".into(),
            "noninteractive" => f.terminal = false,
            "dirty" => f.write("untracked", "keep"),
            "wrong-branch" => {
                f.git_ok(&["switch", "-c", "dev"]);
            }
            "stale-main" => {
                f.git_ok(&["commit", "--allow-empty", "-m", "ahead"]);
            }
            "existing-local" => {
                f.git_ok(&["tag", "v1.2.3"]);
            }
            "existing-remote" | "already-tagged" => {
                let name = if scenario == "existing-remote" {
                    f.git_ok(&["tag", "v1.2.3"]);
                    "v1.2.3"
                } else {
                    f.git_ok(&["tag", "-a", "v1.2.2", "-m", "existing"]);
                    "v1.2.2"
                };
                f.git_ok(&["push", "origin", &format!("refs/tags/{name}")]);
                f.git_ok(&["tag", "-d", name]);
            }
            _ => {}
        }
        let before = f.snapshot();
        let result = f.execute(&["tag"]);
        if scenario != "success" {
            assert!(result.is_err(), "{scenario}");
            assert_eq!(f.snapshot(), before, "{scenario}");
            continue;
        }
        result.unwrap();
        assert_eq!(f.git_ok(&["cat-file", "-t", "refs/tags/v1.2.3"]), "tag");
        assert_eq!(
            f.git_ok(&["for-each-ref", "--format=%(contents)", "refs/tags/v1.2.3"]),
            "Release v1.2.3\n\n### Fixed\n\n- Previous behavior."
        );
        f.remote_tag("v1.2.3", &f.git_ok(&["rev-parse", "HEAD"]))
            .unwrap();
        f.execute(&["validate", "v1.2.3"]).unwrap();
        for invalid in [
            "main",
            "v01.2.3",
            "v1.2.3-rc.1",
            "v1.2.3+build",
            "v1.2.4",
            "v1.2.3\n",
        ] {
            assert!(f.execute(&["validate", invalid]).is_err(), "{invalid}");
        }
        f.git_ok(&["switch", "-c", "unmerged"]);
        f.git_ok(&["commit", "--allow-empty", "-m", "unmerged"]);
        f.git_ok(&["tag", "-f", "v1.2.3"]);
        assert!(f.execute(&["validate", "v1.2.3"]).is_err());
    }
}

#[test]
fn push_failures_retain_recovery_state() {
    for operation in ["commit", "tag"] {
        let f = Fixture::new();
        executable(
            &f.temp.path().join("origin.git/hooks/pre-receive"),
            "#!/bin/sh\nexit 1\n",
        );
        let before = f.git_ok(&["rev-parse", "HEAD"]);
        let args = if operation == "commit" {
            f.git_ok(&["switch", "-c", "release/1.2.4"]);
            f.bump("patch", "2026-09-24").unwrap();
            vec!["commit", "--yes"]
        } else {
            vec!["tag"]
        };
        assert!(
            f.execute(&args)
                .unwrap_err()
                .to_string()
                .contains("retained")
        );
        if operation == "tag" {
            f.git_ok(&["rev-parse", "refs/tags/v1.2.3"]);
        } else {
            assert_ne!(f.git_ok(&["rev-parse", "HEAD"]), before);
        }
    }
}

fn artifacts(dir: &Path) {
    fs::create_dir(dir).unwrap();
    for name in NAMES {
        fs::write(dir.join(name), match name {
            "install.sh" => "#!/bin/bash\n",
            "release.txt" => "format=1\nversion=1.2.3\nplatform=darwin_arm64\nminimum_macos=15.0\nstore_schema=1\ninventory_schema=1\n",
            "release_linux_amd64.txt" => "format=1\nversion=1.2.3\nplatform=linux_amd64\nminimum_glibc=2.39\nstore_schema=1\ninventory_schema=1\n",
            _ => "synthetic signed asset",
        }).unwrap();
    }
    for (sums, names) in [
        ("SHA256SUMS", &NAMES[..3]),
        (
            "SHA256SUMS_linux_amd64",
            &[NAMES[0], NAMES[4], NAMES[5], NAMES[6]][..],
        ),
    ] {
        let manifest: String = names
            .iter()
            .map(|name| {
                format!(
                    "{:x}  {name}\n",
                    Sha256::digest(fs::read(dir.join(name)).unwrap())
                )
            })
            .collect();
        fs::write(dir.join(sums), manifest).unwrap();
    }
}

#[test]
fn publication_preserves_draft_until_assets_verify() {
    for scenario in [
        "success",
        "existing",
        "draft",
        "list-error",
        "upload-error",
        "draft-list-error",
        "missing-draft",
        "digest",
        "checksum",
        "moved-tag",
    ] {
        let mut f = Fixture::new();
        f.git_ok(&["tag", "-a", "v1.2.3", "-m", "fixture release"]);
        f.git_ok(&["push", "origin", "refs/tags/v1.2.3"]);
        // Linux accepts byte paths. APFS requires valid UTF-8.
        let name = if cfg!(target_os = "linux") {
            OsString::from_vec(b"artifacts-\xff".to_vec())
        } else {
            OsString::from("release artifacts")
        };
        let dir = f.temp.path().join(name);
        artifacts(&dir);
        let fake = f.fake_github(&dir, scenario);
        if scenario == "checksum" {
            fs::write(dir.join("data-mate_darwin_arm64"), "corrupted").unwrap();
        }
        if scenario == "moved-tag" {
            f.git_ok(&[
                &format!("--git-dir={}", f.temp.path().join("origin.git").display()),
                "update-ref",
                "-d",
                "refs/tags/v1.2.3",
            ]);
        }
        let result = f.execute(&[OsStr::new("publish"), OsStr::new("v1.2.3"), dir.as_os_str()]);
        if scenario == "success" {
            result.unwrap();
            assert!(fake.join("published").exists());
            let calls = fs::read(fake.join("calls")).unwrap();
            let calls = String::from_utf8_lossy(&calls);
            assert!(calls.find("release upload").unwrap() < calls.find("release edit").unwrap());
            assert!(!calls.contains("notarization"));
        } else {
            assert!(result.is_err(), "{scenario}");
            assert!(!fake.join("published").exists(), "{scenario}");
            assert_eq!(
                fake.join("created").exists(),
                matches!(
                    scenario,
                    "upload-error" | "draft-list-error" | "missing-draft" | "digest"
                ),
                "{scenario}"
            );
        }
    }
}
