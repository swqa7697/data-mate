use crate::App;
use anyhow::{Context, Result, ensure};
use regex::Regex;
use std::{cmp::Ordering, collections::HashSet, fs, io::Write, sync::LazyLock};
use tempfile::NamedTempFile;

static HEADING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^## \[([^\]]+)\](?: - [0-9]{4}-[0-9]{2}-[0-9]{2})?$").unwrap());
static ENTRY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^[-*] [^\t\n\x0C\r ]").unwrap());

pub fn valid_version(version: &str) -> bool {
    let mut parts = version.split('.');
    (0..3).all(|_| {
        parts.next().is_some_and(|part| {
            !part.is_empty()
                && (part.len() == 1 || !part.starts_with('0'))
                && part.bytes().all(|b| b.is_ascii_digit())
        })
    }) && parts.next().is_none()
}

pub fn parse_version(raw: &str) -> Result<&str> {
    let value = raw.strip_suffix('\n').unwrap_or(raw);
    ensure!(
        valid_version(value),
        "VERSION must contain one stable X.Y.Z version without leading zeroes"
    );
    Ok(value)
}

pub fn compare_versions(left: &str, right: &str) -> Ordering {
    left.split('.')
        .map(|p| (p.len(), p))
        .cmp(right.split('.').map(|p| (p.len(), p)))
}

fn next_version(version: &str, part: &str) -> Result<String> {
    let index = ["major", "minor", "patch"]
        .iter()
        .position(|&s| s == part)
        .context("bump requires major, minor, or patch")?;
    let mut parts: Vec<_> = version.split('.').collect();
    // Carry through the decimal digits without a machine-integer size limit.
    let mut digits = parts[index].as_bytes().to_vec();
    let last = digits.iter().rposition(|&b| b != b'9');
    if let Some(i) = last {
        digits[i] += 1;
        digits[i + 1..].fill(b'0');
    } else {
        digits.fill(b'0');
        digits.insert(0, b'1');
    }
    parts[index] = std::str::from_utf8(&digits)?;
    parts[index + 1..].fill("0");
    Ok(parts.join("."))
}

pub fn section(raw: &str, version: &str) -> Result<String> {
    let lines: Vec<_> = raw.split('\n').collect();
    let mut sections = HashSet::new();
    let (mut start, mut end) = (None, lines.len());
    for (i, line) in lines.iter().enumerate() {
        if line.starts_with("## ") && start.is_some() && end == lines.len() {
            end = i;
        }
        if let Some(m) = HEADING.captures(line) {
            let name = m.get(1).unwrap().as_str();
            ensure!(
                sections.insert(name),
                "duplicate CHANGELOG section [{name}]"
            );
            if name == version {
                start = Some(i + 1);
            }
        }
    }
    let start = start.with_context(|| format!("CHANGELOG has no [{version}] section"))?;
    let text = lines[start..end].join("\n");
    ensure!(
        ENTRY.is_match(&text),
        "CHANGELOG [{version}] has no entries"
    );
    Ok(text.trim_matches('\n').into())
}

fn roll(raw: &str, version: &str, day: &str) -> Result<String> {
    section(raw, "Unreleased")?;
    let mut lines = vec![];
    for line in raw.split('\n') {
        if let Some(m) = HEADING.captures(line) {
            ensure!(&m[1] != version, "CHANGELOG [{version}] already exists");
            if &m[1] == "Unreleased" {
                lines.push(format!("## [Unreleased]\n\n## [{version}] - {day}"));
                continue;
            }
        }
        lines.push(line.to_owned());
    }
    Ok(lines.join("\n"))
}

impl App {
    fn prepare(&self, name: &str, text: &str) -> Result<NamedTempFile> {
        let mut file = NamedTempFile::new_in(&self.root)?;
        file.write_all(text.as_bytes())?;
        file.as_file()
            .set_permissions(fs::metadata(self.root.join(name))?.permissions())?;
        Ok(file)
    }

    pub fn bump(&self, part: &str, day: &str) -> Result<()> {
        ensure!(
            self.changed(&["--", "VERSION", "CHANGELOG.md"])?.is_empty(),
            "release files already modified; commit or stash them before bumping"
        );
        let old = self.read("VERSION")?;
        let version = parse_version(&old)?;
        let next = next_version(version, part)?;
        let rolled = roll(&self.read("CHANGELOG.md")?, &next, day)?;
        let version_path = self.root.join("VERSION");
        let new_version = self.prepare("VERSION", &next)?;
        let new_log = self.prepare("CHANGELOG.md", &rolled)?;
        let backup = self.prepare("VERSION", &old)?;
        new_version.persist(&version_path)?;
        if let Err(error) = new_log.persist(self.root.join("CHANGELOG.md")) {
            backup
                .persist(&version_path)
                .with_context(|| format!("{error}; restore VERSION"))?;
            return Err(error.into());
        }
        println!(
            "Bumped {version} -> {next} and rolled CHANGELOG.md. Next: make release-commit on a release branch."
        );
        Ok(())
    }
}
