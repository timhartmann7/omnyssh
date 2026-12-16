//! Sudo password auto-fill (issue #59, phase 2) — anchored prompt detection
//! and one-shot, masked credential injection.
//!
//! Design: `docs/design/sudo-autofill.md`. The feature answers a remote `sudo`
//! challenge in a terminal tab with the host's stored login credential so the
//! user does not retype it. Everything here is inert unless **both** opt-ins
//! are on — the per-host `Host::sudo_autofill` flag *and* the global
//! `[security] sudo_autofill_enabled` master switch (design doc §"Security
//! requirements for any phase that fills": either missing → no fill, ever).
//!
//! Security invariants implemented here:
//!
//! - **Anchored detection, never substring.** Only a curated pattern set is
//!   recognized, matched case-sensitively against a *whole line* that starts
//!   (after optional whitespace) with `[sudo]` and ends with the colon — text
//!   after the prompt on the same line suppresses the match. A MOTD or banner
//!   merely *mentioning* `[sudo] password for …` mid-line cannot trigger a
//!   fill, bounding threat 1 (prompt spoofing / credential exfiltration).
//! - **One fill per prompt instance.** [`PromptDetector`] fires at most once
//!   per detected prompt until a line terminator resets it; [`FillGate`] adds
//!   a rate limit and a hard per-session cap, so a wrong credential surfaces
//!   manually instead of looping into an account lockout (threat 5).
//! - **Vault-first, secrets never persisted or logged.** The credential is read
//!   through [`SecretStore::lookup`] at fill time only; it is never written to
//!   `hosts.toml`, config, events, or logs. Log lines carry metadata (host
//!   alias, event kind) — never the challenge text or the password (threat 3).
//! - **Single choke point / masked.** [`SudoAutofill::on_output`] is the only
//!   path that can produce fill bytes; the caller writes them straight to the
//!   SSH channel — not through `Ctrl::Input`, the VT parser, the raw-output
//!   tap, or any event — so the value reaches no capture surface. `sudo` reads
//!   its prompt with echo disabled, so nothing is echoed anywhere either.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::config::vault::SecretStore;

/// Hard cap on auto-fills per terminal session (design doc: "cap retries",
/// "no auto-retry loop"). Bounds the worst case of a spoofed or looping prompt
/// to three credential disclosures even if detection misfires.
pub(crate) const MAX_FILLS_PER_SESSION: usize = 3;

/// Minimum interval between two fills in one session. A wrong-credential retry
/// reprints the prompt within a second and is suppressed here (the user retries
/// manually); a genuine later `sudo` invocation, minutes apart, still fills.
pub(crate) const MIN_FILL_INTERVAL: Duration = Duration::from_secs(10);

/// Bound on the unterminated line tail kept for matching. A stream that never
/// emits a newline cannot grow the scan window without bound; beyond this many
/// bytes only the newest tail is examined, so an ancient prompt pushed out of
/// the window is not filled (conservative direction: no fill).
const MAX_TAIL_BYTES: usize = 512;

/// Whether sudo auto-fill may be armed for a session. All three inputs are
/// required — per-host flag, global master switch, and an actual secret store.
/// Pure, so the gating decision is unit-testable without a connection.
pub(crate) fn armed(host_sudo_autofill: bool, master_enabled: bool, vault_present: bool) -> bool {
    host_sudo_autofill && master_enabled && vault_present
}

// ---------------------------------------------------------------------------
// Anchored line matching
// ---------------------------------------------------------------------------

/// Whether `line` is — and is *only* — a sudo password challenge, matched
/// case-sensitively against the curated pattern set from the design doc:
///
/// - `[sudo] password for <user>:`
/// - `[sudo] password:`
/// - `[sudo] password from <host>:` (strongest signal — names the remote host)
///
/// The line must start with the bracket tag (after optional whitespace) and
/// end with the colon (after optional trailing whitespace). Anything else on
/// the line — including a trailing "please wait" — suppresses the match, so a
/// spoofing banner cannot ride the pattern. `su`, GPG passphrase and SSH
/// keyboard-interactive prompts never carry the `[sudo]` tag and cannot match.
pub(crate) fn is_sudo_prompt_line(line: &str) -> bool {
    let Some(rest) = line.trim_start().strip_prefix("[sudo]") else {
        return false;
    };
    let Some(rest) = rest.trim_start().strip_prefix("password") else {
        return false;
    };
    let rest = rest.trim_start();
    if let Some(after) = rest.strip_prefix(':') {
        return after.trim().is_empty();
    }
    // "for <user>:" or "from <host>:" — one token, then the colon at end of line.
    for keyword in ["for", "from"] {
        let Some(after_kw) = rest.strip_prefix(keyword) else {
            continue;
        };
        let after_kw = after_kw.trim_start();
        let Some(colon) = after_kw.find(':') else {
            continue;
        };
        let token = &after_kw[..colon];
        let valid_token = !token.is_empty()
            && token
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
        if valid_token && after_kw[colon + 1..].trim().is_empty() {
            return true;
        }
    }
    false
}

/// Strips terminal escape sequences (CSI, OSC/HT with BEL or ST terminators,
/// and two-byte escapes) so matching sees only printable output. Best-effort
/// by design: a malformed sequence degrades to *no match*, never a fill.
fn strip_ansi(bytes: &[u8]) -> Vec<u8> {
    const STATE_NORMAL: u8 = 0;
    const STATE_ESC: u8 = 1;
    const STATE_CSI: u8 = 2;
    const STATE_OSC: u8 = 3;

    let mut out = Vec::with_capacity(bytes.len());
    let mut state = STATE_NORMAL;
    for (i, &byte) in bytes.iter().enumerate() {
        match state {
            STATE_NORMAL => {
                if byte == 0x1b {
                    state = STATE_ESC;
                } else {
                    out.push(byte);
                }
            }
            STATE_ESC => match byte {
                b'[' => state = STATE_CSI,
                b']' => state = STATE_OSC,
                _ => state = STATE_NORMAL, // two-byte escape: drop both, keep rest.
            },
            // CSI: parameter (0x30..=0x3f) + intermediate (0x20..=0x2f) bytes,
            // ended by a final byte in 0x40..=0x7e. Anything else re-syncs as text.
            STATE_CSI => {
                if (0x40..=0x7e).contains(&byte) {
                    state = STATE_NORMAL;
                } else if !(0x20..=0x3f).contains(&byte) && byte != 0x1b {
                    // Not a CSI continuation: re-process this byte as normal text.
                    state = STATE_NORMAL;
                    if byte == 0x1b {
                        state = STATE_ESC;
                    } else {
                        out.push(byte);
                    }
                }
            }
            // OSC: terminated by BEL or ST (ESC \). A stray ESC ends the sequence.
            STATE_OSC => match byte {
                0x07 => state = STATE_NORMAL,
                0x1b if bytes.get(i + 1) == Some(&b'\\') => state = STATE_NORMAL,
                0x1b => {
                    state = STATE_ESC;
                }
                _ => {} // payload dropped.
            },
            _ => state = STATE_NORMAL,
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Detection state machine
// ---------------------------------------------------------------------------

/// Splits a raw PTY stream into lines (on `\n` and lone `\r`, the way a terminal
/// treats carriage returns) and reports anchored sudo challenges. The
/// unterminated tail is re-examined on every feed because `sudo` prints its
/// prompt *without* a trailing newline and then waits.
///
/// Exactly-once semantics: a fired tail does not fire again until a line
/// terminator resets it, so one challenge produces at most one detection even
/// if further output keeps arriving under it. The detector never returns,
/// stores, or logs the prompt text — only a count.
#[derive(Default)]
pub(crate) struct PromptDetector {
    /// Bytes of the current unterminated line (bounded by [`MAX_TAIL_BYTES`]).
    tail: Vec<u8>,
    /// Whether the current tail already produced a detection this instance.
    tail_fired: bool,
}

impl PromptDetector {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Feeds one raw output chunk; returns how many sudo challenges it
    /// contains (0 in the overwhelmingly common case).
    pub(crate) fn feed(&mut self, chunk: &[u8]) -> usize {
        let mut found = 0;
        for &byte in chunk {
            if byte == b'\n' || byte == b'\r' {
                // Line complete: test it, then start a fresh tail. A line that
                // already fired while sitting unterminated in the tail must not
                // fire again when its terminator arrives — that is the same
                // prompt instance (e.g. sudo's retry reprint ends the first
                // prompt with CR/LF). One fill per prompt instance holds.
                if !self.tail_fired {
                    found += self.check_complete_line();
                } else {
                    self.tail.clear();
                }
                self.tail_fired = false;
                continue;
            }
            self.tail.push(byte);
            if self.tail.len() > MAX_TAIL_BYTES {
                let drop = self.tail.len() - MAX_TAIL_BYTES;
                self.tail.drain(..drop);
            }
        }
        // The prompt may be sitting unterminated at the tail right now.
        if !self.tail_fired && self.check_tail() {
            self.tail_fired = true;
            found += 1;
        }
        found
    }

    /// Tests the completed line held in `tail` and clears it.
    fn check_complete_line(&mut self) -> usize {
        let cleaned = strip_ansi(&std::mem::take(&mut self.tail));
        usize::from(is_sudo_prompt_line(&String::from_utf8_lossy(&cleaned)))
    }

    /// Tests the current unterminated tail without consuming it.
    fn check_tail(&self) -> bool {
        let cleaned = strip_ansi(&self.tail);
        is_sudo_prompt_line(&String::from_utf8_lossy(&cleaned))
    }
}

// ---------------------------------------------------------------------------
// Rate limiting / one-shot accounting
// ---------------------------------------------------------------------------

/// Per-session fill budget: a hard cap plus a minimum interval, so a wrong or
/// spoofed credential cannot be submitted in a loop. Time is supplied by the
#[derive(Default)]
pub(crate) struct FillGate {
    fills: usize,
    last: Option<Instant>,
}

impl FillGate {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Whether another fill may proceed at `now`; records the attempt when it
    /// does. Refuses past [`MAX_FILLS_PER_SESSION`] or within
    /// [`MIN_FILL_INTERVAL`] of the previous fill.
    pub(crate) fn allow(&mut self, now: Instant) -> bool {
        if self.fills >= MAX_FILLS_PER_SESSION {
            return false;
        }
        if let Some(last) = self.last {
            if now.saturating_duration_since(last) < MIN_FILL_INTERVAL {
                return false;
            }
        }
        self.fills += 1;
        self.last = Some(now);
        true
    }
}

// ---------------------------------------------------------------------------
// Session state — the single choke point
// ---------------------------------------------------------------------------

/// Per-session sudo auto-fill state: detector, gate, and the vault handle.
/// Holds no secret at rest — [`Self::on_output`] looks the credential up,
/// hands back the write payload, and drops it.
pub(crate) struct SudoAutofill {
    detector: PromptDetector,
    gate: FillGate,
    vault: Arc<dyn SecretStore>,
    /// Host *alias* only — used for the vault lookup and metadata-only logs.
    host_name: String,
}

impl SudoAutofill {
    pub(crate) fn new(vault: Arc<dyn SecretStore>, host_name: String) -> Self {
        Self {
            detector: PromptDetector::new(),
            gate: FillGate::new(),
            vault,
            host_name,
        }
    }

    /// The choke point (design doc §"Security requirements"). Feed one raw
    /// output chunk; when an anchored challenge is detected **and** the gate
    /// allows it **and** the vault holds a credential for this host, returns
    /// the exact bytes to write to the channel (credential + Enter). The caller
    /// must send them straight to the SSH channel — never through the input
    /// path, parser, taps or events — so the value reaches no capture surface.
    ///
    /// Logs metadata only: host alias and event kind, never the challenge text
    /// or the password. A locked vault, a missing entry, or an exhausted gate
    /// all resolve to `None` — no fill, ever, on any doubt.
    pub(crate) fn on_output(&mut self, chunk: &[u8]) -> Option<Vec<u8>> {
        if self.detector.feed(chunk) == 0 {
            return None;
        }
        tracing::debug!(
            host = %self.host_name,
            "sudo autofill: anchored sudo prompt detected"
        );
        let secret = match self.vault.lookup(&self.host_name) {
            Ok(Some(secret)) if !secret.is_empty() => secret,
            Ok(_) => {
                tracing::debug!(
                    host = %self.host_name,
                    "sudo autofill: no stored credential for host; prompt left to the user"
                );
                return None;
            }
            Err(e) => {
                // VaultError's Display never carries a secret (locked/corrupt/IO).
                tracing::warn!(host = %self.host_name, error = %e, "sudo autofill: vault lookup failed; no fill");
                return None;
            }
        };
        if !self.gate.allow(Instant::now()) {
            tracing::debug!(
                host = %self.host_name,
                "sudo autofill: fill suppressed by one-shot/rate limit; retry manually"
            );
            return None;
        }
        let mut payload = secret.into_bytes();
        // sudo reads the challenge with echo disabled; the Enter completes it.
        payload.push(b'\r');
        Some(payload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::vault::{MemoryStore, SecretStore, VaultError};

    // --- anchored line matching -------------------------------------------

    #[test]
    fn the_curated_pattern_set_matches_real_sudo_prompts() {
        assert!(is_sudo_prompt_line("[sudo] password for alice:"));
        assert!(is_sudo_prompt_line("[sudo] password:"));
        assert!(is_sudo_prompt_line("[sudo] password from web01:"));
        assert!(is_sudo_prompt_line(
            "[sudo] password from build-01.example.com:"
        ));
        // Leading/trailing whitespace and a CR before the tag are ordinary.
        assert!(is_sudo_prompt_line("  [sudo] password for alice:  "));
        assert!(is_sudo_prompt_line("\r[sudo] password for alice:"));
    }

    #[test]
    fn near_misses_never_match() {
        // Spoof shapes from the threat model: a banner merely mentioning it.
        assert!(!is_sudo_prompt_line(
            "banner: [sudo] password for root: hello"
        ));
        assert!(!is_sudo_prompt_line(
            "MOTD [sudo] password for root: enter to continue"
        ));
        // Text after the colon suppresses the match (line must END with prompt).
        assert!(!is_sudo_prompt_line(
            "[sudo] password for alice: please wait"
        ));
        // Missing colon, wrong case, missing tag.
        assert!(!is_sudo_prompt_line("[sudo] password for alice"));
        assert!(!is_sudo_prompt_line("[SUDO] PASSWORD FOR ROOT:"));
        assert!(!is_sudo_prompt_line("sudo password for root:"));
        // Other secret-consuming prompts must not match (threat 2).
        assert!(!is_sudo_prompt_line("alice@host's password:"));
        assert!(!is_sudo_prompt_line("gpg: card passphrase:"));
        assert!(!is_sudo_prompt_line("Password:"));
        // Degenerate token shapes.
        assert!(!is_sudo_prompt_line("[sudo] password for :"));
        assert!(!is_sudo_prompt_line("[sudo] password for alice bob:"));
    }

    #[test]
    fn ansi_wrapping_does_not_hide_a_prompt() {
        let line = strip_ansi(b"\x1b[1;32m[sudo] password for root:\x1b[0m ");
        assert!(is_sudo_prompt_line(&String::from_utf8_lossy(&line)));
    }

    // --- detector state machine -------------------------------------------

    fn count(det: &mut PromptDetector, chunks: &[&[u8]]) -> usize {
        chunks.iter().map(|c| det.feed(c)).sum()
    }

    #[test]
    fn a_complete_prompt_line_is_detected_once() {
        let mut det = PromptDetector::new();
        assert_eq!(
            count(&mut det, &[b"hello\r\n[sudo] password for alice:\r\n"]),
            1
        );
    }

    #[test]
    fn a_prompt_split_across_chunks_fires_exactly_once() {
        let mut det = PromptDetector::new();
        assert_eq!(det.feed(b"\r\n[sudo] pass"), 0);
        assert_eq!(det.feed(b"word for ali"), 0);
        assert_eq!(det.feed(b"ce:"), 1, "completing the prompt fires once");
        // Trailing bytes under the same prompt must not refire it.
        assert_eq!(det.feed(b" "), 0);
    }

    #[test]
    fn an_unterminated_prompt_fires_once_and_stays_quiet() {
        // sudo prints the prompt with no trailing newline and waits; further
        // bytes under it must not produce a second detection of the same prompt.
        let mut det = PromptDetector::new();
        assert_eq!(det.feed(b"\r\n[sudo] password for root:"), 1);
        assert_eq!(det.feed(b""), 0, "an empty re-feed does not refire");
        assert_eq!(det.feed(b" "), 0, "trailing whitespace does not refire");
    }

    #[test]
    fn a_lone_cr_delimits_like_a_terminal() {
        let mut det = PromptDetector::new();
        // Progress-style output ending in CR, then the prompt.
        assert_eq!(
            count(&mut det, &[b"downloading\r[sudo] password for root:"]),
            1
        );
    }

    #[test]
    fn a_retry_after_a_newline_is_a_new_detection() {
        let mut det = PromptDetector::new();
        assert_eq!(det.feed(b"[sudo] password for root:"), 1);
        // "Sorry, try again." then the prompt again: terminator resets, new fire.
        assert_eq!(
            count(
                &mut det,
                &[b"\r\nSorry, try again.\r\n[sudo] password for root:"]
            ),
            1
        );
    }

    #[test]
    fn a_malformed_escape_degrades_to_no_fill() {
        let mut det = PromptDetector::new();
        // Unterminated OSC swallowing the prompt: conservative = no match.
        assert_eq!(det.feed(b"\x1b]0;evil [sudo] password for root:"), 0);
    }

    #[test]
    fn the_unterminated_tail_is_bounded() {
        let mut det = PromptDetector::new();
        det.feed(&[b'x'; 4 * MAX_TAIL_BYTES]);
        assert!(
            det.tail.len() <= MAX_TAIL_BYTES,
            "scan window must stay bounded"
        );
        // A prompt evicted from the window is not filled (conservative).
        let mut other = PromptDetector::new();
        let mut stream = b"[sudo] password for root:".to_vec();
        stream.extend(vec![b'y'; MAX_TAIL_BYTES + 1]);
        // One feed: the prompt is evicted from the bounded window before the
        // tail test, so it must not fire.
        assert_eq!(other.feed(&stream), 0);
    }

    #[test]
    fn ordinary_output_never_fires() {
        let mut det = PromptDetector::new();
        let busy: Vec<&[u8]> = vec![
            b"Last login: Mon Feb 3 10:00 on ttys001\r\n",
            b"user@host:~$ sudo -l\r\n",
            b"[sudo] asks you to type your password (not really)\r\n",
        ];
        assert_eq!(count(&mut det, &busy), 0);
    }

    // --- fill gate ----------------------------------------------------------

    #[test]
    fn the_gate_allows_the_first_fill_then_rate_limits() {
        let mut gate = FillGate::new();
        let t0 = Instant::now();
        assert!(gate.allow(t0));
        assert!(
            !gate.allow(t0 + Duration::from_secs(1)),
            "immediate retry blocked"
        );
        assert!(!gate.allow(t0 + MIN_FILL_INTERVAL - Duration::from_secs(1)));
        assert!(
            gate.allow(t0 + MIN_FILL_INTERVAL),
            "after the interval, allowed"
        );
    }

    #[test]
    fn the_gate_caps_total_fills_per_session() {
        let mut gate = FillGate::new();
        let t0 = Instant::now();
        for i in 0..MAX_FILLS_PER_SESSION {
            assert!(gate.allow(t0 + Duration::from_secs(u64::try_from(i).unwrap() * 60)));
        }
        // Cap reached: even a minute later, nothing more.
        assert!(!gate.allow(t0 + Duration::from_secs(10 * 60)));
    }

    // --- choke point ---------------------------------------------------------

    struct LockedStore;
    impl SecretStore for LockedStore {
        fn lookup(&self, _host: &str) -> Result<Option<String>, VaultError> {
            Err(VaultError::Locked)
        }
        fn store(&mut self, _host: &str, _secret: &str) -> Result<(), VaultError> {
            Err(VaultError::Locked)
        }
        fn remove(&mut self, _host: &str) -> Result<bool, VaultError> {
            Err(VaultError::Locked)
        }
        fn enumerate(&self) -> Result<Vec<String>, VaultError> {
            Err(VaultError::Locked)
        }
    }

    #[test]
    fn the_choke_point_returns_credential_plus_enter_only_when_all_gates_pass() {
        // No credential stored → no payload, prompt stays with the user.
        let empty: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
        let mut fill = SudoAutofill::new(empty, "box".to_string());
        assert!(fill.on_output(b"\r\n[sudo] password for alice:").is_none());

        // With a stored credential the payload is exactly password + Enter.
        let mut store = MemoryStore::new();
        store.store("box", "hunter2").unwrap();
        let vault: Arc<dyn SecretStore> = Arc::new(store);
        let mut fill = SudoAutofill::new(Arc::clone(&vault), "box".to_string());
        let payload = fill.on_output(b"\r\n[sudo] password for alice:");
        assert_eq!(payload, Some(b"hunter2\r".to_vec()));

        // Same prompt instance re-fed → suppressed by the one-shot semantics.
        assert!(fill.on_output(b" ").is_none());
    }

    #[test]
    fn a_locked_vault_never_fills() {
        let locked: Arc<dyn SecretStore> = Arc::new(LockedStore);
        let mut fill = SudoAutofill::new(locked, "box".to_string());
        assert!(fill.on_output(b"\r\n[sudo] password for alice:").is_none());
    }

    #[test]
    fn an_empty_stored_secret_never_fills() {
        let mut store = MemoryStore::new();
        store.store("box", "").unwrap();
        let vault: Arc<dyn SecretStore> = Arc::new(store);
        let mut fill = SudoAutofill::new(vault, "box".to_string());
        assert!(fill.on_output(b"\r\n[sudo] password for alice:").is_none());
    }

    #[test]
    fn the_rate_limit_suppresses_a_retry_loop() {
        let mut store = MemoryStore::new();
        store.store("box", "hunter2").unwrap();
        let vault: Arc<dyn SecretStore> = Arc::new(store);
        let mut fill = SudoAutofill::new(vault, "box".to_string());
        assert!(fill.on_output(b"\r\n[sudo] password for alice:").is_some());
        // Wrong password → sudo reprints within seconds: suppressed.
        assert!(fill
            .on_output(b"\r\nSorry, try again.\r\n[sudo] password for alice:")
            .is_none());
    }

    #[test]
    fn the_gating_truth_table_requires_every_opt_in() {
        assert!(armed(true, true, true));
        assert!(!armed(false, true, true), "per-host flag off");
        assert!(!armed(true, false, true), "master switch off");
        assert!(!armed(true, true, false), "no vault wired");
    }
}
