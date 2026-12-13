//! Explicit user confirmation for unknown SSH host keys (issue 3).
//!
//! Instead of silently accepting and recording unknown host keys (TOFU), every
//! SSH handshake pauses before authentication when a host is not in
//! `known_hosts` and asks the active frontend to confirm the host, key
//! algorithm, and SHA-256 fingerprint.
//!
//! - **Trust & Save**: persists the key in `~/.ssh/known_hosts` and proceeds.
//! - **Trust Once**: allows the key for this process session only (in memory).
//! - **Reject / No prompter / Timeout**: fails closed and aborts the handshake.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use thiserror::Error;
use tokio::sync::{mpsc, oneshot};

use crate::event::CoreEvent;

/// How long an unknown-host-key prompt waits for a user decision before failing closed.
pub(crate) const PROMPT_TIMEOUT: Duration = Duration::from_secs(300);

/// User decision for an unknown SSH host key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKeyDecision {
    /// Trust this key and save it permanently to `~/.ssh/known_hosts`.
    TrustAndSave,
    /// Trust this key for the current process session without writing `known_hosts`.
    TrustOnce,
    /// Refuse the key and abort the connection.
    Reject,
}

/// Why an unknown host key was not trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RejectReason {
    /// The user explicitly rejected or cancelled the prompt.
    UserRejected,
    /// No interactive frontend registered a host-key prompter (fails closed).
    NoPrompter,
    /// The prompt timed out without a user response.
    TimedOut,
}

/// Error returned when answering a host-key confirmation prompt.
#[derive(Debug, Error)]
pub enum HostKeyError {
    /// The request was answered already, or its connection stopped waiting.
    #[error("no connection is waiting for this host-key confirmation")]
    NotRequested,
}

type HostPortKey = (String, u16);
type InflighKey = (String, u16, String);

struct PendingRequest {
    key: InflighKey,
    waiters: Vec<oneshot::Sender<HostKeyDecision>>,
}

#[derive(Default)]
struct State {
    tx: Option<mpsc::Sender<CoreEvent>>,
    /// Fingerprints trusted for this session only (`TrustOnce`).
    session_trusted: HashMap<HostPortKey, Vec<String>>,
    /// Active prompts by request id.
    pending: HashMap<u64, PendingRequest>,
    /// Deduplicates concurrent dials to the same `(host, port, fingerprint)`.
    inflight: HashMap<InflighKey, u64>,
    last_request: u64,
}

fn state() -> MutexGuard<'static, State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Registers the frontend event channel that displays unknown-host-key prompts.
///
/// Frontends (GUI and TUI) call this once at startup. Without a registered
/// prompter, unknown host keys fail closed rather than being accepted silently.
pub fn register_prompter(tx: mpsc::Sender<CoreEvent>) {
    state().tx = Some(tx);
}

/// Answers a [`CoreEvent::HostKeyVerificationRequired`] prompt.
///
/// # Errors
/// [`HostKeyError::NotRequested`] when no connection is waiting on `request_id`.
pub fn answer(request_id: u64, decision: HostKeyDecision) -> Result<(), HostKeyError> {
    let entry = {
        let mut s = state();
        let entry = s
            .pending
            .remove(&request_id)
            .ok_or(HostKeyError::NotRequested)?;
        s.inflight.remove(&entry.key);
        if decision == HostKeyDecision::TrustOnce {
            let hp = (entry.key.0.clone(), entry.key.1);
            let list = s.session_trusted.entry(hp).or_default();
            if !list.contains(&entry.key.2) {
                list.push(entry.key.2.clone());
            }
        }
        entry
    };

    let mut delivered = false;
    for waiter in entry.waiters {
        if waiter.send(decision).is_ok() {
            delivered = true;
        }
    }
    if delivered {
        Ok(())
    } else {
        Err(HostKeyError::NotRequested)
    }
}

/// Prompts the user to confirm an unknown host key before authentication proceeds.
///
/// Fails closed if no interactive prompter is registered, if the user rejects,
/// or if the prompt times out.
pub(crate) async fn confirm_unknown(
    host: &str,
    port: u16,
    algorithm: &str,
    fingerprint: &str,
) -> Result<HostKeyDecision, RejectReason> {
    let host_lower = host.to_ascii_lowercase();
    let hp_key = (host_lower.clone(), port);
    let inflight_key = (host_lower, port, fingerprint.to_string());

    let (rx, to_emit) = {
        let mut s = state();
        if s.session_trusted
            .get(&hp_key)
            .is_some_and(|fps| fps.iter().any(|fp| fp == fingerprint))
        {
            return Ok(HostKeyDecision::TrustOnce);
        }

        let (reply_tx, reply_rx) = oneshot::channel();
        if let Some(&existing_id) = s.inflight.get(&inflight_key) {
            if let Some(pending) = s.pending.get_mut(&existing_id) {
                pending.waiters.push(reply_tx);
                (reply_rx, None)
            } else {
                // Stale inflight map entry: clean up and fall through to create a fresh prompt.
                s.inflight.remove(&inflight_key);
                let Some(tx) = s.tx.clone() else {
                    return Err(RejectReason::NoPrompter);
                };
                s.last_request += 1;
                let request_id = s.last_request;
                s.pending.insert(
                    request_id,
                    PendingRequest {
                        key: inflight_key.clone(),
                        waiters: vec![reply_tx],
                    },
                );
                s.inflight.insert(inflight_key.clone(), request_id);
                (reply_rx, Some((tx, request_id)))
            }
        } else {
            let Some(tx) = s.tx.clone() else {
                return Err(RejectReason::NoPrompter);
            };
            s.last_request += 1;
            let request_id = s.last_request;
            s.pending.insert(
                request_id,
                PendingRequest {
                    key: inflight_key.clone(),
                    waiters: vec![reply_tx],
                },
            );
            s.inflight.insert(inflight_key.clone(), request_id);
            (reply_rx, Some((tx, request_id)))
        }
    };

    if let Some((tx, request_id)) = to_emit {
        let send_res = tx
            .send(CoreEvent::HostKeyVerificationRequired {
                request_id,
                host: host.to_string(),
                port,
                algorithm: algorithm.to_string(),
                fingerprint: fingerprint.to_string(),
            })
            .await;
        if send_res.is_err() {
            let mut s = state();
            s.pending.remove(&request_id);
            s.inflight.remove(&inflight_key);
            return Err(RejectReason::NoPrompter);
        }
    }

    match tokio::time::timeout(PROMPT_TIMEOUT, rx).await {
        Ok(Ok(HostKeyDecision::Reject)) => Err(RejectReason::UserRejected),
        Ok(Ok(decision)) => Ok(decision),
        Ok(Err(_)) => Err(RejectReason::UserRejected),
        Err(_) => {
            let mut s = state();
            if let Some(req_id) = s.inflight.remove(&inflight_key) {
                s.pending.remove(&req_id);
            }
            Err(RejectReason::TimedOut)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn reset_state() {
        let mut s = state();
        s.tx = None;
        s.session_trusted.clear();
        s.pending.clear();
        s.inflight.clear();
    }

    #[tokio::test]
    async fn unknown_key_fails_closed_without_prompter() {
        let _guard = TEST_LOCK.lock().await;
        reset_state();
        let res = confirm_unknown("example.test", 22, "ED25519", "SHA256:abc123").await;
        assert_eq!(res, Err(RejectReason::NoPrompter));
    }

    #[tokio::test]
    async fn trust_once_remembers_fingerprint_for_session_only() {
        let _guard = TEST_LOCK.lock().await;
        reset_state();
        let (tx, mut rx) = mpsc::channel(4);
        register_prompter(tx);

        let task = tokio::spawn(async {
            confirm_unknown("once.test", 2222, "ED25519", "SHA256:fp1").await
        });

        let evt = rx
            .recv()
            .await
            .expect("expected HostKeyVerificationRequired");
        let req_id = match evt {
            CoreEvent::HostKeyVerificationRequired {
                request_id,
                host,
                port,
                algorithm,
                fingerprint,
            } => {
                assert_eq!(host, "once.test");
                assert_eq!(port, 2222);
                assert_eq!(algorithm, "ED25519");
                assert_eq!(fingerprint, "SHA256:fp1");
                request_id
            }
            other => panic!("unexpected event: {other:?}"),
        };

        answer(req_id, HostKeyDecision::TrustOnce).expect("answer should succeed");
        assert_eq!(task.await.unwrap(), Ok(HostKeyDecision::TrustOnce));

        // Second check for the same host/port/fingerprint succeeds immediately without prompting.
        let second = confirm_unknown("ONCE.test", 2222, "ED25519", "SHA256:fp1").await;
        assert_eq!(second, Ok(HostKeyDecision::TrustOnce));
        assert!(rx.try_recv().is_err());

        reset_state();
    }

    #[tokio::test]
    async fn reject_decision_aborts_connection() {
        let _guard = TEST_LOCK.lock().await;
        reset_state();
        let (tx, mut rx) = mpsc::channel(4);
        register_prompter(tx);

        let task =
            tokio::spawn(async { confirm_unknown("reject.test", 22, "RSA", "SHA256:nope").await });

        let req_id = match rx.recv().await.unwrap() {
            CoreEvent::HostKeyVerificationRequired { request_id, .. } => request_id,
            other => panic!("unexpected event: {other:?}"),
        };

        answer(req_id, HostKeyDecision::Reject).unwrap();
        assert_eq!(task.await.unwrap(), Err(RejectReason::UserRejected));
        assert!(matches!(
            answer(req_id, HostKeyDecision::TrustOnce),
            Err(HostKeyError::NotRequested)
        ));

        reset_state();
    }
}
