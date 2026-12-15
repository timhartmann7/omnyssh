//! OSC 52 clipboard-write support (#58).
//!
//! Remote terminal applications (tmux, vim/neovim, CLI AI agents such as
//! Claude Code or Codex) copy text by emitting an OSC 52 escape sequence on
//! the PTY stream: `ESC ] 52 ; <selection> ; <base64>` terminated by BEL or
//! ST (`ESC \`). [`Osc52Scanner`] is a stateful incremental parser over that
//! byte stream — robust across chunk boundaries — so no regex ever sees a
//! whole buffer. The GUI front end parses the same sequences itself inside
//! xterm.js; this module serves the TUI path, which writes through the
//! platform's copy tool ([`write_clipboard_text`]).

use anyhow::{bail, Context, Result};
use std::process::Command;
// `Stdio` is only referenced by the unix copy-tool runner (gated off Windows).
#[cfg(not(target_os = "windows"))]
use std::process::Stdio;

/// Largest encoded (base64) payload accepted for one sequence. Mirrors the
/// GUI front end's 1 MiB cap: a runaway remote stream can never accumulate
/// unbounded memory.
const MAX_PAYLOAD: usize = 1024 * 1024;

// ---------------------------------------------------------------------------
// Scanner
// ---------------------------------------------------------------------------

/// Where the scanner is inside the byte stream.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Ordinary output: only `ESC` matters here.
    #[default]
    Ground,
    /// An `ESC` was seen; `]` turns it into an OSC sequence.
    Esc,
    /// Inside an OSC payload, accumulating until BEL or ST.
    Osc,
    /// The `ESC` of a possible ST (`ESC \`) terminator inside the payload.
    OscSt,
}

/// Incremental OSC 52 scanner. Feed every chunk of terminal output exactly
/// once, in order; [`Osc52Scanner::feed`] returns the decoded clipboard text
/// of each complete OSC 52 *write* it saw in that chunk. Sequences may be cut
/// at any byte — the state machine carries the remainder across calls.
#[derive(Debug, Default)]
pub struct Osc52Scanner {
    state: State,
    /// Payload bytes after `ESC ]`, up to [`MAX_PAYLOAD`].
    payload: Vec<u8>,
    /// The payload outgrew [`MAX_PAYLOAD`]; the sequence is being drained and
    /// discarded so memory stays bounded.
    overflow: bool,
}

impl Osc52Scanner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds one chunk of terminal output, returning the text of every
    /// completed OSC 52 clipboard write found in it (usually empty).
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        for &byte in chunk {
            match self.state {
                State::Ground => {
                    if byte == 0x1b {
                        self.state = State::Esc;
                    }
                }
                State::Esc => {
                    // Only `ESC ]` opens an OSC sequence; any other escape
                    // (CSI, DCS, …) is somebody else's business and is dropped.
                    if byte == b']' {
                        self.state = State::Osc;
                        self.payload.clear();
                        self.overflow = false;
                    } else {
                        self.state = State::Ground;
                    }
                }
                State::Osc => {
                    if self.overflow {
                        // Draining an oversized sequence: find its end and drop it.
                        match byte {
                            0x07 | 0x1b => self.state = State::Ground,
                            _ => {}
                        }
                        continue;
                    }
                    match byte {
                        0x07 => {
                            // BEL terminator.
                            emit_write(&self.payload, &mut out);
                            self.reset();
                        }
                        0x1b => self.state = State::OscSt,
                        _ => {
                            self.payload.push(byte);
                            if self.payload.len() > MAX_PAYLOAD {
                                self.overflow = true;
                                self.payload.clear();
                            }
                        }
                    }
                }
                State::OscSt => {
                    if byte == b'\\' {
                        // ST terminator.
                        emit_write(&self.payload, &mut out);
                    }
                    // Anything else is a malformed terminator: resync at the
                    // next ESC rather than guess.
                    self.reset();
                }
            }
        }
        out
    }

    fn reset(&mut self) {
        self.state = State::Ground;
        self.payload.clear();
        self.overflow = false;
    }
}

/// Interprets one complete OSC payload: keeps only `52;<targets>;<data>`
/// writes (empty payloads and `?` read queries are ignored, and targets that
/// do not name the clipboard — primary-only `p`, selection-only `s` — are
/// skipped; v1 maps every clipboard-naming target to the system clipboard).
fn emit_write(payload: &[u8], out: &mut Vec<String>) {
    let Some(rest) = payload.strip_prefix(b"52;") else {
        return;
    };
    // `split_once` on byte slices is still an unstable API — split by hand.
    let Some(sep) = rest.iter().position(|&b| b == b';') else {
        return;
    };
    let (targets, data) = (&rest[..sep], &rest[sep + 1..]);
    // Empty data clears the clipboard in some emulators — nothing to copy.
    // A leading `?` is a read query: never answer one (clipboard exfiltration).
    if data.is_empty() || data.starts_with(b"?") {
        return;
    }
    // No targets means the default clipboard; otherwise the target string
    // must name `c` (clipboards have no separate primary selection here).
    if !targets.is_empty() && !targets.contains(&b'c') {
        return;
    }
    let Some(bytes) = decode_base64(data) else {
        return;
    };
    out.push(String::from_utf8_lossy(&bytes).into_owned());
}

// ---------------------------------------------------------------------------
// Base64 decoding (no new dependency — std has no decoder)
// ---------------------------------------------------------------------------

fn sextet(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Decodes standard base64, skipping ASCII whitespace (some emitters wrap long
/// payloads with newlines) and accepting padded or unpadded input. Malformed
/// input — bad characters, a stray `=`, an impossible remainder — yields
/// `None` rather than partial garbage.
pub(crate) fn decode_base64(input: &[u8]) -> Option<Vec<u8>> {
    let cleaned: Vec<u8> = input
        .iter()
        .copied()
        .filter(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        .collect();

    // `=` is only ever trailing padding, and never in the final partial group.
    if let Some(pos) = cleaned.iter().position(|&b| b == b'=') {
        if !cleaned[pos..].iter().all(|&b| b == b'=') || cleaned.len() - pos > 2 {
            return None;
        }
        if !cleaned.len().is_multiple_of(4) {
            return None;
        }
    }

    let mut out: Vec<u8> = Vec::with_capacity(cleaned.len().div_ceil(4) * 3);
    for group in cleaned.chunks(4) {
        let mut vals = [0u8; 4];
        let mut count = 0usize;
        let mut seen_pad = false;
        for &byte in group {
            if byte == b'=' {
                seen_pad = true;
                continue;
            }
            if seen_pad {
                // A data character after padding is malformed.
                return None;
            }
            vals[count] = sextet(byte)?;
            count += 1;
        }
        if !(2..=4).contains(&count) {
            // One lone character carries no byte; zero means an all-padding group.
            return None;
        }
        let bits = (u32::from(vals[0]) << 18)
            | (u32::from(vals[1]) << 12)
            | (u32::from(vals[2]) << 6)
            | u32::from(vals[3]);
        out.push(((bits >> 16) & 0xff) as u8);
        if count >= 3 {
            out.push(((bits >> 8) & 0xff) as u8);
        }
        if count == 4 {
            out.push((bits & 0xff) as u8);
        }
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// TUI clipboard write — the platform's own copy tool, no new dependencies
// ---------------------------------------------------------------------------

// Each tool constant is only referenced from the clipboard-tool table for its
// own platform, so every one is gated to that platform (no dead code elsewhere).
#[cfg(target_os = "linux")]
const XCLIP: (&str, &[&str]) = ("xclip", &["-selection", "clipboard"]);
#[cfg(target_os = "linux")]
const XSEL: (&str, &[&str]) = ("xsel", &["--clipboard", "--input"]);
#[cfg(target_os = "linux")]
const WL_COPY: (&str, &[&str]) = ("wl-copy", &[]);
#[cfg(target_os = "macos")]
const PBCOPY: (&str, &[&str]) = ("pbcopy", &[]);

/// Whether the session looks like Wayland (so `wl-copy` is tried first).
#[cfg(target_os = "linux")]
fn prefers_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var("XDG_SESSION_TYPE").ok().as_deref() == Some("wayland")
}

/// The copy tools to try, in order, for the current platform. Pure apart from
/// the environment read, so ordering is unit-testable.
// Windows never reaches this table — `write_clipboard_text` takes its own
// branch there — so gating it off keeps `-D warnings` quiet (CI, windows).
#[cfg(not(target_os = "windows"))]
fn clipboard_tools() -> Vec<(&'static str, &'static [&'static str])> {
    #[cfg(target_os = "macos")]
    {
        vec![PBCOPY]
    }
    #[cfg(target_os = "linux")]
    {
        if prefers_wayland() {
            vec![WL_COPY, XCLIP, XSEL]
        } else {
            vec![XCLIP, XSEL, WL_COPY]
        }
    }
    // Windows and the rest go through [`write_clipboard_text`] directly.
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Vec::new()
    }
}

/// Pipes `text` into one copy tool. Both xclip and wl-copy daemonize after
/// reading stdin, so the wait returns promptly; a missing tool surfaces as an
/// `NotFound` spawn error and the caller tries the next candidate.
#[cfg(not(target_os = "windows"))]
fn run_tool(tool: (&'static str, &'static [&'static str]), text: &str) -> Result<()> {
    let mut child = Command::new(tool.0)
        .args(tool.1)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("spawn {}", tool.0))?;
    {
        use std::io::Write;
        let stdin = child
            .stdin
            .as_mut()
            .context("open stdin of the copy tool")?;
        stdin
            .write_all(text.as_bytes())
            .with_context(|| format!("write to {} stdin", tool.0))?;
    }
    let status = child
        .wait()
        .with_context(|| format!("wait for {}", tool.0))?;
    if !status.success() {
        bail!("{} exited with {status}", tool.0);
    }
    Ok(())
}

/// Windows has no single copy tool that preserves UTF-8 through stdin, so the
/// text rides a temp file into PowerShell's `Set-Clipboard`.
#[cfg(target_os = "windows")]
fn windows_copy(text: &str) -> Result<()> {
    let path = std::env::temp_dir().join(format!("valkyriessh-osc52-{}.txt", std::process::id()));
    std::fs::write(&path, text).context("write temporary clipboard file")?;
    // Single quotes double up inside a PowerShell single-quoted string.
    let quoted = path.display().to_string().replace('\'', "''");
    let script = format!("Get-Content -LiteralPath '{quoted}' -Encoding UTF8 | Set-Clipboard");
    let result = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .status();
    let _ = std::fs::remove_file(&path);
    let status = result.context("spawn powershell")?;
    if !status.success() {
        bail!("powershell Set-Clipboard exited with {status}");
    }
    Ok(())
}

/// Writes `text` to the local system clipboard (issue #58). The TUI has no
/// GUI toolkit, so the platform's own copy tool is tried in order —
/// `pbcopy` on macOS; `wl-copy`/`xclip`/`xsel` on Linux (Wayland preferred
/// when the session says so); PowerShell `Set-Clipboard` on Windows. Returns
/// an error once every candidate failed, which the caller reports but never
/// lets tear a session down.
pub fn write_clipboard_text(text: &str) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        windows_copy(text)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let tools = clipboard_tools();
        if tools.is_empty() {
            bail!("no clipboard copy tool available on this platform");
        }
        let mut errors = Vec::new();
        for tool in tools {
            match run_tool(tool, text) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    tracing::debug!("clipboard tool {} failed: {e:#}", tool.0);
                    errors.push(format!("{}: {e}", tool.0));
                }
            }
        }
        bail!("all clipboard tools failed ({} tried)", errors.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(chunks: &[&[u8]]) -> Vec<String> {
        let mut scanner = Osc52Scanner::new();
        chunks
            .iter()
            .flat_map(|chunk| scanner.feed(chunk))
            .collect()
    }

    #[test]
    fn a_full_sequence_in_one_chunk_is_decoded() {
        let mut scanner = Osc52Scanner::new();
        let got = scanner.feed(b"before \x1b]52;c;aGVsbG8=\x07 after");
        assert_eq!(got, vec![String::from("hello")]);
    }

    #[test]
    fn a_sequence_split_across_chunks_still_completes() {
        // Every possible cut point of the sequence must work.
        let seq: &[u8] = b"\x1b]52;c;aGVsbG8=\x07";
        for cut in 1..seq.len() {
            let got = texts(&[&seq[..cut], &seq[cut..]]);
            assert_eq!(got, vec![String::from("hello")], "cut at byte {cut}");
        }
        // Also one byte per chunk.
        let by_byte: Vec<&[u8]> = seq.chunks(1).collect();
        assert_eq!(texts(&by_byte), vec![String::from("hello")]);
    }

    #[test]
    fn the_st_terminator_works_too() {
        assert_eq!(
            texts(&[b"\x1b]52;c;aGVsbG8=\x1b\\"]),
            vec![String::from("hello")]
        );
    }

    #[test]
    fn multibyte_text_survives_round_trip() {
        // "pä" in UTF-8 (cMOk).
        let got = texts(&[b"\x1b]52;c;cMOk\x07"]);
        assert_eq!(got, vec![String::from("pä")]);
    }

    #[test]
    fn primary_and_selection_only_writes_are_ignored() {
        assert!(texts(&[b"\x1b]52;p;aGVsbG8=\x07"]).is_empty());
        assert!(texts(&[b"\x1b]52;s;aGVsbG8=\x07"]).is_empty());
        // Empty targets mean the default clipboard; `cp`/`pc` name it too.
        assert_eq!(
            texts(&[b"\x1b]52;;aGVsbG8=\x07"]),
            vec![String::from("hello")]
        );
        assert_eq!(
            texts(&[b"\x1b]52;pc;aGVsbG8=\x07"]),
            vec![String::from("hello")]
        );
    }

    #[test]
    fn empty_payloads_and_read_queries_are_ignored() {
        // Clear-clipboard request and the `?` read query: never answered.
        assert!(texts(&[b"\x1b]52;c;\x07"]).is_empty());
        assert!(texts(&[b"\x1b]52;c;?\x07"]).is_empty());
        assert!(texts(&[b"\x1b]52;c?aGVsbG8=\x07"]).is_empty());
    }

    #[test]
    fn non_52_osc_sequences_are_ignored() {
        // Window title, hyperlinks, and a color change pass through untouched.
        let noise = b"\x1b]0;some title\x07plain \x1b]8;;http://x\x1b\\text\x1b]4;1;#f00\x07";
        assert!(texts(&[noise]).is_empty());
        // CSI sequences (arrows, cursor moves) never open an OSC.
        assert!(texts(&[b"\x1b[?2004h\x1b[A\x1b[1;5D"]).is_empty());
    }

    #[test]
    fn malformed_base64_is_dropped_not_fatal() {
        // Invalid characters and a stray `=` yield nothing, and the scanner
        // keeps working for the sequence after it.
        let got = texts(&[b"\x1b]52;c;!!!!\x07ok \x1b]52;c;aGVsbG8=\x07"]);
        assert_eq!(got, vec![String::from("hello")]);
        assert!(texts(&[b"\x1b]52;c;aGVs==b=\x07"]).is_empty());
    }

    #[test]
    fn wrapped_base64_ignores_whitespace() {
        assert_eq!(
            texts(&[b"\x1b]52;c;aGVs\r\nbG8=\x07"]),
            vec![String::from("hello")]
        );
    }

    #[test]
    fn an_oversized_sequence_is_dropped_and_the_stream_resyncs() {
        let big = vec![b'A'; MAX_PAYLOAD + 16];
        let mut seq = b"\x1b]52;c;".to_vec();
        seq.extend_from_slice(&big);
        seq.push(0x07);
        // Feed in chunks so the overflow path runs mid-sequence.
        let got = texts(&seq.chunks(4096).collect::<Vec<_>>());
        assert!(got.is_empty(), "the oversized write is discarded");
        // A normal sequence right after still works.
        assert_eq!(
            texts(&[b"\x1b]52;c;aGVsbG8=\x07"]),
            vec![String::from("hello")]
        );
    }

    #[test]
    fn several_writes_in_one_chunk_all_fire() {
        let got = texts(&[b"\x1b]52;c;aGVsbG8=\x07mid\x1b]52;c;d29ybGQ=\x07"]);
        assert_eq!(got, vec![String::from("hello"), String::from("world")]);
    }

    #[test]
    fn a_truncated_sequence_at_end_of_stream_yields_nothing() {
        assert!(texts(&[b"\x1b]52;c;aGVsbG8"]).is_empty());
    }

    // --- base64 decoder ----------------------------------------------------

    #[test]
    fn decodes_padded_unpadded_and_wrapped_input() {
        assert_eq!(decode_base64(b"aGVsbG8=").unwrap(), b"hello");
        assert_eq!(decode_base64(b"aGVsbG8").unwrap(), b"hello"); // 7 chars, unpadded
        assert_eq!(decode_base64(b"YWJj").unwrap(), b"abc");
        assert_eq!(decode_base64(b"YWJjZA==").unwrap(), b"abcd");
        assert!(decode_base64(b"YWJjZA%").is_none()); // '%' is not in the alphabet
        assert_eq!(decode_base64(b"aGVsbG8=\n").unwrap(), b"hello");
    }

    #[test]
    fn decodes_known_vectors() {
        assert_eq!(decode_base64(b"AA==").unwrap(), b"\x00");
        assert_eq!(decode_base64(b"/w==").unwrap(), b"\xff");
        assert_eq!(decode_base64(b"+/8=").unwrap(), b"\xfb\xff");
    }

    #[test]
    fn rejects_malformed_input() {
        assert!(decode_base64(b"A").is_none()); // lone character remainder
        assert!(decode_base64(b"=ABC").is_none()); // leading padding
        assert!(decode_base64(b"A=B=").is_none()); // data after padding
        assert!(decode_base64(b"====").is_none()); // all-padding group
        assert!(decode_base64(b"a*b!c").is_none()); // invalid characters
    }

    // --- tool ordering ------------------------------------------------------

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn clipboard_tool_ordering_is_platform_sane() {
        let tools = clipboard_tools();
        #[cfg(target_os = "macos")]
        assert_eq!(tools, vec![PBCOPY]);
        #[cfg(target_os = "linux")]
        {
            if prefers_wayland() {
                assert_eq!(tools[0].0, "wl-copy");
            } else {
                assert_eq!(tools[0].0, "xclip");
            }
            assert!(tools.iter().any(|t| t.0 == "xsel"));
        }
    }
}
