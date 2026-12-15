use crate::{App, changes::section};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, Write},
    path::Path,
};

const REPOSITORY: &str = "swqa7697/data-mate";
pub const NAMES: [&str; 8] = [
    "install.sh",
    "data-mate_darwin_arm64",
    "release.txt",
    "SHA256SUMS",
    "data-mate_linux_amd64",
    "data-mate_linux_amd64.sig",
    "release_linux_amd64.txt",
    "SHA256SUMS_linux_amd64",
];

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct Asset {
    name: String,
    size: u64,
    digest: String,
    state: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    immutable: bool,
    assets: Vec<Asset>,
}

pub fn release_assets(dir: &Path) -> Result<HashMap<String, Asset>> {
    let mut assets = HashMap::new();
    for name in NAMES {
        let path = dir.join(name);
        let info = fs::symlink_metadata(&path)?;
        ensure!(
            info.is_file() && (1..=256 << 20).contains(&info.len()),
            "invalid release asset {name}"
        );
        let mut digest = Sha256::new();
        io::copy(&mut fs::File::open(path)?, &mut digest)?;
        assets.insert(
            name.to_owned(),
            Asset {
                name: name.into(),
                size: info.len(),
                digest: format!("sha256:{:x}", digest.finalize()),
                state: "uploaded".into(),
            },
        );
    }
    for (sums, metadata, names) in [
        ("SHA256SUMS", "release.txt", &NAMES[..3]),
        (
            "SHA256SUMS_linux_amd64",
            "release_linux_amd64.txt",
            &[
                "install.sh",
                "data-mate_linux_amd64",
                "data-mate_linux_amd64.sig",
                "release_linux_amd64.txt",
            ][..],
        ),
    ] {
        ensure!(
            assets[sums].size <= 65536 && assets[metadata].size <= 4096,
            "oversized release manifest or metadata"
        );
        let raw = fs::read_to_string(dir.join(sums))?;
        let mut seen = HashSet::new();
        for line in raw.strip_suffix('\n').unwrap_or(&raw).split('\n') {
            let mut fields = line.split_whitespace();
            let (Some(hash), Some(name), None) = (fields.next(), fields.next(), fields.next())
            else {
                anyhow::bail!("invalid checksum record");
            };
            ensure!(
                names.contains(&name)
                    && seen.insert(name)
                    && assets[name].digest.strip_prefix("sha256:") == Some(hash),
                "checksum manifest does not match release assets"
            );
        }
        ensure!(seen.len() == names.len(), "incomplete checksum manifest");
    }
    Ok(assets)
}

impl App {
    fn gh(&self, args: &[&str]) -> Result<String> {
        self.command("gh", args, "")
    }

    fn release(&self, tag: &str) -> Result<Option<Release>> {
        // The authenticated release listing includes unpublished drafts.
        let raw = self.gh(&[
            "api",
            "--paginate",
            "--slurp",
            &format!("repos/{REPOSITORY}/releases?per_page=100"),
        ])?;
        let pages: Vec<Vec<Release>> = serde_json::from_str(&raw)?;
        Ok(pages.into_iter().flatten().find(|r| r.tag_name == tag))
    }

    pub fn publish(&self, tag: &str, dir: &Path) -> Result<()> {
        let head = self.validate(tag)?;
        ensure!(dir.is_absolute(), "artifact directory must be absolute");
        let assets = release_assets(dir)?;
        let metadata = fs::read_to_string(dir.join("release.txt"))?;
        ensure!(
            format!("\n{metadata}").contains(&format!("\nversion={}\n", &tag[1..])),
            "artifact version differs from tag"
        );
        self.remote_tag(tag, &head)?;
        if let Some(release) = self.release(tag)? {
            anyhow::bail!(
                "release {tag} already exists (draft={}); inspect it before retrying; never overwrite published assets",
                release.draft
            );
        }
        let mut notes = tempfile::Builder::new()
            .prefix("data-mate-release-notes-")
            .tempfile_in("/tmp")?;
        writeln!(
            notes,
            "{}",
            section(&self.read("CHANGELOG.md")?, &tag[1..])?
        )?;
        let result = self.publish_draft(tag, &head, dir, notes.path(), assets);
        result.with_context(||format!("publication incomplete for {tag}; inspect GitHub state before retrying. Any draft is left unpublished. To rebuild, explicitly remove only the unpublished draft, preserve the tag, then rerun the workflow; never delete a published release"))?;
        println!("Published https://github.com/{REPOSITORY}/releases/tag/{tag}");
        Ok(())
    }

    fn publish_draft(
        &self,
        tag: &str,
        head: &str,
        dir: &Path,
        notes: &Path,
        mut assets: HashMap<String, Asset>,
    ) -> Result<()> {
        self.gh(&[
            "release",
            "create",
            tag,
            "--repo",
            REPOSITORY,
            "--draft",
            "--verify-tag",
            "--target",
            head,
            "--title",
            tag,
            "--notes-file",
            notes.to_str().context("invalid notes path")?,
        ])?;
        let mut upload: Vec<std::ffi::OsString> = ["release", "upload", tag, "--repo", REPOSITORY]
            .into_iter()
            .map(Into::into)
            .collect();
        for name in NAMES {
            let mut file = dir.join(name).into_os_string();
            file.push("#");
            file.push(name);
            upload.push(file);
        }
        self.command_bytes("gh", &upload, "")?;
        let draft = self
            .release(tag)?
            .context("draft missing from authenticated release listing")?;
        ensure!(
            draft.draft && !draft.prerelease && draft.assets.len() == assets.len(),
            "draft identity or asset count mismatch"
        );
        for got in draft.assets {
            ensure!(
                assets.remove(&got.name).as_ref() == Some(&got),
                "uploaded asset verification failed: {}",
                got.name
            );
        }
        self.remote_tag(tag, head)?;
        self.gh(&[
            "release",
            "edit",
            tag,
            "--repo",
            REPOSITORY,
            "--draft=false",
        ])?;
        let published = self
            .release(tag)?
            .context("release missing from authenticated release listing")?;
        ensure!(
            !published.draft && !published.prerelease && published.immutable,
            "published release is not stable and immutable; inspect repository settings and release state"
        );
        Ok(())
    }
}
