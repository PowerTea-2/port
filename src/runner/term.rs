//! Turns a raw PTY byte stream into clean text lines (ANSI stripped,
//! carriage returns honoured, UTF-8 safe across chunk boundaries).
use std::collections::VecDeque;

// The states are named after the escape sequences they are inside (ESC, CSI, OSC, ESC within OSC).
#[allow(clippy::enum_variant_names)]
#[derive(Clone, Copy, PartialEq, Debug)]
enum Esc {
    None,
    Esc,
    Csi,
    Osc,
    OscEsc,
    Skip1,
}

pub struct LineAssembler {
    pending: Vec<u8>,
    current: String,
    cr: bool,
    esc: Esc,
    lines: VecDeque<String>,
    max: usize,
}

fn split_utf8(b: &[u8]) -> (String, Vec<u8>) {
    match std::str::from_utf8(b) {
        Ok(s) => (s.to_string(), Vec::new()),
        Err(e) if e.error_len().is_none() => {
            let v = e.valid_up_to();
            (
                String::from_utf8_lossy(&b[..v]).into_owned(),
                b[v..].to_vec(),
            )
        }
        Err(_) => (String::from_utf8_lossy(b).into_owned(), Vec::new()),
    }
}

impl LineAssembler {
    pub fn new(max_lines: usize) -> Self {
        Self {
            pending: Vec::new(),
            current: String::new(),
            cr: false,
            esc: Esc::None,
            lines: VecDeque::new(),
            max: max_lines.max(1),
        }
    }

    /// Feeds bytes; returns lines completed by this chunk.
    pub fn feed(&mut self, data: &[u8]) -> Vec<String> {
        self.pending.extend_from_slice(data);
        let bytes = std::mem::take(&mut self.pending);
        let (text, rest) = split_utf8(&bytes);
        self.pending = rest;
        let mut done = Vec::new();
        for ch in text.chars() {
            match self.esc {
                Esc::Esc => {
                    self.esc = match ch {
                        '[' => Esc::Csi,
                        ']' => Esc::Osc,
                        '(' | ')' | '*' | '+' | '#' => Esc::Skip1,
                        _ => Esc::None,
                    };
                    continue;
                }
                Esc::Csi => {
                    if ('@'..='~').contains(&ch) {
                        self.esc = Esc::None;
                    }
                    continue;
                }
                Esc::Osc => {
                    self.esc = match ch {
                        '\x07' => Esc::None,
                        '\x1b' => Esc::OscEsc,
                        _ => Esc::Osc,
                    };
                    continue;
                }
                Esc::OscEsc | Esc::Skip1 => {
                    self.esc = Esc::None;
                    continue;
                }
                Esc::None => {}
            }
            match ch {
                '\x1b' => self.esc = Esc::Esc,
                '\n' => {
                    self.cr = false;
                    let line = std::mem::take(&mut self.current);
                    self.lines.push_back(line.clone());
                    while self.lines.len() > self.max {
                        self.lines.pop_front();
                    }
                    done.push(line);
                }
                '\r' => self.cr = true,
                '\x08' => {
                    self.current.pop();
                }
                '\t' => {
                    if self.cr {
                        self.current.clear();
                        self.cr = false;
                    }
                    self.current.push_str("    ");
                }
                c if (c as u32) < 0x20 || c == '\x7f' => {}
                c => {
                    if self.cr {
                        self.current.clear();
                        self.cr = false;
                    }
                    self.current.push(c);
                }
            }
        }
        done
    }

    pub fn partial(&self) -> &str {
        &self.current
    }

    pub fn lines(&self) -> &VecDeque<String> {
        &self.lines
    }
}

/// One-shot helper: strips ANSI/control sequences from text.
pub fn strip_ansi(s: &str) -> String {
    let mut a = LineAssembler::new(usize::MAX / 2);
    let mut out = a.feed(s.as_bytes());
    if !a.partial().is_empty() {
        out.push(a.partial().to_string());
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_colors() {
        assert_eq!(strip_ansi("\x1b[32;01m>>>\x1b[0m hello"), ">>> hello");
    }

    #[test]
    fn carriage_return_overwrites() {
        let mut a = LineAssembler::new(10);
        let l = a.feed(b"10%\r50%\r100%\nnext\n");
        assert_eq!(l, vec!["100%", "next"]);
    }

    #[test]
    fn crlf_keeps_line() {
        let mut a = LineAssembler::new(10);
        assert_eq!(a.feed(b"abc\r\n"), vec!["abc"]);
    }

    #[test]
    fn utf8_split_across_chunks() {
        let mut a = LineAssembler::new(10);
        let s = "✓ ok\n".as_bytes();
        assert!(a.feed(&s[..2]).is_empty());
        assert_eq!(a.feed(&s[2..]), vec!["✓ ok"]);
    }

    #[test]
    fn osc_and_partial() {
        let mut a = LineAssembler::new(10);
        a.feed(b"\x1b]0;title\x07prompt [Yes/No] ");
        assert_eq!(a.partial(), "prompt [Yes/No] ");
    }

    #[test]
    fn ring_is_bounded() {
        let mut a = LineAssembler::new(2);
        a.feed(b"1\n2\n3\n");
        assert_eq!(a.lines().len(), 2);
        assert_eq!(a.lines().front().unwrap(), "2");
    }
}
