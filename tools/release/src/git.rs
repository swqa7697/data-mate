use crate::{
    App,
    changes::{compare_versions, parse_version, section, valid_version},
};
use anyhow::{Context, Result, ensure};

fn release_tag(tag: &str) -> bool {
    tag.strip_prefix('v').is_some_and(valid_version)
}

impl App {
    pub fn changed(&self, extra: &[&str]) -> Result<Vec<String>> {
        let mut args = vec!["status", "--porcelain=v1", "-z", "--untracked-files=all"];
        args.extend_from_slice(extra);
        let raw = self.git(&args)?;
        let mut records = raw.split_terminator('\0');
        let mut names = vec![];
        while let Some(record) = records.next() {
            let name = record
                .get(3..)
                .filter(|s| !s.is_empty())
                .context("invalid git status record")?;
            names.push(name.into());
            if record[..2].contains(['R', 'C']) {
                names.push(
                    records
                        .next()
                        .filter(|s| !s.is_empty())
                        .context("invalid git rename record")?
                        .into(),
                );
            }
        }
        Ok(names)
    }

    fn branch(&self) -> Result<String> {
        Ok(self
            .git(&["symbolic-ref", "--quiet", "--short", "HEAD"])
            .context("release maintenance requires an attached branch")?
            .trim()
            .into())
    }

    fn head(&self) -> Result<String> {
        Ok(self.git(&["rev-parse", "HEAD^{commit}"])?.trim().into())
    }

    pub fn commit(&self, yes: bool) -> Result<()> {
        let branch = self.branch()?;
        ensure!(
            branch != "main" && branch != "master",
            "release commits require a development or release branch"
        );
        let paths = self.changed(&["--untracked-files=no"])?;
        ensure!(
            !paths.is_empty(),
            "nothing changed; run make bump-major, bump-minor, or bump-patch"
        );
        for path in paths {
            ensure!(
                path == "VERSION" || path == "CHANGELOG.md",
                "unrelated tracked or staged change: {path:?}"
            );
        }
        let version = self.version()?;
        let old = self.git(&["show", "HEAD:VERSION"])?;
        ensure!(
            compare_versions(&version, parse_version(&old)?).is_gt(),
            "release version must increase relative to HEAD"
        );
        section(&self.read("CHANGELOG.md")?, &version)?;
        let head = self.head()?;
        let branch_ref = format!("refs/heads/{branch}");
        let remote = self.git(&["ls-remote", "--heads", "origin", &branch_ref])?;
        ensure!(
            remote.is_empty() || remote.split_whitespace().next() == Some(&head),
            "HEAD differs from origin branch; the release commit must be the only pushed commit on an existing remote branch"
        );
        let subject = format!("release data-mate: {version}");
        let diff = self.git(&["diff", "HEAD", "--", "VERSION", "CHANGELOG.md"])?;
        println!("{subject}\n{diff}");
        if !yes {
            let answer = self.confirm(&format!(
                "Stage release files, commit, and push origin/{branch}? [y/N]: "
            ))?;
            ensure!(
                answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes"),
                "aborted"
            );
        }
        self.git(&["add", "--", "VERSION", "CHANGELOG.md"])?;
        self.git(&["commit", "-m", &subject])?;
        self.git(&["push", "--no-follow-tags", "-u", "origin", &format!("HEAD:{branch_ref}")])
            .with_context(|| format!("release commit retained locally; resolve the push error and explicitly push branch {branch:?} (do not rerun the bump)"))?;
        println!("Pushed {subject}. Next: /release-pr (Claude Code) or $release-pr (Codex).");
        Ok(())
    }

    pub fn tag(&self) -> Result<()> {
        ensure!(
            self.terminal,
            "make tag requires an interactive terminal; no bypass is available"
        );
        ensure!(
            self.branch()? == "main",
            "release tags must be created on main"
        );
        ensure!(
            self.changed(&[])?.is_empty(),
            "release tagging requires a clean checkout"
        );
        self.git(&[
            "fetch",
            "--no-tags",
            "origin",
            "+refs/heads/main:refs/remotes/origin/main",
        ])?;
        let head = self.head()?;
        ensure!(
            self.git(&["rev-parse", "refs/remotes/origin/main^{commit}"])?
                .trim()
                == head,
            "HEAD must equal current origin/main"
        );
        let version = self.version()?;
        let notes = section(&self.read("CHANGELOG.md")?, &version)?;
        let name = format!("v{version}");
        ensure!(
            self.git(&["tag", "--list", &name])?.trim().is_empty(),
            "{name} already exists locally"
        );
        for line in self.git(&["ls-remote", "--tags", "origin"])?.lines() {
            if let Some((hash, reference)) = line.split_once('\t') {
                let tag = reference
                    .trim_start_matches("refs/tags/")
                    .trim_end_matches("^{}");
                ensure!(tag != name, "{name} already exists on origin");
                ensure!(
                    !(release_tag(tag) && hash == head),
                    "HEAD already has remote release tag {tag}"
                );
            }
        }
        for tag in self.git(&["tag", "--points-at", "HEAD"])?.lines() {
            ensure!(!release_tag(tag), "HEAD already has release tag {tag}");
        }
        let message = format!("Release {name}\n\n{notes}\n");
        println!("{name} -> {head}\n{message}");
        self.captcha()?;
        self.command(
            "git",
            &["tag", "-a", &name, &head, "--cleanup=verbatim", "-F", "-"],
            &message,
        )?;
        self.git(&["push", "--no-follow-tags", "origin", &format!("refs/tags/{name}")])
            .with_context(||format!("local tag {name} retained; resolve the error and explicitly push that tag (do not recreate it)"))?;
        println!("Pushed {name}; release.yml will verify, sign, accept, and publish the release.");
        Ok(())
    }

    pub fn validate(&self, tag: &str) -> Result<String> {
        ensure!(
            release_tag(tag),
            "expected stable vMAJOR.MINOR.PATCH tag without leading zeroes"
        );
        let version = self.version()?;
        ensure!(tag[1..] == version, "tag does not match VERSION");
        ensure!(
            self.changed(&[])?.is_empty(),
            "release requires a clean checkout"
        );
        let head = self.head()?;
        ensure!(
            self.git(&["rev-parse", &format!("refs/tags/{tag}^{{commit}}")])?
                .trim()
                == head,
            "tag does not resolve to checked-out commit"
        );
        self.git(&[
            "merge-base",
            "--is-ancestor",
            &head,
            "refs/remotes/origin/main",
        ])
        .context("release commit is not in origin/main history")?;
        section(&self.read("CHANGELOG.md")?, &version)?;
        Ok(head)
    }

    pub fn remote_tag(&self, tag: &str, head: &str) -> Result<()> {
        let tag_ref = format!("refs/tags/{tag}");
        let peeled_ref = format!("{tag_ref}^{{}}");
        let raw = self.git(&["ls-remote", "--tags", "origin", &tag_ref, &peeled_ref])?;
        let mut target = None;
        let mut peeled = None;
        for line in raw.lines() {
            if let Some((hash, reference)) = line.split_once('\t') {
                if reference == peeled_ref {
                    peeled = Some(hash);
                } else if reference == tag_ref {
                    target = Some(hash);
                }
            }
        }
        ensure!(
            peeled.or(target) == Some(head),
            "remote tag no longer resolves to the validated commit"
        );
        Ok(())
    }
}
