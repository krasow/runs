// `runs __log <file>`: turns a terminal's raw output (stdin) into a readable log file.
//
// What a program prints to a terminal isn't plain text: lines end in "\r\n", progress bars redraw
// one line over and over with "\r", and there are codes like "clear line". Written to a file as-is,
// `less` shows ^M everywhere and every progress-bar redraw run together. This filter writes a line
// only when it ends, keeping its final state; keeps colors (less -R shows them); drops other codes.

use std::fs::OpenOptions;
use std::io::{Read, Write};

pub fn run(path: &str) -> Result<(), String> {
    let mut file = OpenOptions::new().create(true).append(true).open(path).map_err(|e| format!("{path}: {e}"))?;
    let mut cleaner = Cleaner::default();
    let mut buffer = [0u8; 8192];
    let mut stdin = std::io::stdin().lock();
    loop {
        let count = match stdin.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(count) => count,
        };
        let lines = cleaner.feed(&buffer[..count]);
        if !lines.is_empty() {
            file.write_all(&lines).map_err(|e| e.to_string())?;
            file.flush().map_err(|e| e.to_string())?;
        }
    }
    // Whatever was on the last line when the window closed.
    file.write_all(&cleaner.finish()).map_err(|e| e.to_string())
}

#[derive(Default)]
struct Cleaner {
    /// The line being built.
    line: Vec<u8>,
    /// Saw "\r": the line is overwritten unless "\n" comes next (then it was just a line ending).
    carriage_return: bool,
    /// Inside an escape sequence ("\x1b[...letter"), collected here.
    escape: Option<Vec<u8>>,
}

impl Cleaner {
    /// Takes raw bytes; returns the complete lines they finished.
    fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut done = Vec::new();
        for &byte in bytes {
            if let Some(escape) = &mut self.escape {
                escape.push(byte);
                let finished = escape.len() > 1 && (byte.is_ascii_alphabetic() || byte == b'~');
                let not_csi = escape.len() == 1 && byte != b'[';
                if finished || not_csi || escape.len() > 32 {
                    // Keep color codes ("\x1b[...m"); drop the rest (cursor moves, clear line, ...).
                    if finished && byte == b'm' {
                        self.line.push(0x1b);
                        self.line.extend_from_slice(escape);
                    }
                    self.escape = None;
                }
                continue;
            }
            match byte {
                b'\n' => {
                    done.extend_from_slice(&self.line);
                    done.push(b'\n');
                    self.line.clear();
                    self.carriage_return = false;
                }
                b'\r' => self.carriage_return = true,
                0x1b => self.escape = Some(Vec::new()),
                b'\t' => self.push(byte),
                byte if byte < 0x20 || byte == 0x7f => {} // bells, backspaces, ...
                byte => self.push(byte),
            }
        }
        done
    }

    fn push(&mut self, byte: u8) {
        if self.carriage_return {
            // "\r" followed by more text: the line was redrawn, so start it over.
            self.line.clear();
            self.carriage_return = false;
        }
        self.line.push(byte);
    }

    fn finish(self) -> Vec<u8> {
        if self.line.is_empty() {
            Vec::new()
        } else {
            let mut last = self.line;
            last.push(b'\n');
            last
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Cleaner;

    fn clean(raw: &str) -> String {
        let mut cleaner = Cleaner::default();
        let mut out = cleaner.feed(raw.as_bytes());
        out.extend(cleaner.finish());
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn terminal_line_endings_become_newlines() {
        assert_eq!(clean("hello\r\nworld\r\n"), "hello\nworld\n");
    }

    #[test]
    fn progress_bar_redraws_keep_only_the_final_state() {
        assert_eq!(clean("[#..] 1/3\r[##.] 2/3\r[###] 3/3\r\ndone\r\n"), "[###] 3/3\ndone\n");
    }

    #[test]
    fn keeps_colors_but_drops_other_codes() {
        assert_eq!(clean("\x1b[32mok\x1b[0m\x1b[K\x07\r\n"), "\x1b[32mok\x1b[0m\n");
    }

    #[test]
    fn a_line_split_across_reads_still_works() {
        let mut cleaner = Cleaner::default();
        let mut out = cleaner.feed(b"step 1\r");
        out.extend(cleaner.feed(b"\nstep 2\r\n"));
        assert_eq!(String::from_utf8(out).unwrap(), "step 1\nstep 2\n");
    }
}
