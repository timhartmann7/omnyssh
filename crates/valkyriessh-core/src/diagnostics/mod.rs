//! User-triggered, local-only connection health checks and actionable SSH
//! diagnostics (issue #105).
//!
//! Every entry point here answers one question a non-expert can act on: *why
//! is this host slow or unreachable?* The stages are typed (DNS, TCP,
//! handshake, auth), every failure maps to a [`FailureClass`] with a one-line
//! remediation hint, and the shareable report form is redacted by
//! construction: it renders only stage names, address literals, resolved
//! public addresses, elapsed times, and classifier-constructed hint text —
//! never a raw error chain, a username, a password, key contents, or vault
//! material.
//!
//! Nothing in this module ever runs on a timer: probing happens only inside a
//! call to [`diagnose`] or [`quick_check`], which callers trigger from an
//! explicit user action. The production connect path (`ssh::session`) is
//! reused verbatim for the deep stages — host-key verification and the
//! credential flow are byte-for-byte what a real connection does, so a
//! diagnosis can never weaken or bypass them.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::SystemTime;

use serde::Serialize;

mod probes;

pub use probes::{
    diagnose, quick_check, AddressProbe, Depth, DiagnosticOptions, DiagnosticReport, Stage,
    StageOutcome, StageResult,
};

/// A latency sample from one successful probe. [`LatencyHistory`] keeps them
/// per host; the report also echoes what a single run measured.
#[derive(Debug, Clone, Serialize)]
pub struct LatencySample {
    pub at: SystemTime,
    pub rtt_ms: u32,
    /// The address literal the sample was measured against. Never a resolved
    /// address, never anything derived from credentials.
    pub address: String,
}

/// Every way a connection can fail that issue #105 enumerates, each with a
/// remediation hint ([`FailureClass::hint`]). The mapping from real error
/// values lives in [`classify_error`]; the variants exist so frontends can
/// render icons and hints without matching on message text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureClass {
    /// The hostname does not resolve.
    Dns,
    /// Nothing is listening on the port (TCP refused).
    ConnectionRefused,
    /// No route to the host / host unreachable / not connected.
    Unreachable,
    /// The connect or handshake deadline passed with no answer.
    Timeout,
    /// The server's key was never confirmed — verification must happen
    /// deliberately, once, out of band. Never auto-trusted here.
    UnknownHostKey,
    /// `known_hosts` disagrees with the server's key (possible interception).
    HostKeyMismatch,
    /// The identity file could not be loaded: bad path, unreadable, or an
    /// unsupported key format (#167/#104).
    KeyLoadFailed,
    /// A key needs a passphrase that is not cached.
    KeyEncrypted,
    /// The typed passphrase did not open the key.
    WrongPassphrase,
    /// Nothing offered could log in (no password saved, no accepted key).
    NoCredentials,
    /// The server refused every offered credential.
    AuthRejected,
    /// A bastion hop failed; diagnose the jump host itself first.
    ProxyJumpFailed,
    /// Classified-by-fallback. The payload is always classifier-constructed
    /// safe text (a constant), never a raw error chain — that invariant is
    /// what keeps the report redacted by construction.
    Unknown(String),
}

impl FailureClass {
    /// One-line, actionable remediation. Pure; unit-tested as a table.
    pub fn hint(&self) -> &'static str {
        match self {
            Self::Dns => "The hostname does not resolve — check the spelling and DNS, or connect by IP address.",
            Self::ConnectionRefused => "Nothing is listening on that port — check the SSH port and that sshd is running on the host.",
            Self::Unreachable => "The host cannot be reached — check the network route, firewall, and whether the machine is up.",
            Self::Timeout => "No answer in time — the host may be down, filtered by a firewall, or reachable only through a bastion.",
            Self::UnknownHostKey => "This server's key was never confirmed — connect once normally and verify the fingerprint deliberately; it will not be auto-accepted.",
            Self::HostKeyMismatch => "known_hosts disagrees with this server's key — verify the fingerprint out of band before connecting again. This can mean interception; do not just overwrite known_hosts.",
            Self::KeyLoadFailed => "The identity file could not be loaded — fix its path, permissions, or key format (the message above names the file).",
            Self::KeyEncrypted => "The SSH key needs its passphrase — unlock it in the app (or with ssh-add) and try again.",
            Self::WrongPassphrase => "That passphrase does not open the key — retype it, or use a different key.",
            Self::NoCredentials => "No usable credential reached the server — save a password for this host or add an identity file its owner accepts.",
            Self::AuthRejected => "The server refused every offered credential — check username, key, and password on the server side (allowed users, authorized_keys).",
            Self::ProxyJumpFailed => "A bastion hop failed — run the diagnosis against the jump host itself first.",
            Self::Unknown(_) => "Unclassified failure — copy the report and compare it with `ssh -v <host>` output from a terminal.",
        }
    }

    /// Short stable name for headlines ("timeout", "host key mismatch", …).
    pub fn label(&self) -> &'static str {
        match self {
            Self::Dns => "DNS failure",
            Self::ConnectionRefused => "connection refused",
            Self::Unreachable => "host unreachable",
            Self::Timeout => "timeout",
            Self::UnknownHostKey => "unconfirmed host key",
            Self::HostKeyMismatch => "host key mismatch",
            Self::KeyLoadFailed => "identity file could not be loaded",
            Self::KeyEncrypted => "key needs a passphrase",
            Self::WrongPassphrase => "wrong passphrase",
            Self::NoCredentials => "no credentials",
            Self::AuthRejected => "authentication rejected",
            Self::ProxyJumpFailed => "bastion hop failed",
            Self::Unknown(_) => "unclassified failure",
        }
    }
}

/// Classify one connection error into a [`FailureClass`].
///
/// Mirrors the reachability semantics of `ssh::session::is_connect_level` (#60)
/// exactly — typed credential and key causes veto reachability classification,
/// socket failures arrive either bare or through russh's transparent `IO`
/// wrapper — and adds what production never sees on its own: the standalone
/// DNS failure class, the #104 `KeyLoadFailed`, and algorithm-negotiation
/// mismatches. The fallback payload is always classifier-constructed safe
/// text; the raw chain is read but never carried into the result (redaction
/// by construction, see [`FailureClass::Unknown`]).
pub fn classify_error(err: &anyhow::Error) -> FailureClass {
    use crate::ssh::identity::IdentityError;
    use crate::ssh::session::{
        ConnectTimeout, KeyLoadFailed, NoPassword, PassphraseRequired, Refused,
    };

    // Pass 1: typed answers from the credential and key layers. A server that
    // *answered* is never a reachability problem (#60 invariant), so these win
    // even when something socket-shaped also sits in the chain.
    for cause in err.chain() {
        if cause.is::<KeyLoadFailed>() {
            return FailureClass::KeyLoadFailed;
        }
        if cause.is::<PassphraseRequired>() {
            return FailureClass::KeyEncrypted;
        }
        if cause.is::<NoPassword>() {
            return FailureClass::NoCredentials;
        }
        if let Some(refusal) = cause.downcast_ref::<Refused>() {
            return classify_refusal(&refusal.to_string());
        }
        match cause.downcast_ref::<IdentityError>() {
            Some(IdentityError::Encrypted(_)) => return FailureClass::KeyEncrypted,
            Some(IdentityError::WrongPassphrase) => return FailureClass::WrongPassphrase,
            Some(IdentityError::Load { .. }) => return FailureClass::KeyLoadFailed,
            _ => {}
        }
    }

    // Pass 2: reachability — the connect deadline and the socket-error kinds,
    // bare or through russh's `IO` wrapper (its inner error is not always a
    // chain source of its own).
    for cause in err.chain() {
        if cause.is::<ConnectTimeout>() {
            return FailureClass::Timeout;
        }
        match cause.downcast_ref::<russh::Error>() {
            Some(russh::Error::ConnectionTimeout) => return FailureClass::Timeout,
            Some(russh::Error::IO(io)) => {
                if let Some(class) = classify_io_kind(io) {
                    return class;
                }
            }
            _ => {}
        }
        if let Some(class) = cause
            .downcast_ref::<std::io::Error>()
            .and_then(classify_io_kind)
        {
            return class;
        }
    }

    // Pass 3: fallback. The flattened text is *read* but only classifier-
    // constructed constants leave this function — a raw cause must never ride
    // along into an exported report.
    let text = format!("{:#}", err).to_ascii_lowercase();
    if text.contains("algorithm") {
        return FailureClass::Unknown(String::from("no SSH algorithm in common"));
    }
    FailureClass::Unknown(String::from("unclassified failure"))
}

/// Which [`FailureClass`] a raw socket error kind means, or `None` for kinds
/// that say nothing about reachability. The kind set matches the #60 connect
/// loop's fall-through rule exactly.
fn classify_io_kind(io: &std::io::Error) -> Option<FailureClass> {
    match io.kind() {
        std::io::ErrorKind::ConnectionRefused => Some(FailureClass::ConnectionRefused),
        std::io::ErrorKind::HostUnreachable | std::io::ErrorKind::NotConnected => {
            Some(FailureClass::Unreachable)
        }
        std::io::ErrorKind::TimedOut => Some(FailureClass::Timeout),
        _ => None,
    }
}

/// A [`Refused`] carries one flattened message from several construction
/// sites (credential refusal, unknown/changed host key, no usable method).
/// Keyword mapping over those known shapes; the default reads as a credential
/// refusal because being refused far enough to produce that error means the
/// network path worked.
fn classify_refusal(text: &str) -> FailureClass {
    let t = text.to_ascii_lowercase();
    if t.contains("no login method")
        || t.contains("authentication failed")
        || t.contains("verification code")
    {
        return FailureClass::AuthRejected;
    }
    if t.contains("mismatch")
        || t.contains("does not match")
        || t.contains("no longer match")
        || t.contains("key changed")
    {
        return FailureClass::HostKeyMismatch;
    }
    if t.contains("unknown") && t.contains("host key") {
        return FailureClass::UnknownHostKey;
    }
    FailureClass::AuthRejected
}

// ---------------------------------------------------------------------------
// Latency history — bounded, in-memory, opt-in (#105 "optional")
// ---------------------------------------------------------------------------

/// Bounded in-memory latency history: a per-host ring buffer of [`LatencySample`]s.
///
/// Process-local and capped at [`LATENCY_CAP`]; records enter only from an
/// explicit user action (this module never schedules probes itself). The
/// stored form carries host name + RTT + the declared address literal — never
/// resolved addresses, users, or secrets. Persistence is a separate opt-in
/// config decision and does not exist yet.
pub struct LatencyHistory;

const LATENCY_CAP: usize = 64;

static HISTORY: Mutex<Option<HashMap<String, VecDeque<LatencySample>>>> = Mutex::new(None);

impl LatencyHistory {
    pub fn record(host_id: &str, sample: LatencySample) {
        let mut guard = HISTORY
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let map = guard.get_or_insert_with(HashMap::new);
        let entry = map.entry(host_id.to_string()).or_default();
        entry.push_back(sample);
        while entry.len() > LATENCY_CAP {
            entry.pop_front();
        }
    }

    pub fn samples(host_id: &str) -> Vec<LatencySample> {
        let guard = HISTORY
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match guard.as_ref().and_then(|map| map.get(host_id)) {
            Some(queue) => queue.iter().cloned().collect(),
            None => Vec::new(),
        }
    }

    /// Median RTT over the recorded samples, in ms. `None` when nothing is
    /// recorded; for an even count the lower of the two middle values wins.
    pub fn median_rtt_ms(host_id: &str) -> Option<u32> {
        let mut rtts: Vec<u32> = Self::samples(host_id)
            .into_iter()
            .map(|sample| sample.rtt_ms)
            .collect();
        if rtts.is_empty() {
            return None;
        }
        rtts.sort_unstable();
        Some(rtts[(rtts.len() - 1) / 2])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_classes() -> Vec<FailureClass> {
        vec![
            FailureClass::Dns,
            FailureClass::ConnectionRefused,
            FailureClass::Unreachable,
            FailureClass::Timeout,
            FailureClass::UnknownHostKey,
            FailureClass::HostKeyMismatch,
            FailureClass::KeyLoadFailed,
            FailureClass::KeyEncrypted,
            FailureClass::WrongPassphrase,
            FailureClass::NoCredentials,
            FailureClass::AuthRejected,
            FailureClass::ProxyJumpFailed,
            FailureClass::Unknown(String::from("unclassified failure")),
        ]
    }

    #[test]
    fn every_class_has_a_nonempty_distinct_hint() {
        let hints: Vec<&str> = all_classes().iter().map(|c| c.hint()).collect();
        assert_eq!(hints.len(), all_classes().len());
        for hint in &hints {
            assert!(!hint.trim().is_empty());
        }
        let mut sorted = hints.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), hints.len(), "hints must be pairwise distinct");
    }

    #[test]
    fn typed_key_and_credential_causes_map_directly() {
        use crate::ssh::identity::IdentityError;
        use crate::ssh::session::{KeyLoadFailed, NoPassword, PassphraseRequired};

        let load = anyhow::Error::from(KeyLoadFailed::new(
            "/nonexistent/id_ed25519",
            &anyhow::anyhow!("bad magic bytes"),
        ));
        assert_eq!(classify_error(&load), FailureClass::KeyLoadFailed);

        let locked =
            anyhow::Error::from(PassphraseRequired::new(String::from("/keys/locked"), "web"));
        assert_eq!(classify_error(&locked), FailureClass::KeyEncrypted);

        let missing = anyhow::Error::from(NoPassword::new("web", "srv"));
        assert_eq!(classify_error(&missing), FailureClass::NoCredentials);

        let wrong = anyhow::Error::from(IdentityError::WrongPassphrase);
        assert_eq!(classify_error(&wrong), FailureClass::WrongPassphrase);

        let encrypted = anyhow::Error::from(IdentityError::Encrypted(String::from("/keys/x")));
        assert_eq!(classify_error(&encrypted), FailureClass::KeyEncrypted);

        let identity_load = anyhow::Error::from(IdentityError::Load {
            path: String::from("/keys/x"),
            source: anyhow::anyhow!("unreadable"),
        });
        assert_eq!(classify_error(&identity_load), FailureClass::KeyLoadFailed);
    }

    #[test]
    fn refusals_map_by_their_known_shapes() {
        use crate::ssh::session::Refused;
        let refused = |msg: &str| anyhow::Error::from(Refused(String::from(msg)));

        assert_eq!(
            classify_error(&refused("SSH authentication failed for web")),
            FailureClass::AuthRejected
        );
        assert_eq!(
            classify_error(&refused(
                "the server offers no login method OmnySSH supports"
            )),
            FailureClass::AuthRejected
        );
        assert_eq!(
            classify_error(&refused("server key mismatch")),
            FailureClass::HostKeyMismatch
        );
        assert_eq!(
            classify_error(&refused(
                "SSH login to web stopped: the host key changed between connections"
            )),
            FailureClass::HostKeyMismatch
        );
        assert_eq!(
            classify_error(&refused("the host key is unknown and was not confirmed")),
            FailureClass::UnknownHostKey
        );
    }

    #[test]
    fn reachability_errors_map_even_through_russh_wrappers() {
        use crate::ssh::session::{ConnectTimeout, Refused};

        let deadline = anyhow::Error::from(ConnectTimeout);
        assert_eq!(classify_error(&deadline), FailureClass::Timeout);

        let wrapped =
            anyhow::Error::new(russh::Error::ConnectionTimeout).context("SSH connection failed");
        assert_eq!(classify_error(&wrapped), FailureClass::Timeout);

        // Socket failures arrive through russh's transparent IO wrapper.
        for (kind, expected) in [
            (
                std::io::ErrorKind::ConnectionRefused,
                FailureClass::ConnectionRefused,
            ),
            (
                std::io::ErrorKind::HostUnreachable,
                FailureClass::Unreachable,
            ),
            (std::io::ErrorKind::NotConnected, FailureClass::Unreachable),
            (std::io::ErrorKind::TimedOut, FailureClass::Timeout),
        ] {
            let through_russh =
                anyhow::Error::new(russh::Error::IO(std::io::Error::new(kind, "x")))
                    .context("SSH connection failed");
            assert_eq!(classify_error(&through_russh), expected);
            let bare = anyhow::Error::from(std::io::Error::new(kind, "x")).context("dial failed");
            assert_eq!(classify_error(&bare), expected);
        }

        // #60 invariant: a credential cause vetoes reachability even when a
        // socket-shaped error also sits in the chain.
        let mixed = anyhow::Error::from(Refused(String::from("SSH authentication failed for web")))
            .context(std::io::Error::new(
                std::io::ErrorKind::ConnectionRefused,
                "x",
            ));
        assert_eq!(classify_error(&mixed), FailureClass::AuthRejected);
    }

    #[test]
    fn the_fallback_never_carries_raw_text() {
        // Redaction by construction: whatever the raw chain says, the Unknown
        // payload is classifier-constructed.
        let secret = anyhow::anyhow!("token=hunter2-secret marker user=secretuser")
            .context("SSH connection failed");
        match classify_error(&secret) {
            FailureClass::Unknown(payload) => {
                assert!(!payload.contains("hunter2"));
                assert!(!payload.contains("secretuser"));
            }
            other => panic!("expected Unknown, got {other:?}"),
        }

        let algo = anyhow::anyhow!("no SSH algorithm in common (theirs: secret-server-detail)");
        assert!(matches!(classify_error(&algo), FailureClass::Unknown(_)));
    }

    #[test]
    fn latency_history_is_bounded_and_medianed() {
        let id = "test-host-latency";
        for i in 0..70u32 {
            LatencyHistory::record(
                id,
                LatencySample {
                    at: SystemTime::now(),
                    rtt_ms: i,
                    address: String::from("127.0.0.1"),
                },
            );
        }
        let samples = LatencyHistory::samples(id);
        assert_eq!(samples.len(), LATENCY_CAP, "the ring buffer caps at 64");
        assert_eq!(
            samples.first().map(|s| s.rtt_ms),
            Some(70 - LATENCY_CAP as u32)
        );

        let median_id = "test-host-median";
        for rtt in [300u32, 100, 200] {
            LatencyHistory::record(
                median_id,
                LatencySample {
                    at: SystemTime::now(),
                    rtt_ms: rtt,
                    address: String::from("127.0.0.1"),
                },
            );
        }
        assert_eq!(LatencyHistory::median_rtt_ms(median_id), Some(200));
        assert_eq!(
            LatencyHistory::median_rtt_ms("test-host-never-recorded"),
            None
        );
    }

    #[tokio::test]
    async fn an_unresolvable_name_fails_the_dns_stage() {
        use crate::ssh::client::Host;
        // RFC 6761: .invalid can never resolve, offline-deterministic.
        let host = Host {
            name: String::from("dead"),
            hostname: String::from("nonexistent.invalid"),
            ..Default::default()
        };
        let probes =
            super::probes::quick_check(&host, Some(std::time::Duration::from_secs(5))).await;
        assert_eq!(probes.len(), 1);
        assert!(matches!(
            probes[0].dns,
            StageOutcome::Failed(FailureClass::Dns)
        ));
    }

    #[tokio::test]
    async fn a_closed_port_reports_connection_refused() {
        use crate::ssh::client::Host;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener); // the accept-then-refuse window is what we probe
        let host = Host {
            name: String::from("refused"),
            hostname: String::from("127.0.0.1"),
            port,
            ..Default::default()
        };
        let probes = super::probes::quick_check(&host, None).await;
        assert_eq!(probes.len(), 1);
        assert!(matches!(probes[0].dns, StageOutcome::Skipped(_))); // IP literal
        assert!(matches!(
            probes[0].tcp,
            StageOutcome::Failed(FailureClass::ConnectionRefused)
        ));
    }
}
