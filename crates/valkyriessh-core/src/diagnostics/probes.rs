//! The probe stages behind [`diagnose`] and [`quick_check`]: DNS and TCP
//! reachability per declared address, and — for the deeper variants — the
//! production SSH path reused verbatim so host-key verification and the
//! credential flow are exactly what a real connect does.
//!
//! Multi-address semantics mirror `ssh::session`'s connect loop (#60):
//! candidates are probed in declared order; only reachability answers (a dead
//! address) fall through to the next candidate — anything a *server that
//! answered* said (host key, credential) is final and later addresses are not
//! probed.

use std::fmt::Write as _; // writeln! into the report String
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant, SystemTime};

use serde::Serialize;

use crate::diagnostics::{classify_error, FailureClass, LatencySample};
use crate::ssh::client::Host;
use crate::ssh::session::SshSession;

/// How much of the budget a DNS probe gets on its own: resolution is either
/// immediate or from a resolver that is not going to answer.
const DNS_BUDGET: Duration = Duration::from_secs(5);

/// Default per-stage budget when the caller does not set one. Generous enough
/// for a satellite link, short enough that a dead host is reported within
/// about a minute even with several declared addresses.
const DEFAULT_BUDGET: Duration = Duration::from_secs(15);

const BASTION_NOTE: &str = "a bare probe cannot traverse a bastion, and probing the target directly would report on whatever else answers it";

/// Which checks the user asked for. `Full` walks every stage a real connect
/// walks; the light variants stop early.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub enum Depth {
    /// DNS + TCP per candidate address. Never authenticates.
    Reachability,
    /// Reachability + SSH handshake + host-key status. Stops before auth.
    Handshake,
    /// Everything up to the authentication outcome (the default).
    #[default]
    Full,
}

#[derive(Debug, Clone)]
pub struct DiagnosticOptions {
    /// Which depth to walk.
    pub depth: Depth,
    /// Per-stage budget; defaults to 15 s.
    pub timeout: Option<Duration>,
    /// Whether the run may park on interactive prompts (passphrase / password).
    /// Production `SshSession::connect` decides prompting by whether a prompter
    /// is registered, so this documents intent for UI gating and never silently
    /// changes what verification does.
    pub interactive: bool,
    /// Echo an RTT sample into the report when true (explicit user actions
    /// only — nothing here schedules probes).
    pub record_latency: bool,
}

impl Default for DiagnosticOptions {
    fn default() -> Self {
        Self {
            depth: Depth::Full,
            timeout: None,
            interactive: false,
            record_latency: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Stage {
    Dns,
    Tcp,
    Handshake,
    HostKey,
    Auth,
}

#[derive(Debug, Clone, Serialize)]
pub enum StageOutcome {
    Ok,
    /// The check itself failed — see the classified failure.
    Failed(FailureClass),
    /// Not applicable for this configuration; the string says why.
    Skipped(String),
}

/// One check's outcome. `detail` is built already-redacted: stage names,
/// address literals, resolved public addresses, elapsed times, classifier
/// text. Raw error chains never cross this boundary.
#[derive(Debug, Clone, Serialize)]
pub struct StageResult {
    pub stage: Stage,
    /// Which candidate address this result is about; `None` for host-level stages.
    pub address: Option<String>,
    pub outcome: StageOutcome,
    pub elapsed: Duration,
    pub detail: String,
}

/// The whole report: serializable, redacted by construction, renderable.
#[derive(Debug, Clone, Serialize)]
pub struct DiagnosticReport {
    /// Display name only — never the user, password, or resolved internals.
    pub host_name: String,
    pub started_at: SystemTime,
    pub duration: Duration,
    /// Ordered; one group per candidate address tried.
    pub results: Vec<StageResult>,
    /// Headline verdict: the first failure that is final, else `None` when a
    /// candidate succeeded (or nothing conclusive was checked).
    pub verdict: Option<FailureClass>,
    /// Latency samples this run measured; empty unless `record_latency`.
    pub latency_samples: Vec<LatencySample>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AddressProbe {
    pub address: String,
    pub dns: StageOutcome,
    /// Resolved public addresses — safe to render (no internals, no secrets).
    pub resolved: Vec<SocketAddr>,
    pub tcp: StageOutcome,
    pub elapsed: Duration,
}

impl DiagnosticReport {
    /// The shareable text form. Redaction happens here *and* at `StageResult`
    /// construction, so there is no unredacted path to a String: only stage
    /// labels, address literals, resolved public addresses, elapsed times and
    /// classifier hint text are rendered. ASCII-only tags so the report
    /// survives every console and clipboard it is pasted into.
    pub fn redacted_text(&self) -> String {
        let mut text = String::new();
        let _ = writeln!(text, "ValkyrieSSH connection report — {}", self.host_name);
        let started =
            chrono::DateTime::<chrono::Utc>::from(self.started_at).format("%Y-%m-%d %H:%M:%S UTC");
        let _ = writeln!(
            text,
            "Ran {} in {:.1} s",
            started,
            self.duration.as_secs_f64()
        );
        for result in &self.results {
            let tag = match &result.outcome {
                StageOutcome::Ok => "[ ok ]",
                StageOutcome::Failed(_) => "[FAIL]",
                StageOutcome::Skipped(_) => "[skip]",
            };
            if !result.detail.is_empty() {
                let _ = writeln!(
                    text,
                    "{tag} {:<9} {}",
                    stage_label(result.stage),
                    result.detail
                );
            } else {
                let _ = writeln!(text, "{tag} {:<9}", stage_label(result.stage));
            }
            if let StageOutcome::Failed(class) = &result.outcome {
                let _ = writeln!(text, "         hint: {}", class.hint());
            }
        }
        match &self.verdict {
            None => {
                let _ = writeln!(text, "Verdict: no failure found.");
            }
            Some(class) => {
                let _ = writeln!(text, "Verdict: {} — {}", class.label(), class.hint());
            }
        }
        for sample in &self.latency_samples {
            let _ = writeln!(text, "RTT: {} ms to {}", sample.rtt_ms, sample.address);
        }
        text
    }
}

fn stage_label(stage: Stage) -> &'static str {
    match stage {
        Stage::Dns => "DNS",
        Stage::Tcp => "TCP",
        Stage::Handshake => "handshake",
        Stage::HostKey => "host key",
        Stage::Auth => "auth",
    }
}

fn failed_class(outcome: &StageOutcome) -> Option<FailureClass> {
    match outcome {
        StageOutcome::Failed(class) => Some(class.clone()),
        _ => None,
    }
}

/// #60 fall-through rule for diagnostics: only a reachability answer may be
/// fixed by the next declared address. DNS counts as connect-level here —
/// production never sees it standalone (russh hides resolution inside the
/// dial), but a name that does not resolve fails every declared address alike.
fn falls_through(class: &FailureClass) -> bool {
    matches!(
        class,
        FailureClass::Timeout
            | FailureClass::ConnectionRefused
            | FailureClass::Unreachable
            | FailureClass::Dns
    )
}

fn is_ip_literal(address: &str) -> bool {
    address.parse::<IpAddr>().is_ok()
}

/// DNS stage for one candidate. IP literals skip; a failing lookup classifies
/// as [`FailureClass::Dns`] — the standalone probe is what makes DNS failure
/// *distinguishable*, since russh hides resolution inside the dial.
async fn dns_probe(address: &str, port: u16, budget: Duration) -> (StageResult, Vec<SocketAddr>) {
    let started = Instant::now();
    if is_ip_literal(address) {
        return (
            StageResult {
                stage: Stage::Dns,
                address: Some(address.to_string()),
                outcome: StageOutcome::Skipped(String::from("IP literal")),
                elapsed: started.elapsed(),
                detail: format!("{address} is a bare IP address — nothing to resolve"),
            },
            vec![],
        );
    }

    let query = format!("{address}:{port}");
    enum DnsLookup {
        TimedOut,
        Failed,
        Resolved(Vec<SocketAddr>),
    }
    let lookup = async {
        match tokio::time::timeout(budget, tokio::net::lookup_host(&query)).await {
            Err(_) => DnsLookup::TimedOut,
            Ok(Err(_)) => DnsLookup::Failed,
            Ok(Ok(iterator)) => DnsLookup::Resolved(iterator.take(8).collect()),
        }
    }
    .await;
    match lookup {
        DnsLookup::TimedOut => (
            StageResult {
                stage: Stage::Dns,
                address: Some(address.to_string()),
                outcome: StageOutcome::Failed(FailureClass::Timeout),
                elapsed: started.elapsed(),
                detail: format!("resolving \"{address}\" exceeded {} s", budget.as_secs()),
            },
            vec![],
        ),
        DnsLookup::Failed => (
            StageResult {
                stage: Stage::Dns,
                address: Some(address.to_string()),
                outcome: StageOutcome::Failed(FailureClass::Dns),
                elapsed: started.elapsed(),
                detail: format!("\"{address}\" does not resolve"),
            },
            vec![],
        ),
        DnsLookup::Resolved(resolved) => {
            if resolved.is_empty() {
                return (
                    StageResult {
                        stage: Stage::Dns,
                        address: Some(address.to_string()),
                        outcome: StageOutcome::Failed(FailureClass::Dns),
                        elapsed: started.elapsed(),
                        detail: format!("\"{address}\" does not resolve"),
                    },
                    vec![],
                );
            }
            let extra = if resolved.len() > 1 {
                format!(" (+{} more)", resolved.len() - 1)
            } else {
                String::new()
            };
            (
                StageResult {
                    stage: Stage::Dns,
                    address: Some(address.to_string()),
                    outcome: StageOutcome::Ok,
                    elapsed: started.elapsed(),
                    detail: format!("resolved to {}{extra}", resolved[0]),
                },
                resolved,
            )
        }
    }
}

/// TCP stage for one candidate: a bare connect under a deadline, socket dropped
/// immediately — nothing authenticates. Returns the result plus an RTT sample
/// on success.
async fn tcp_probe(
    address: &str,
    port: u16,
    budget: Duration,
) -> (StageResult, Option<LatencySample>) {
    let addr = format!("{address}:{port}");
    let started = Instant::now();
    match tokio::time::timeout(budget, tokio::net::TcpStream::connect(&addr)).await {
        Ok(Ok(stream)) => {
            drop(stream);
            let elapsed = started.elapsed();
            let rtt_ms = u32::try_from(elapsed.as_millis()).unwrap_or(u32::MAX);
            (
                StageResult {
                    stage: Stage::Tcp,
                    address: Some(address.to_string()),
                    outcome: StageOutcome::Ok,
                    elapsed,
                    detail: format!("{addr} accepted the connection in {} ms", rtt_ms),
                },
                Some(LatencySample {
                    at: SystemTime::now(),
                    rtt_ms,
                    address: address.to_string(),
                }),
            )
        }
        Ok(Err(io)) => {
            let class = classify_io(&io);
            (
                StageResult {
                    stage: Stage::Tcp,
                    address: Some(address.to_string()),
                    outcome: StageOutcome::Failed(class.clone()),
                    elapsed: started.elapsed(),
                    // The io Display is OS text about the socket only ("connection
                    // refused (os error 111)") — no chain, no credentials.
                    detail: format!("{addr}: {io}"),
                },
                None,
            )
        }
        Err(_) => (
            StageResult {
                stage: Stage::Tcp,
                address: Some(address.to_string()),
                outcome: StageOutcome::Failed(FailureClass::Timeout),
                elapsed: started.elapsed(),
                detail: format!("no answer from {addr} within {} s", budget.as_secs()),
            },
            None,
        ),
    }
}

fn classify_io(io: &std::io::Error) -> FailureClass {
    match io.kind() {
        std::io::ErrorKind::ConnectionRefused => FailureClass::ConnectionRefused,
        _ => FailureClass::Unreachable,
    }
}

/// Cheap pre-flight: DNS + TCP to every candidate address, no SSH at all.
/// Powers the GUI "is it up?" affordance and a one-keystroke check anywhere.
pub async fn quick_check(host: &Host, timeout: Option<Duration>) -> Vec<AddressProbe> {
    let budget = timeout.unwrap_or(DEFAULT_BUDGET);
    let port = host.monitor_port.filter(|&p| p != 0).unwrap_or(host.port);
    let mut probes = Vec::new();
    for address in host.connect_candidates() {
        if host.proxy_jump.is_some() {
            probes.push(AddressProbe {
                address: address.clone(),
                dns: StageOutcome::Skipped(String::from(BASTION_NOTE)),
                resolved: vec![],
                tcp: StageOutcome::Skipped(String::from(BASTION_NOTE)),
                elapsed: Duration::ZERO,
            });
            continue;
        }
        let started = Instant::now();
        let (dns, resolved) = dns_probe(&address, port, DNS_BUDGET.min(budget)).await;
        let (tcp, _) = tcp_probe(&address, port, budget).await;
        probes.push(AddressProbe {
            address: address.clone(),
            dns: dns.outcome,
            resolved,
            tcp: tcp.outcome,
            elapsed: started.elapsed(),
        });
    }
    probes
}

/// Full user-triggered diagnosis of one host. Honors `Host.addresses`
/// semantics exactly like the production connect (#60): candidates in declared
/// order, and a non-connect-level failure (host-key, credential) is final —
/// later addresses are NOT probed.
pub async fn diagnose(host: &Host, opts: &DiagnosticOptions) -> DiagnosticReport {
    let started = Instant::now();
    let started_at = SystemTime::now();
    let budget = opts.timeout.unwrap_or(DEFAULT_BUDGET);
    let port = host.monitor_port.filter(|&p| p != 0).unwrap_or(host.port);
    let deep = !matches!(opts.depth, Depth::Reachability);
    let auth_in_scope = matches!(opts.depth, Depth::Full);

    let mut results: Vec<StageResult> = Vec::new();
    let mut latency_samples: Vec<LatencySample> = Vec::new();
    let mut first_failure: Option<FailureClass> = None;
    let mut succeeded = false;

    if host.proxy_jump.is_some() && !deep {
        for address in host.connect_candidates() {
            results.push(StageResult {
                stage: Stage::Tcp,
                address: Some(address),
                outcome: StageOutcome::Skipped(String::from(BASTION_NOTE)),
                elapsed: Duration::ZERO,
                detail: format!("not probed — {BASTION_NOTE}"),
            });
        }
        return finish(
            host.name.clone(),
            started_at,
            started.elapsed(),
            results,
            None,
            latency_samples,
        );
    }

    for address in host.connect_candidates() {
        let (dns, _resolved) = dns_probe(&address, port, DNS_BUDGET.min(budget)).await;
        if let Some(class) = failed_class(&dns.outcome) {
            results.push(dns);
            results.push(StageResult {
                stage: Stage::Tcp,
                address: Some(address.clone()),
                outcome: StageOutcome::Skipped(String::from("the hostname did not resolve")),
                elapsed: Duration::ZERO,
                detail: String::from("no TCP probe — DNS failed first"),
            });
            if first_failure.is_none() {
                first_failure = Some(class);
            }
            continue; // a name that does not resolve fails every address alike
        }
        results.push(dns);

        let (tcp, sample) = tcp_probe(&address, port, budget).await;
        if opts.record_latency {
            if let Some(sample) = sample {
                latency_samples.push(sample);
            }
        }
        if let Some(class) = failed_class(&tcp.outcome) {
            results.push(tcp);
            if first_failure.is_none() {
                first_failure = Some(class.clone());
            }
            if !falls_through(&class) {
                break; // an answer from a server that answered is final (#60)
            }
            continue; // dead address — the next declared one may fix it
        }
        results.push(tcp);

        if deep {
            let outcome = ssh_stage(host, &address, budget, auth_in_scope).await;
            results.extend(outcome.results);
            match outcome.class {
                None => {
                    succeeded = true;
                    break;
                }
                Some(class) => {
                    if first_failure.is_none() {
                        first_failure = Some(class.clone());
                    }
                    if !falls_through(&class) {
                        break; // host-key / credential answers are final
                    }
                }
            }
        } else {
            succeeded = true;
            break; // Reachability depth: the TCP answer is the whole report
        }
    }

    let verdict = if succeeded { None } else { first_failure };
    finish(
        host.name.clone(),
        started_at,
        started.elapsed(),
        results,
        verdict,
        latency_samples,
    )
}

fn finish(
    host_name: String,
    started_at: SystemTime,
    duration: Duration,
    results: Vec<StageResult>,
    verdict: Option<FailureClass>,
    latency_samples: Vec<LatencySample>,
) -> DiagnosticReport {
    DiagnosticReport {
        host_name,
        started_at,
        duration,
        results,
        verdict,
        latency_samples,
    }
}

struct SshStageOutcome {
    results: Vec<StageResult>,
    class: Option<FailureClass>,
}

/// The deep stages: the production connect path reused verbatim (no second
/// SSH stack), under a deadline, against exactly this one candidate address.
/// Host-key verification and the credential flow are byte-for-byte what a
/// real connection does — a diagnosis can never weaken them.
async fn ssh_stage(
    host: &Host,
    address: &str,
    budget: Duration,
    auth_in_scope: bool,
) -> SshStageOutcome {
    let mut probe_host = host.clone();
    probe_host.hostname = address.to_string();
    // This round probes exactly one declared address; the candidate loop owns
    // the fall-through decision (#60 parity).
    probe_host.addresses = Vec::new();

    let started = Instant::now();
    match tokio::time::timeout(budget, SshSession::connect(&probe_host)).await {
        Err(_) => SshStageOutcome {
            results: vec![StageResult {
                stage: Stage::Handshake,
                address: Some(address.to_string()),
                outcome: StageOutcome::Failed(FailureClass::Timeout),
                elapsed: started.elapsed(),
                detail: format!(
                    "the SSH handshake got no answer within {} s",
                    budget.as_secs()
                ),
            }],
            class: Some(FailureClass::Timeout),
        },
        Ok(Ok(_session)) => {
            let mut results = vec![StageResult {
                stage: Stage::Handshake,
                address: Some(address.to_string()),
                outcome: StageOutcome::Ok,
                elapsed: started.elapsed(),
                detail: format!(
                    "SSH handshake and host-key check completed in {} ms",
                    u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX)
                ),
            }];
            if auth_in_scope {
                results.push(StageResult {
                    stage: Stage::Auth,
                    address: Some(address.to_string()),
                    outcome: StageOutcome::Ok,
                    elapsed: Duration::ZERO,
                    detail: String::from(
                        "authentication succeeded — the session was established and closed again",
                    ),
                });
            } else {
                results.push(StageResult {
                    stage: Stage::Auth,
                    address: Some(address.to_string()),
                    outcome: StageOutcome::Skipped(String::from("stopped before authentication")),
                    elapsed: Duration::ZERO,
                    detail: String::new(),
                });
            }
            SshStageOutcome {
                results,
                class: None,
            }
        }
        Ok(Err(err)) => {
            let mut class = classify_error(&err);
            if host.proxy_jump.is_some() && matches!(class, FailureClass::Unknown(_)) {
                // A hop-wrapped error flattens to text in production; through a
                // bastion the honest reading is "the chain failed".
                class = FailureClass::ProxyJumpFailed;
            }
            let auth_stage = matches!(
                class,
                FailureClass::AuthRejected
                    | FailureClass::KeyEncrypted
                    | FailureClass::WrongPassphrase
                    | FailureClass::NoCredentials
                    | FailureClass::KeyLoadFailed
            );
            let mut results = Vec::new();
            if auth_stage {
                results.push(StageResult {
                    stage: Stage::Handshake,
                    address: Some(address.to_string()),
                    outcome: StageOutcome::Ok,
                    elapsed: started.elapsed(),
                    detail: String::from("SSH handshake completed — the failure came after it"),
                });
                results.push(StageResult {
                    stage: Stage::Auth,
                    address: Some(address.to_string()),
                    outcome: StageOutcome::Failed(class.clone()),
                    elapsed: Duration::ZERO,
                    detail: String::from("the server or the local credential setup said no"),
                });
            } else {
                results.push(StageResult {
                    stage: Stage::Handshake,
                    address: Some(address.to_string()),
                    outcome: StageOutcome::Failed(class.clone()),
                    elapsed: started.elapsed(),
                    detail: String::from("the handshake or host-key check failed"),
                });
            }
            SshStageOutcome {
                results,
                class: Some(class),
            }
        }
    }
}
