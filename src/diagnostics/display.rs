use super::{CliError, ResultRow, error};
use std::{
    env,
    io::{self, IsTerminal, Write},
    sync::mpsc,
    thread,
    time::Duration,
};
use unicode_width::UnicodeWidthStr;
pub(super) fn size() -> (usize, usize) {
    let mut size = std::mem::MaybeUninit::<libc::winsize>::uninit();
    // SAFETY: TIOCGWINSZ writes a winsize when stdout is a terminal.
    if unsafe { libc::ioctl(1, libc::TIOCGWINSZ, size.as_mut_ptr()) } == 0 {
        let v = unsafe { size.assume_init() };
        if v.ws_col > 0 && v.ws_row > 0 {
            return (v.ws_col.into(), v.ws_row.into());
        }
    }
    (80, 24)
}
enum Update {
    Report(usize, ResultRow),
    Pause(mpsc::SyncSender<()>),
    Resume,
    Stop,
}
pub(super) struct Board {
    tx: mpsc::Sender<Update>,
    thread: thread::JoinHandle<io::Result<()>>,
    live: bool,
}
impl Board {
    pub(super) fn start(aliases: Vec<String>) -> Self {
        let terminal = io::stdout().is_terminal();
        let live =
            terminal && env::var("TERM").is_ok_and(|term| !term.is_empty() && term != "dumb");
        let color = terminal && env::var_os("NO_COLOR").is_none();
        let (tx, rx) = mpsc::channel();
        let thread = thread::spawn(move || {
            let mut view = View {
                rows: vec![None; aliases.len()],
                aliases,
                live,
                color,
                committed: 0,
                drawn: 0,
                phase: 0,
            };
            if live {
                view.draw(false)?;
            }
            let mut paused = false;
            loop {
                let event = if live && !paused {
                    match rx.recv_timeout(Duration::from_millis(100)) {
                        Ok(v) => Some(v),
                        Err(mpsc::RecvTimeoutError::Timeout) => None,
                        Err(_) => break,
                    }
                } else {
                    let Ok(v) = rx.recv() else { break };
                    Some(v)
                };
                match event {
                    Some(Update::Report(i, r)) => view.rows[i] = Some(r),
                    Some(Update::Pause(ack)) => {
                        if view.drawn > 0 && !paused {
                            io::stdout().lock().write_all(view.erase().as_bytes())?;
                            io::stdout().flush()?;
                            view.drawn = 0;
                        }
                        paused = true;
                        let _ = ack.send(());
                    }
                    Some(Update::Resume) => paused = false,
                    Some(Update::Stop) => break,
                    None => {}
                }
                if !paused {
                    view.draw(false)?;
                }
            }
            if !paused {
                view.draw(true)?;
            }
            Ok(())
        });
        Self { tx, thread, live }
    }
    pub(super) fn report(&self, i: usize, r: ResultRow) {
        let _ = self.tx.send(Update::Report(i, r));
    }
    pub(super) fn pause(&self) {
        if self.live {
            let (ack, wait) = mpsc::sync_channel(0);
            if self.tx.send(Update::Pause(ack)).is_ok() {
                let _ = wait.recv();
            }
        }
    }
    pub(super) fn resume(&self) {
        if self.live {
            let _ = self.tx.send(Update::Resume);
        }
    }
    pub(super) fn finish(self) -> Result<(), CliError> {
        let _ = self.tx.send(Update::Stop);
        self.thread
            .join()
            .ok()
            .and_then(Result::ok)
            .ok_or_else(|| error(1, "cannot write terminal output"))
    }
}
struct View {
    aliases: Vec<String>,
    rows: Vec<Option<ResultRow>>,
    live: bool,
    color: bool,
    committed: usize,
    drawn: usize,
    phase: usize,
}
impl View {
    fn erase(&self) -> String {
        if self.drawn > 0 {
            format!("\r\x1b[{}A\x1b[J", self.drawn)
        } else {
            "\r\x1b[J".into()
        }
    }
    fn lines(&self, i: usize) -> Vec<(String, usize)> {
        let alias = &self.aliases[i];
        let spinner = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        let Some(row) = self.rows[i].as_ref() else {
            let s = format!("{alias}  {}", spinner[self.phase]);
            return vec![(s.clone(), s.width())];
        };
        let (status, tint) = if row.ok {
            ("PASS", "\x1b[32m")
        } else {
            ("FAIL", "\x1b[31m")
        };
        let mut lines = vec![(
            if self.color {
                format!("{alias}  {tint}{status}\x1b[0m")
            } else {
                format!("{alias}  {status}")
            },
            alias.width() + 2 + status.len(),
        )];
        for stage in row.stages.iter().filter(|s| !s.ok) {
            if let Some(e) = &stage.error {
                let line = format!("  {}: {}: {}", stage.stage, e.code, e.message);
                let width = line.width();
                lines.push((line, width));
            }
        }
        lines
    }
    fn draw(&mut self, final_update: bool) -> io::Result<()> {
        self.phase = (self.phase + 1) % 10;
        let (width, height) = if self.live { size() } else { (1, 1) };
        let mut drawn = 0;
        let mut text = String::new();
        for i in self.committed..self.rows.len() {
            let done = self.rows[i].is_some();
            if final_update && !done {
                continue;
            }
            let commit = final_update || (i == self.committed && done);
            let lines = self.lines(i);
            if commit {
                self.committed = i + 1;
            } else {
                let count: usize = lines.iter().map(|(_, w)| w.div_ceil(width).max(1)).sum();
                if drawn + count >= height {
                    break;
                }
                drawn += count;
            }
            for (s, _) in lines {
                text.push_str(&s);
                text.push('\n');
            }
        }
        if self.live && (self.drawn > 0 || !text.is_empty()) {
            text.insert_str(0, &self.erase());
        }
        self.drawn = drawn;
        if !text.is_empty() {
            let mut out = io::stdout().lock();
            out.write_all(text.as_bytes())?;
            out.flush()?;
        }
        Ok(())
    }
}
