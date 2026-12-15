//! Checkout-only release maintenance commands.

mod changes;
mod git;
mod publish;
#[cfg(test)]
mod tests;

use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, IsTerminal, Write},
    os::unix::ffi::OsStringExt,
    path::PathBuf,
    process::{ExitCode, Stdio},
    time::Duration,
};
use tokio::{io::AsyncWriteExt, process::Command, runtime::Runtime};

struct App {
    root: PathBuf,
    runtime: Runtime,
    terminal: bool,
    #[cfg(test)]
    env: std::collections::HashMap<String, String>,
    #[cfg(test)]
    answer: String,
}

impl App {
    fn new(root: PathBuf) -> Result<Self> {
        Ok(Self {
            root,
            runtime: tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?,
            terminal: io::stdin().is_terminal(),
            #[cfg(test)]
            env: Default::default(),
            #[cfg(test)]
            answer: String::new(),
        })
    }

    fn command(&self, program: &str, args: &[&str], input: &str) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.command_bytes(program, args, input)?).into_owned())
    }

    fn command_bytes(
        &self,
        program: &str,
        args: &[impl AsRef<OsStr>],
        input: &str,
    ) -> Result<Vec<u8>> {
        let mut cmd = Command::new(program);
        cmd.current_dir(&self.root)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(test)]
        {
            cmd.env_clear().envs(&self.env);
        }
        self.runtime.block_on(async {
            let run = async {
                let mut child = cmd.spawn().with_context(|| format!("start {program}"))?;
                let mut stdin = child.stdin.take().context("open child input")?;
                let write = async {
                    if !input.is_empty() {
                        stdin.write_all(input.as_bytes()).await?;
                    }
                    drop(stdin);
                    io::Result::Ok(())
                };
                let (output, ()) = tokio::try_join!(child.wait_with_output(), write)?;
                ensure!(output.status.success(), "{program} {}: {}: {}", args.iter().map(|arg| arg.as_ref().to_string_lossy()).collect::<Vec<_>>().join(" "),
                    output.status, String::from_utf8_lossy(&output.stderr).trim());
                Ok(output.stdout)
            };
            tokio::select! {
                result = tokio::time::timeout(Duration::from_secs(300), run) => result.context("command timed out")?,
                _ = tokio::signal::ctrl_c() => bail!("release interrupted"),
            }
        })
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        self.command("git", args, "")
    }

    fn confirm(&self, prompt: &str) -> Result<String> {
        ensure!(
            self.terminal,
            "confirmation requires an interactive terminal"
        );
        print!("{prompt}");
        io::stdout().flush()?;
        #[cfg(not(test))]
        {
            let mut line = String::new();
            io::stdin().read_line(&mut line)?;
            ensure!(line.ends_with('\n'), "confirmation aborted");
            Ok(line.trim().to_owned())
        }
        #[cfg(test)]
        {
            Ok(self.answer.clone())
        }
    }

    fn captcha(&self) -> Result<()> {
        ensure!(
            self.terminal,
            "creating a tag requires an interactive terminal"
        );
        let code = captcha_code()?;
        let font = [
            ["███", "█ █", "█ █", "█ █", "███"],
            [" █ ", "██ ", " █ ", " █ ", "███"],
            ["███", "  █", "███", "█  ", "███"],
            ["███", "  █", "███", "  █", "███"],
            ["█ █", "█ █", "███", "  █", "  █"],
            ["███", "█  ", "███", "  █", "███"],
            ["███", "█  ", "███", "█ █", "███"],
            ["███", "  █", "  █", "  █", "  █"],
            ["███", "█ █", "███", "█ █", "███"],
            ["███", "█ █", "███", "  █", "███"],
        ];
        let mut rows: [String; 5] = Default::default();
        for digit in code.bytes() {
            for (row, pixels) in rows.iter_mut().zip(font[(digit - b'0') as usize]) {
                row.push_str("   ");
                row.push_str(pixels);
            }
        }
        for row in rows {
            println!("{row}");
        }
        ensure!(
            self.confirm("Type the four digits above to push the tag and start publication: ")?
                == code,
            "CAPTCHA mismatch; aborted"
        );
        Ok(())
    }

    fn execute(&self, args: &[impl AsRef<OsStr>]) -> Result<()> {
        if let [command, tag, dir] = args
            && command.as_ref() == "publish"
        {
            return self.publish(
                tag.as_ref().to_str().context("invalid release tag")?,
                dir.as_ref().as_ref(),
            );
        }
        let words = args
            .iter()
            .map(|s| s.as_ref().to_str().context("invalid release argument"))
            .collect::<Result<Vec<_>>>()?;
        match words.as_slice() {
            ["bump", part] => self.bump(part, self.command("date", &["+%Y-%m-%d"], "")?.trim()),
            ["commit"] => self.commit(false),
            ["commit", "--yes"] => self.commit(true),
            ["tag"] => self.tag(),
            ["validate", tag] => self.validate(tag).map(drop),
            ["notes", version] => {
                let version = changes::parse_version(version)?;
                writeln!(
                    io::stdout().lock(),
                    "{}",
                    changes::section(&self.read("CHANGELOG.md")?, version)?
                )?;
                Ok(())
            }
            _ => bail!(
                "usage: release {{bump major|minor|patch | commit [--yes] | tag | validate TAG | notes VERSION | publish TAG ARTIFACT_DIRECTORY}}"
            ),
        }
    }

    fn read(&self, name: &str) -> Result<String> {
        let path = self.root.join(name);
        ensure!(
            fs::symlink_metadata(&path)?.is_file(),
            "{name} must be a regular file"
        );
        Ok(fs::read_to_string(path)?)
    }

    fn version(&self) -> Result<String> {
        Ok(changes::parse_version(&self.read("VERSION")?)?.to_owned())
    }
}

#[cfg(not(test))]
fn captcha_code() -> Result<String> {
    use std::io::Read;
    let mut random = fs::File::open("/dev/urandom")?;
    loop {
        let mut bytes = [0; 2];
        random.read_exact(&mut bytes)?;
        let sample = u16::from_ne_bytes(bytes);
        if sample < 60_000 {
            return Ok(format!("{:04}", sample % 10_000));
        }
    }
}

#[cfg(test)]
fn captcha_code() -> Result<String> {
    Ok("1234".into())
}

fn run() -> Result<()> {
    let mut app = App::new(env::current_dir()?)?;
    let mut root = app.command_bytes("git", &["rev-parse", "--show-toplevel"], "")?;
    if root.last() == Some(&b'\n') {
        root.pop();
    }
    app.root = OsString::from_vec(root).into();
    let args: Vec<_> = env::args_os().skip(1).collect();
    app.execute(&args)
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("release: {error:#}");
            ExitCode::FAILURE
        }
    }
}
