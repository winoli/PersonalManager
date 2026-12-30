//! Bounded incremental byte-to-line framing for script stdout/stderr
//! (doc/03 §9).
//!
//! The framer is byte-oriented and keeps at most [`MAX_LINE_BYTES`] bytes per
//! stream buffer. Chunks may split arbitrary UTF-8 sequences, CRLF pairs, or
//! event lines; line text is decoded only when a line is complete. Invalid
//! UTF-8 is replaced with U+FFFD and flagged so structured events can be
//! rejected while ordinary logs remain usable. A line longer than 1 MiB is
//! truncated, tagged with [`TRUNCATION_MARKER`], and the rest of that line is
//! discarded until the next newline so subsequent lines recover immediately.

use std::fmt;

/// Exact stdout structured-event prefix (`@@PM_EVENT` + one ASCII space).
pub const EVENT_PREFIX: &str = "@@PM_EVENT ";
/// Maximum size of one structured event line in bytes (doc/03 §9.4).
pub const MAX_EVENT_BYTES: usize = 64 * 1024;
/// Maximum ordinary stdout/stderr line size in bytes (doc/03 §9.4).
pub const MAX_LINE_BYTES: usize = 1024 * 1024;
/// Marker appended to a truncated ordinary log line.
pub const TRUNCATION_MARKER: &str = "[truncated]";

/// Which script pipe produced a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stream {
    Stdout,
    Stderr,
}

impl fmt::Display for Stream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Stream::Stdout => f.write_str("stdout"),
            Stream::Stderr => f.write_str("stderr"),
        }
    }
}

/// One complete line emitted by the framer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FramedLine {
    pub stream: Stream,
    /// Lossy-decoded line text without its CRLF/LF terminator. Truncated lines
    /// end with [`TRUNCATION_MARKER`] and stay within [`MAX_LINE_BYTES`]
    /// (before lossy expansion of invalid UTF-8 bytes).
    pub text: String,
    /// Number of line content bytes received before truncation, excluding the
    /// line terminator (`CRLF` / `LF`).
    pub content_bytes: usize,
    /// True when the line exceeded [`MAX_LINE_BYTES`]; excess bytes up to the
    /// next newline were discarded and [`TRUNCATION_MARKER`] was appended.
    pub truncated: bool,
    /// True when invalid UTF-8 was replaced by U+FFFD. Structured events with
    /// this flag must not be parsed.
    pub invalid_utf8: bool,
    /// True only for stdout lines that begin with the exact [`EVENT_PREFIX`].
    pub is_event: bool,
}

impl FramedLine {
    /// True when this stdout event candidate is within the 64 KiB event size
    /// limit (doc/03 §9.4).
    pub fn event_within_limit(&self) -> bool {
        self.is_event && !self.truncated && self.content_bytes <= MAX_EVENT_BYTES
    }
}

#[derive(Debug, Default)]
struct LineBuffer {
    buf: Vec<u8>,
    /// A trailing `\r` is deferred until the next byte decides whether it is
    /// part of a CRLF terminator or ordinary content.
    pending_cr: bool,
    /// Overflow state: bytes are counted but dropped until the next newline.
    discarding: bool,
    content_bytes: usize,
}

impl LineBuffer {
    fn accept_byte(&mut self, b: u8) {
        self.content_bytes = self.content_bytes.saturating_add(1);
        if self.discarding {
            return;
        }
        if self.buf.len() < MAX_LINE_BYTES {
            self.buf.push(b);
        } else {
            self.discarding = true;
        }
    }

    fn reset(&mut self) {
        self.buf.clear();
        self.pending_cr = false;
        self.discarding = false;
        self.content_bytes = 0;
    }

    fn push_chunk(&mut self, stream: Stream, chunk: &[u8], out: &mut Vec<FramedLine>) {
        for &b in chunk {
            if b == b'\n' {
                // A deferred CR directly before LF belongs to CRLF, not content.
                self.pending_cr = false;
                if let Some(line) = self.finish_line(stream, false) {
                    out.push(line);
                }
                continue;
            }
            if self.pending_cr {
                // The previous CR was not followed by LF, so it is content.
                self.pending_cr = false;
                self.accept_byte(b'\r');
            }
            if b == b'\r' {
                self.pending_cr = true;
            } else {
                self.accept_byte(b);
            }
        }
    }

    fn finish_stream(&mut self, stream: Stream) -> Option<FramedLine> {
        if self.pending_cr || self.content_bytes > 0 || !self.buf.is_empty() || self.discarding {
            self.finish_line(stream, true)
        } else {
            self.reset();
            None
        }
    }

    fn finish_line(&mut self, stream: Stream, eof: bool) -> Option<FramedLine> {
        if eof && self.pending_cr {
            // A lone CR at EOF is ordinary content.
            self.pending_cr = false;
            self.accept_byte(b'\r');
        }
        let truncated = self.discarding;
        let content_bytes = self.content_bytes;
        if truncated {
            let target = MAX_LINE_BYTES.saturating_sub(TRUNCATION_MARKER.len());
            if self.buf.len() > target {
                let mut cut = target;
                // Do not cut a multibyte UTF-8 sequence in half.
                while cut > 0 && (self.buf[cut] & 0xC0) == 0x80 {
                    cut -= 1;
                }
                self.buf.truncate(cut);
            }
        }
        let invalid_utf8 = std::str::from_utf8(&self.buf).is_err();
        let mut text = String::from_utf8_lossy(&self.buf).into_owned();
        let is_event = stream == Stream::Stdout && self.buf.starts_with(EVENT_PREFIX.as_bytes());
        if truncated {
            text.push_str(TRUNCATION_MARKER);
        }
        self.reset();
        Some(FramedLine {
            stream,
            text,
            content_bytes,
            truncated,
            invalid_utf8,
            is_event,
        })
    }
}

/// Incremental bounded byte framer with independent stdout/stderr buffers.
#[derive(Debug, Default)]
pub struct LineFramer {
    stdout: LineBuffer,
    stderr: LineBuffer,
}

impl LineFramer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed a chunk from `stream`, returning every line completed by a newline.
    /// Incomplete trailing bytes remain buffered until more data or
    /// [`finish`](Self::finish)/[`finish_stream`](Self::finish_stream).
    pub fn push(&mut self, stream: Stream, chunk: &[u8]) -> Vec<FramedLine> {
        let mut out = Vec::new();
        match stream {
            Stream::Stdout => self.stdout.push_chunk(stream, chunk, &mut out),
            Stream::Stderr => self.stderr.push_chunk(stream, chunk, &mut out),
        }
        out
    }

    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn push_stdout(&mut self, chunk: &[u8]) -> Vec<FramedLine> {
        self.push(Stream::Stdout, chunk)
    }

    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn push_stderr(&mut self, chunk: &[u8]) -> Vec<FramedLine> {
        self.push(Stream::Stderr, chunk)
    }

    /// Flush a trailing unterminated line for one stream (EOF handling).
    pub fn finish_stream(&mut self, stream: Stream) -> Option<FramedLine> {
        match stream {
            Stream::Stdout => self.stdout.finish_stream(stream),
            Stream::Stderr => self.stderr.finish_stream(stream),
        }
    }

    /// Flush both streams at EOF, stdout first, then stderr.
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn finish(&mut self) -> Vec<FramedLine> {
        let mut out = Vec::new();
        if let Some(line) = self.finish_stream(Stream::Stdout) {
            out.push(line);
        }
        if let Some(line) = self.finish_stream(Stream::Stderr) {
            out.push(line);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(framer: &mut LineFramer, stream: Stream, bytes: &[u8]) -> Vec<FramedLine> {
        let mut lines = framer.push(stream, bytes);
        lines.extend(framer.finish());
        lines
    }

    #[test]
    fn lf_and_crlf_are_supported_across_chunks() {
        let mut framer = LineFramer::new();
        let mut lines = framer.push(Stream::Stdout, b"hello\nwor");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "hello");
        assert_eq!(lines[0].content_bytes, 5);
        lines.clear();
        lines.extend(framer.push(Stream::Stdout, b"ld\r"));
        assert!(lines.is_empty());
        lines.extend(framer.push(Stream::Stdout, b"\nlast"));
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "world");
        assert_eq!(lines[0].content_bytes, 5);
        lines.clear();
        lines.extend(framer.finish());
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "last");
        assert!(!lines[0].truncated);
        assert!(!lines[0].invalid_utf8);
        assert!(!lines[0].is_event);
    }

    #[test]
    fn multibyte_utf8_split_at_every_byte_is_reassembled() {
        let source = "中文😀é";
        let mut framer = LineFramer::new();
        let mut lines = Vec::new();
        for b in source.as_bytes() {
            lines.extend(framer.push(Stream::Stdout, std::slice::from_ref(b)));
        }
        lines.extend(framer.push(Stream::Stdout, b"\r\n"));
        lines.extend(framer.finish());
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, source);
        assert_eq!(lines[0].content_bytes, source.len());
        assert!(!lines[0].invalid_utf8);
    }

    #[test]
    fn split_crlf_yields_no_blank_line() {
        let mut framer = LineFramer::new();
        let mut lines = framer.push(Stream::Stdout, b"a\r");
        assert!(lines.is_empty());
        lines.extend(framer.push(Stream::Stdout, b"\nb\r\n\n"));
        lines.extend(framer.finish());
        assert_eq!(
            lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(),
            vec!["a", "b", ""]
        );
    }

    #[test]
    fn eof_without_newline_flushes_and_resets() {
        let mut framer = LineFramer::new();
        let lines = collect(&mut framer, Stream::Stdout, b"tail");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "tail");
        assert_eq!(lines[0].content_bytes, 4);
        assert!(framer.finish().is_empty());

        let mut framer = LineFramer::new();
        assert!(framer.finish().is_empty());
    }

    #[test]
    fn lone_cr_at_eof_is_content() {
        let mut framer = LineFramer::new();
        let lines = collect(&mut framer, Stream::Stdout, b"abc\r");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "abc\r");
        assert_eq!(lines[0].content_bytes, 4);
    }

    #[test]
    fn invalid_utf8_in_log_becomes_replacement_character_with_flag() {
        let mut framer = LineFramer::new();
        let lines = collect(&mut framer, Stream::Stdout, b"ok \xff bad \xe4\n");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "ok \u{FFFD} bad \u{FFFD}");
        assert!(lines[0].invalid_utf8);
        assert_eq!(lines[0].content_bytes, 10);
    }

    #[test]
    fn event_prefix_is_only_stdout_line_start_exact_space() {
        let valid = b"@@PM_EVENT {\"type\":\"status\",\"message\":\"x\"}\n";
        let cases: &[(&[u8], Stream, bool)] = &[
            (valid, Stream::Stdout, true),
            (b" @@PM_EVENT {}\n", Stream::Stdout, false),
            (b"\t@@PM_EVENT {}\n", Stream::Stdout, false),
            ("\u{FEFF}@@PM_EVENT {}\n".as_bytes(), Stream::Stdout, false),
            (b"@@PM_EVENT\t{}\n", Stream::Stdout, false),
            (b"@@PM_EVENT{}\n", Stream::Stdout, false),
            (b"@@PM_EVENTX {}\n", Stream::Stdout, false),
            (b"@@PM_event {}\n", Stream::Stdout, false),
            (b"log @@PM_EVENT {}\n", Stream::Stdout, false),
            (valid, Stream::Stderr, false),
        ];
        for (bytes, stream, expected) in cases {
            let mut framer = LineFramer::new();
            let lines = collect(&mut framer, *stream, bytes);
            assert_eq!(lines.len(), 1, "bytes={bytes:?}");
            assert_eq!(lines[0].is_event, *expected, "bytes={bytes:?}");
            assert_eq!(lines[0].stream, *stream);
        }
    }

    #[test]
    fn event_prefix_with_extra_space_is_still_a_candidate_for_parser() {
        let mut framer = LineFramer::new();
        let lines = collect(&mut framer, Stream::Stdout, b"@@PM_EVENT  {}\n");
        assert_eq!(lines.len(), 1);
        assert!(lines[0].is_event);
        assert_eq!(lines[0].text, "@@PM_EVENT  {}");
    }

    #[test]
    fn line_exactly_1_mib_is_not_truncated() {
        let mut raw = vec![b'a'; MAX_LINE_BYTES];
        raw.push(b'\n');
        let mut framer = LineFramer::new();
        let lines = collect(&mut framer, Stream::Stdout, &raw);
        assert_eq!(lines.len(), 1);
        assert!(!lines[0].truncated);
        assert_eq!(lines[0].content_bytes, MAX_LINE_BYTES);
        assert_eq!(lines[0].text.len(), MAX_LINE_BYTES);
        assert!(!lines[0].text.ends_with(TRUNCATION_MARKER));
    }

    #[test]
    fn line_over_1_mib_is_truncated_and_next_line_recovers() {
        let total = MAX_LINE_BYTES + 4096;
        let mut raw = vec![b'b'; total];
        raw.extend_from_slice(b"\r\nafter\n");
        let mut framer = LineFramer::new();
        let lines = collect(&mut framer, Stream::Stdout, &raw);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].truncated);
        assert_eq!(lines[0].content_bytes, total);
        assert!(lines[0].text.len() <= MAX_LINE_BYTES);
        assert!(lines[0].text.ends_with(TRUNCATION_MARKER));
        assert!(!lines[0].text.contains("after"));
        assert_eq!(lines[1].text, "after");
        assert!(!lines[1].truncated);
        assert_eq!(lines[1].content_bytes, 5);
    }

    #[test]
    fn truncated_line_at_eof_is_flushed_once_and_state_resets() {
        let mut framer = LineFramer::new();
        let raw = vec![b'c'; MAX_LINE_BYTES + 10];
        let mut lines = framer.push(Stream::Stdout, &raw);
        assert!(lines.is_empty());
        lines.extend(framer.finish());
        assert_eq!(lines.len(), 1);
        assert!(lines[0].truncated);
        assert_eq!(lines[0].content_bytes, MAX_LINE_BYTES + 10);
        assert!(lines[0].text.ends_with(TRUNCATION_MARKER));
        assert!(framer.finish().is_empty());

        let lines = collect(&mut framer, Stream::Stdout, b"next\n");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "next");
    }

    #[test]
    fn truncated_event_candidate_keeps_prefix_classification() {
        let mut raw = b"@@PM_EVENT ".to_vec();
        raw.resize(MAX_LINE_BYTES + 1, b'x');
        let mut framer = LineFramer::new();
        let lines = collect(&mut framer, Stream::Stdout, &raw);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].is_event);
        assert!(lines[0].truncated);
        assert!(lines[0].text.starts_with(EVENT_PREFIX));
    }

    #[test]
    fn truncation_does_not_split_a_multibyte_sequence() {
        let ascii_len = MAX_LINE_BYTES - TRUNCATION_MARKER.len() - 1;
        let mut raw = vec![b'a'; ascii_len];
        raw.extend_from_slice("中文".as_bytes());
        raw.extend_from_slice(&[b'z'; 64]);
        let mut framer = LineFramer::new();
        let lines = collect(&mut framer, Stream::Stdout, &raw);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].truncated);
        assert!(!lines[0].invalid_utf8);
        assert!(lines[0].text.ends_with(TRUNCATION_MARKER));
        assert!(!lines[0].text.contains('\u{FFFD}'));
        assert!(lines[0].text.is_char_boundary(lines[0].text.len()));
    }

    #[test]
    fn stdout_and_stderr_buffers_are_independent() {
        let mut framer = LineFramer::new();
        let mut out = framer.push(Stream::Stdout, b"out-");
        out.extend(framer.push(Stream::Stderr, b"err-"));
        assert!(out.is_empty());
        let mut finished = framer.push(Stream::Stderr, b"line\n");
        assert_eq!(finished.len(), 1);
        assert_eq!(finished[0].stream, Stream::Stderr);
        assert_eq!(finished[0].text, "err-line");
        finished.clear();
        finished.extend(framer.finish());
        assert_eq!(finished.len(), 1);
        assert_eq!(finished[0].stream, Stream::Stdout);
        assert_eq!(finished[0].text, "out-");
    }
}
