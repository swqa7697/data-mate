//! Line editing for public terminal forms. Positions count Unicode characters.
use super::{cancel, print, read_byte};
use crate::management::CliError;
use std::{cell::RefCell, collections::VecDeque, os::fd::BorrowedFd, time::Instant};
use zeroize::Zeroizing;

// Each command runs once in its own process. Only visible answers enter history.
thread_local! {
    static HISTORY: RefCell<VecDeque<String>> = const { RefCell::new(VecDeque::new()) };
}

struct Screen {
    position: usize,
    prompt_width: usize,
    visible: bool,
}
impl Screen {
    fn write(&mut self, c: char) -> Result<(), CliError> {
        print(c.encode_utf8(&mut [0; 4]))?;
        self.position += 1;
        if self.position.is_multiple_of(80) {
            print("\r\n")?;
        }
        Ok(())
    }

    fn move_to(&mut self, cursor: usize) -> Result<(), CliError> {
        if !self.visible {
            return Ok(());
        }
        let target = self.prompt_width + cursor;
        for (from, to, back, forward) in [
            (self.position / 80, target / 80, 'A', 'B'),
            (self.position % 80, target % 80, 'D', 'C'),
        ] {
            let step = if from > to { back } else { forward };
            match from.abs_diff(to) {
                0 => {}
                1 => print(&format!("\x1b[{step}"))?,
                n => print(&format!("\x1b[{n}{step}"))?,
            }
        }
        self.position = target;
        Ok(())
    }
}
struct Line {
    text: Zeroizing<Vec<char>>,
    cursor: usize,
    screen: Screen,
}
impl Line {
    fn redraw(&mut self, start: usize, erased: usize) -> Result<(), CliError> {
        if self.screen.visible {
            self.screen.move_to(start)?;
            for &c in &self.text[start..] {
                self.screen.write(c)?;
            }
            for _ in 0..erased {
                self.screen.write(' ')?;
            }
            self.screen.move_to(self.cursor)?;
        }
        Ok(())
    }

    fn delete(&mut self, first: usize, last: usize) -> Result<(), CliError> {
        if first != last {
            self.text[first..last].fill('\0');
            self.text.drain(first..last);
            self.cursor = first;
            if self.screen.visible {
                self.screen.move_to(first)?;
                for &c in &self.text[first..] {
                    self.screen.write(c)?;
                }
                let erased = last - first;
                print(&" ".repeat(erased))?;
                self.screen.position += erased;
                if self.screen.position.is_multiple_of(80) {
                    print("\r\n")?;
                }
                self.screen.move_to(first)?;
            }
        }
        Ok(())
    }

    fn previous_word(&self) -> usize {
        let mut pos = self.cursor;
        while pos > 0 && self.text[pos - 1] == ' ' {
            pos -= 1;
        }
        while pos > 0 && self.text[pos - 1] != ' ' {
            pos -= 1;
        }
        pos
    }
    fn next_word(&self) -> usize {
        let mut pos = self.cursor;
        while pos < self.text.len() && self.text[pos] != ' ' {
            pos += 1;
        }
        while pos < self.text.len() && self.text[pos] == ' ' {
            pos += 1;
        }
        pos
    }
}

// Read one complete escape sequence. Discard unknown controls as a unit.
fn escape(fd: BorrowedFd<'_>, end: Option<Instant>) -> Result<Vec<u8>, CliError> {
    let mut key = Vec::new();
    loop {
        let b = read_byte(fd, end)?;
        if key.len() < 8 {
            key.push(b);
        }
        if b.is_ascii_alphabetic() || b == b'~' {
            return Ok(key);
        }
        if matches!(b, 3 | 4) {
            return Err(cancel());
        }
    }
}

pub(super) fn read(
    label: &str,
    hidden: bool,
    fd: BorrowedFd<'_>,
    end: Option<Instant>,
) -> Result<String, CliError> {
    let prompt = format!("{label}: ");
    let mut line = Line {
        text: Zeroizing::new(Vec::new()),
        cursor: 0,
        screen: Screen {
            position: 0,
            prompt_width: prompt.chars().count(),
            visible: !hidden,
        },
    };
    for c in prompt.chars() {
        line.screen.write(c)?;
    }
    let mut history_index = 0;
    let mut pending = Zeroizing::new(String::new());
    let mut pasting = false;
    loop {
        let mut b = read_byte(fd, end)?;
        if b == 27 {
            let seq = escape(fd, end)?;
            b = match seq.as_slice() {
                b"[200~" => {
                    pasting = true;
                    continue;
                }
                b"[201~" => {
                    pasting = false;
                    continue;
                }
                b"[D" => 2,
                b"[C" => 6,
                b"[H" => 1,
                b"[F" => 5,
                b"[A" => 16,
                b"[B" => 14,
                b"[3~" => 4,
                b"[1;3D" => {
                    line.cursor = line.previous_word();
                    line.screen.move_to(line.cursor)?;
                    continue;
                }
                b"[1;3C" => {
                    line.cursor = line.next_word();
                    line.screen.move_to(line.cursor)?;
                    continue;
                }
                _ => continue,
            };
            // Delete on an empty line leaves the prompt active.
            if seq == b"[3~" && line.text.is_empty() {
                continue;
            }
        }
        if matches!(b, b'\n' | b'\r') {
            line.screen.move_to(line.text.len())?;
            print("\r\n")?;
            if pasting {
                return Err(cancel());
            }
            let answer: String = line.text.iter().collect();
            if !hidden {
                HISTORY.with_borrow_mut(|h| {
                    h.push_front(answer.clone());
                    h.truncate(100);
                });
            }
            return Ok(answer);
        }
        if !pasting {
            match b {
                3 => return Err(cancel()),
                4 if line.text.is_empty() => return Err(cancel()),
                4 => {
                    line.delete(line.cursor, (line.cursor + 1).min(line.text.len()))?;
                    continue;
                }
                8 | 127 => {
                    line.delete(line.cursor.saturating_sub(1), line.cursor)?;
                    continue;
                }
                21 => {
                    line.delete(0, line.cursor)?;
                    continue;
                }
                23 => {
                    line.delete(line.previous_word(), line.cursor)?;
                    continue;
                }
                11 => {
                    line.delete(line.cursor, line.text.len())?;
                    continue;
                }
                1 => line.cursor = 0,
                5 => line.cursor = line.text.len(),
                6 => line.cursor = (line.cursor + 1).min(line.text.len()),
                2 => line.cursor = line.cursor.saturating_sub(1),
                12 => {
                    print("\x1b[2J\x1b[H")?;
                    line.screen.position = 0;
                    for c in prompt.chars() {
                        line.screen.write(c)?;
                    }
                    line.redraw(0, 0)?;
                    continue;
                }
                20 => {
                    if line.text.len() >= 2 && line.cursor > 0 {
                        let i = line.cursor.min(line.text.len() - 1);
                        line.text.swap(i, i - 1);
                        line.cursor = (line.cursor + 1).min(line.text.len());
                        line.redraw(i - 1, 0)?;
                    }
                    continue;
                }
                14 | 16 => {
                    if b == 14 && history_index == 0 {
                        continue;
                    }
                    let next = if b == 14 {
                        history_index - 1
                    } else {
                        history_index + 1
                    };
                    let recalled = if next == 0 {
                        Some(pending.to_string())
                    } else {
                        HISTORY.with_borrow(|h| h.get(next - 1).cloned())
                    };
                    if let Some(recalled) = recalled {
                        if history_index == 0 {
                            *pending = line.text.iter().collect();
                        }
                        history_index = next;
                        let old = line.text.len();
                        line.text = Zeroizing::new(recalled.chars().collect());
                        line.cursor = line.text.len();
                        line.redraw(0, old.saturating_sub(line.text.len()))?;
                    }
                    continue;
                }
                _ => {}
            }
            if b < 32 {
                line.screen.move_to(line.cursor)?;
                continue;
            }
        }
        let width = match b {
            0..=127 => 1,
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => return Err(cancel()),
        };
        let mut bytes = Zeroizing::new([0u8; 4]);
        bytes[0] = b;
        for byte in &mut bytes[1..width] {
            *byte = read_byte(fd, end)?;
        }
        let c = std::str::from_utf8(&bytes[..width])
            .ok()
            .and_then(|s| s.chars().next())
            .ok_or_else(cancel)?;
        if line.text.len() < 4096 {
            let at = line.cursor;
            line.text.insert(at, c);
            line.cursor += 1;
            line.redraw(at, 0)?;
        }
    }
}
