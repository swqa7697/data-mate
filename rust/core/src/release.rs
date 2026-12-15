//! Release version rules for candidate selection and installation.

use std::cmp::Ordering;

struct StableVersion<'a>([&'a [u8]; 3]);

impl<'a> StableVersion<'a> {
    fn parse(input: &'a [u8]) -> Option<Self> {
        let mut parts = input.split(|&byte| byte == b'.');
        let mut fields: [&[u8]; 3] = [&[]; 3];
        for field in &mut fields {
            let part = parts.next()?;
            if part.is_empty()
                || (part.len() > 1 && part[0] == b'0')
                || !part.iter().all(u8::is_ascii_digit)
            {
                return None;
            }
            *field = part;
        }
        parts.next().is_none().then_some(Self(fields))
    }

    fn compare(&self, other: &Self) -> Ordering {
        for (left, right) in self.0.iter().zip(other.0.iter()) {
            let order = left.len().cmp(&right.len()).then_with(|| left.cmp(right));
            if order != Ordering::Equal {
                return order;
            }
        }
        Ordering::Equal
    }
}

pub(crate) fn accepts_release(candidate: &[u8], installed: &[u8]) -> bool {
    let Some(candidate) = StableVersion::parse(candidate) else {
        return false;
    };
    StableVersion::parse(installed).is_none_or(|current| candidate.compare(&current).is_ge())
}

use serde_json::{Value, json};
use std::collections::BTreeMap;

fn metadata(raw: &str) -> Option<Value> {
    if raw.len() > 4096
        || !raw.ends_with('\n')
        || !raw.bytes().all(|b| b == b'\n' || (32..=126).contains(&b))
    {
        return None;
    }
    let mut fields = BTreeMap::new();
    for line in raw.strip_suffix('\n')?.split('\n') {
        let (k, v) = line.split_once('=')?;
        if v.is_empty() || fields.insert(k, v).is_some() {
            return None;
        }
    }
    if fields.len() != 6 || fields.get("format")? != &"1" {
        return None;
    }
    let version = *fields.get("version")?;
    StableVersion::parse(version.as_bytes())?;
    let platform = *fields.get("platform")?;
    let key = match platform {
        "darwin_arm64" => "minimum_macos",
        "linux_amd64" => "minimum_glibc",
        _ => return None,
    };
    let os = *fields.get(key)?;
    if !(2..=3).contains(&os.split('.').count())
        || !os
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let positive = |k| {
        let s = *fields.get(k)?;
        let n = s.parse::<i64>().ok()?;
        (n > 0 && n.to_string() == s).then_some(n)
    };
    Some(
        json!({"format":1,"version":version,"platform":platform,(key):os,"store_schema":positive("store_schema")?,"inventory_schema":positive("inventory_schema")?}),
    )
}

fn expected_assets(platform: &str) -> Option<&'static [&'static str]> {
    Some(match platform {
        "linux_amd64" => &[
            "install.sh",
            "release_linux_amd64.txt",
            "data-mate_linux_amd64",
            "data-mate_linux_amd64.sig",
        ],
        "darwin_arm64" => &["install.sh", "release.txt", "data-mate_darwin_arm64"],
        _ => return None,
    })
}

fn checksums(raw: &str, platform: &str) -> Option<Value> {
    let names = expected_assets(platform)?;
    let mut hashes = BTreeMap::new();
    for line in raw.strip_suffix('\n').unwrap_or(raw).split('\n') {
        let (hash, name) = line.split_once("  ")?;
        if hash.len() != 64
            || !hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || !names.contains(&name)
            || hashes.insert(name, hash).is_some()
        {
            return None;
        }
    }
    (hashes.len() == names.len()).then(|| json!(hashes))
}

#[derive(serde::Deserialize)]
struct ReleaseAsset {
    #[serde(default)]
    name: String,
    #[serde(default)]
    browser_download_url: String,
}
#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct ApiRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<ReleaseAsset>,
}

fn select(raw: &[u8], current: &[u8], platform: &str, repository: &str) -> Option<String> {
    if raw.len() > 1 << 20 {
        return None;
    }
    crate::json::validate(raw, 64).ok()?;
    let release: ApiRelease = serde_json::from_slice(raw).ok()?;
    let v = release.tag_name.strip_prefix('v')?;
    if release.draft || release.prerelease || !accepts_release(v.as_bytes(), current) {
        return None;
    }
    let base = format!(
        "https://github.com/{repository}/releases/download/{}/",
        release.tag_name
    );
    let mut urls = BTreeMap::new();
    for a in release.assets {
        if urls.insert(a.name, a.browser_download_url).is_some() {
            return None;
        }
    }
    let sums = if platform == "linux_amd64" {
        "SHA256SUMS_linux_amd64"
    } else {
        "SHA256SUMS"
    };
    for name in expected_assets(platform)?.iter().copied().chain([sums]) {
        if urls.get(name)? != &format!("{base}{name}") {
            return None;
        }
    }
    Some(v.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_stable_release() {
        for (candidate, installed, accepted) in [
            ("0.0.0", "", true),
            ("1.2.3", "development", true),
            ("1.2.3", "1.2.3", true),
            ("1.10.0", "1.9.99", true),
            ("1.2.0", "2.0.0", false),
            ("1.0.01", "", false),
            ("1.2.3-rc.1", "", false),
            ("1.2.3.4", "", false),
            ("1.2", "", false),
            (
                "1.0.18446744073709551616",
                "1.0.18446744073709551617",
                false,
            ),
        ] {
            assert_eq!(
                accepts_release(candidate.as_bytes(), installed.as_bytes()),
                accepted,
                "candidate {candidate}, installed {installed}"
            );
        }
        let repository = "owner/project";
        let names = expected_assets("linux_amd64").unwrap();
        let base = "https://github.com/owner/project/releases/download/v1.2.3";
        let assets: Vec<_> = names
            .iter()
            .copied()
            .chain(["SHA256SUMS_linux_amd64"])
            .map(|name| json!({"name":name,"browser_download_url":format!("{base}/{name}")}))
            .collect();
        let release = json!({"tag_name":"v1.2.3","assets":assets});
        let selected = |value: &Value| {
            select(
                &serde_json::to_vec(value).unwrap(),
                b"1.0.0",
                "linux_amd64",
                repository,
            )
        };
        assert_eq!(selected(&release).as_deref(), Some("1.2.3"));
        for field in ["draft", "prerelease"] {
            let mut unpublished = release.clone();
            unpublished[field] = true.into();
            assert!(selected(&unpublished).is_none());
        }
        for url in [
            "https://other.example/install.sh",
            "https://github.com/owner/project/releases/latest/download/install.sh",
        ] {
            let mut unpinned = release.clone();
            unpinned["assets"][0]["browser_download_url"] = url.into();
            assert!(selected(&unpinned).is_none());
        }
        let sum = "a".repeat(64);
        let manifest = names
            .iter()
            .map(|name| format!("{sum}  {name}\n"))
            .collect::<String>();
        assert!(checksums(&manifest, "linux_amd64").is_some());
        for rejected in [
            format!("{manifest}{sum}  install.sh\n"),
            manifest.replace("install.sh", "../install.sh"),
            manifest.replace(&sum, "invalid"),
        ] {
            assert!(checksums(&rejected, "linux_amd64").is_none());
        }
    }
}

mod acquisition;
pub use acquisition::{Candidate, latest};

/// Check the platform baseline, publisher signature and compiled release contract.
pub fn verify_artifact(path: &std::path::Path, manifest: &str) -> bool {
    let Some(m) = metadata(manifest) else {
        return false;
    };
    let (platform, min) = if cfg!(target_os = "macos") {
        ("darwin_arm64", m["minimum_macos"].as_str().unwrap_or(""))
    } else {
        ("linux_amd64", "")
    };
    if m["platform"] != platform
        || crate::release_image::check(path, min.as_bytes()).is_err()
        || !acquisition::publisher(path, -1)
    {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        let mut c = std::process::Command::new("/usr/bin/getconf");
        c.arg("GNU_LIBC_VERSION");
        let Some(raw) = acquisition::run(c, -1) else {
            return false;
        };
        let version = |s: &str| {
            let mut a = s.split('.').map(str::parse::<u64>);
            let p = [
                a.next()?.ok()?,
                a.next()?.ok()?,
                a.next().transpose().ok()?.unwrap_or(0),
            ];
            a.next().is_none().then_some(p)
        };
        let Some(host) = std::str::from_utf8(&raw)
            .ok()
            .and_then(|s| s.trim_end().strip_prefix("glibc "))
            .and_then(version)
        else {
            return false;
        };
        if m["minimum_glibc"]
            .as_str()
            .and_then(version)
            .is_none_or(|v| v > host)
        {
            return false;
        }
    }
    let mut cmd = std::process::Command::new(path);
    cmd.arg("__release-metadata");
    acquisition::run(cmd, -1).is_some_and(|b| {
        b.len() <= 4096
            && crate::json::validate(&b, 64).is_ok()
            && serde_json::from_slice::<Value>(&b).is_ok_and(|v| v == m)
    })
}
