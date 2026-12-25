//! State behind the container Logs tab: a bounded line buffer fed by a followed log stream.

use gpui::UniformListScrollHandle;

use crate::selection::Selection;

/// Lines kept in memory; older ones are dropped as new ones arrive.
pub const MAX_LINES: usize = 20_000;
/// Dropped in blocks so trimming isn't paid on every line.
const TRIM_BLOCK: usize = 2_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogStatus {
    /// Connecting to the engine.
    Loading,
    /// Connected and following new output.
    Streaming,
    /// The stream ended (container stopped); we reattach when it runs again.
    Ended,
    Error(String),
}

pub struct LogView {
    lines: Vec<String>,
    /// Lines dropped so far, so that a line keeps its id (see [`Self::first_id`]) for good.
    dropped: usize,
    /// Bytes of an unfinished last line (may end mid UTF-8 sequence).
    partial: Vec<u8>,
    /// Index of the longest line, which sizes the horizontal scroll area.
    longest: usize,
    pub status: LogStatus,
    /// Keep the view pinned to the newest line.
    pub follow: bool,
    pub scroll: UniformListScrollHandle,
    pub selection: Selection,
}

impl LogView {
    pub fn new() -> Self {
        Self {
            lines: Vec::new(),
            dropped: 0,
            partial: Vec::new(),
            longest: 0,
            status: LogStatus::Loading,
            follow: true,
            scroll: UniformListScrollHandle::new(),
            selection: Selection::default(),
        }
    }

    /// The id of the first line. Ids count every line since the last clear, so unlike indexes they
    /// stay with their line when old ones are dropped.
    pub const fn first_id(&self) -> usize {
        self.dropped
    }

    /// Number of rows to display, counting an unfinished last line.
    pub fn len(&self) -> usize {
        self.lines.len() + usize::from(!self.partial.is_empty())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn line(&self, ix: usize) -> String {
        self.lines.get(ix).map_or_else(
            || strip_ansi(&String::from_utf8_lossy(&self.partial)),
            Clone::clone,
        )
    }

    /// Index of the longest row, or `None` when empty.
    pub fn longest(&self) -> Option<usize> {
        (!self.is_empty()).then(|| self.longest.min(self.len() - 1))
    }

    /// True when the viewport shows the last line (or there is nothing to scroll).
    pub fn at_bottom(&self) -> bool {
        let base = self.scroll.0.borrow().base_handle.clone();
        base.max_offset().height + base.offset().y <= gpui::px(24.)
    }

    pub fn clear(&mut self) {
        self.lines.clear();
        self.partial.clear();
        self.longest = 0;
        self.dropped = 0;
        self.selection = Selection::default();
    }

    /// Appends raw log bytes, splitting them into lines.
    #[allow(
        clippy::indexing_slicing,
        reason = "indices come from `find`/`position` over the same buffer"
    )]
    pub fn push(&mut self, bytes: &[u8]) {
        let mut rest = bytes;
        while let Some(nl) = rest.iter().position(|&b| b == b'\n') {
            let (head, tail) = rest.split_at(nl);
            self.partial.extend_from_slice(head);
            let mut line = std::mem::take(&mut self.partial);
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            self.push_line(strip_ansi(&String::from_utf8_lossy(&line)));
            rest = &tail[1..];
        }
        self.partial.extend_from_slice(rest);
        if self.lines.len() > MAX_LINES + TRIM_BLOCK {
            self.lines.drain(..TRIM_BLOCK);
            self.dropped += TRIM_BLOCK;
            self.longest = (0..self.lines.len())
                .max_by_key(|&i| self.lines[i].chars().count())
                .unwrap_or(0);
        }
    }

    fn push_line(&mut self, line: String) {
        if line.chars().count()
            > self
                .lines
                .get(self.longest)
                .map_or(0, |l| l.chars().count())
        {
            self.longest = self.lines.len();
        }
        self.lines.push(line);
    }

    /// Everything as one string (for copying).
    pub fn text(&self) -> String {
        let mut out = self.lines.join("\n");
        if !self.partial.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&strip_ansi(&String::from_utf8_lossy(&self.partial)));
        }
        out
    }
}

/// Removes ANSI escape sequences (colours, cursor movement) from a log line.
pub fn strip_ansi(s: &str) -> String {
    if !s.contains('\x1b') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            // CSI: ESC [ params... final byte in @..~
            Some('[') => {
                chars.next();
                for n in chars.by_ref() {
                    if ('@'..='~').contains(&n) {
                        break;
                    }
                }
            }
            // OSC: ESC ] ... terminated by BEL or ESC \
            Some(']') => {
                chars.next();
                while let Some(n) = chars.next() {
                    if n == '\x07' || (n == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            // Two-character escapes such as ESC c or ESC (B.
            Some(_) => {
                chars.next();
            }
            None => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_lines_across_chunks() {
        let mut v = LogView::new();
        v.push(b"one\ntw");
        assert_eq!(
            (v.len(), v.line(0), v.line(1)),
            (2, "one".into(), "tw".into())
        );
        v.push(b"o\nthree");
        assert_eq!(v.len(), 3);
        assert_eq!(v.line(1), "two");
        assert_eq!(v.line(2), "three");
        v.push(b"\n");
        assert_eq!(v.len(), 3);
        assert_eq!(v.text(), "one\ntwo\nthree");
    }

    #[test]
    fn handles_crlf_blank_lines_and_split_utf8() {
        let mut v = LogView::new();
        let bytes = "héllo\r\n\nlast".as_bytes();
        // Split in the middle of the two-byte 'é'.
        v.push(&bytes[..2]);
        v.push(&bytes[2..]);
        assert_eq!(v.line(0), "héllo");
        assert_eq!(v.line(1), "");
        assert_eq!(v.line(2), "last");
    }

    #[test]
    fn strips_ansi_sequences() {
        assert_eq!(strip_ansi("\x1b[31mred\x1b[0m plain"), "red plain");
        assert_eq!(strip_ansi("\x1b[1;38;5;196mx\x1b[K"), "x");
        assert_eq!(strip_ansi("a\x1b]0;title\x07b"), "ab");
        assert_eq!(strip_ansi("no escapes"), "no escapes");
        let mut v = LogView::new();
        v.push(b"\x1b[32mok\x1b[0m\n");
        assert_eq!(v.line(0), "ok");
    }

    #[test]
    fn tracks_the_longest_line() {
        let mut v = LogView::new();
        v.push(b"a\nlonger line\nb\n");
        assert_eq!(v.longest(), Some(1));
        assert_eq!(LogView::new().longest(), None);
    }

    #[test]
    fn trims_old_lines_when_full() {
        let mut v = LogView::new();
        let big: String = (0..MAX_LINES + TRIM_BLOCK + 5)
            .map(|i| format!("l{i}\n"))
            .collect::<Vec<_>>()
            .concat();
        v.push(big.as_bytes());
        assert_eq!(v.len(), MAX_LINES + 5);
        assert_eq!(v.first_id(), TRIM_BLOCK);
        assert_eq!(v.line(0), format!("l{TRIM_BLOCK}"));
        assert_eq!(
            v.line(v.len() - 1),
            format!("l{}", MAX_LINES + TRIM_BLOCK + 4)
        );
        assert!(v.longest().unwrap() < v.len());
    }
}
