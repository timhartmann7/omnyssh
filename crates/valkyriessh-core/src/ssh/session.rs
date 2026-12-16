//! Async SSH session management via russh.
//!
//! Provides [`SshSession`] — a thin wrapper around a russh client handle that
//! supports connecting, executing commands, and graceful disconnect.
//! Authentication order: SSH agent → identity file → default keys → password
//! (by the password method or keyboard-interactive) → asking the user, when the
//! caller lets it.
//!
//! Hosts with a `ProxyJump` are reached through their bastions: each hop is
//! connected and authenticated in turn, and the next hop rides a
//! `direct-tcpip` channel opened on the previous one (the `ssh -J` model).
//!
//! Connection and command timeouts are enforced:
//! - Connect timeout: 10 seconds (per hop)
//! - Command timeout: 30 seconds

use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::sync::{MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use anyhow::{anyhow, Context};
use russh::client::{self, Handle};
use russh::keys::{
    Certificate, HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate,
};
use russh::{cipher, compression, kex, mac, ChannelMsg};
use tokio::sync::watch;
use tokio::time;

use crate::ssh::client::Host;
use crate::ssh::host_key::{self, HostKeyDecision, RejectReason};
use crate::ssh::identity::{self, IdentityError};
use crate::ssh::known_hosts::{self, Verdict};
use crate::ssh::password::{self, AskPassword, Method, NoAnswer, Prompt};

// ---------------------------------------------------------------------------
// russh Handler implementation
// ---------------------------------------------------------------------------

/// Shared russh client handler used by every native SSH path (metrics, SFTP,
/// terminal).
///
/// Verifies the server's host key against `~/.ssh/known_hosts` (see
/// [`known_hosts`]). Unknown hosts are recorded on first connection (trust on
/// first use); changed keys are rejected.
pub(crate) struct KnownHostsHandler {
    /// Hostname used for known_hosts lookup.
    host: String,
    /// Port used for known_hosts lookup.
    port: u16,
    /// Set when the server ends the session with a DISCONNECT of its own, as
    /// OpenSSH does after too many failed logins. A link that just dies leaves
    /// it unset.
    hung_up: Arc<AtomicBool>,
    /// Set when the server leaves no login method OmnySSH has: russh's
    /// NoAuthMethod on disconnect, or a refused key that names only others.
    no_method: Arc<AtomicBool>,
    /// What the server's version string says about RSA key signatures.
    rsa_sigs: Arc<Mutex<RsaSigs>>,
    /// The fingerprint of a host key first seen, and recorded, on this connection.
    new_key: Arc<Mutex<Option<String>>>,
    /// Why the host key was turned down, for the user; russh itself only says
    /// "Unknown server key".
    refusal: Arc<Mutex<Option<String>>>,
    /// Whether this connection lends the local agent (`ssh -A`). Only a
    /// terminal's target does; any other gets its agent channels closed.
    lends_agent: bool,
    /// Signals when `check_server_key` is paused waiting for the user to confirm
    /// an unknown host key, so the handshake timeout extends to the prompt budget.
    awaiting_host_key: watch::Sender<bool>,
    /// Dropped with the handler when the session ends, which wakes [`Link::ended`]
    /// and any agent channel still being carried. Only unix lends the agent, so
    /// elsewhere it is only ever dropped.
    #[cfg_attr(not(unix), allow(dead_code))]
    ended: watch::Sender<()>,
}

/// What a connection's [`KnownHostsHandler`] reports while it runs.
struct Link {
    hung_up: Arc<AtomicBool>,
    no_method: Arc<AtomicBool>,
    rsa_sigs: Arc<Mutex<RsaSigs>>,
    new_key: Arc<Mutex<Option<String>>>,
    refusal: Arc<Mutex<Option<String>>>,
    awaiting_host_key: watch::Receiver<bool>,
    /// Changes (to closed) once the session is over.
    ended: watch::Receiver<()>,
}

impl Link {
    fn new_key(&self) -> Option<String> {
        self.new_key
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The error for a handshake that failed: a turned-down host key says why,
    /// and so does a server with no algorithm in common.
    fn connect_error(&self, e: russh::Error) -> anyhow::Error {
        let refusal = self
            .refusal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        match (e, refusal) {
            (russh::Error::UnknownKey, Some(why)) => Refused(why).into(),
            (russh::Error::NoCommonAlgo { kind, theirs, .. }, _) => {
                anyhow!(no_common_algorithm(&kind, &theirs))
            }
            #[cfg(target_os = "macos")]
            (russh::Error::IO(e), _) if e.kind() == std::io::ErrorKind::HostUnreachable => {
                anyhow!("SSH connection failed: {}", dial_error(&e))
            }
            (e, _) => anyhow::Error::new(e).context("SSH connection failed"),
        }
    }
}

/// Why a TCP dial failed. On macOS "No route to host" also comes, at once, from
/// Local Network privacy blocking the app, so it says that may be it; the TUI
/// needs the grant for the terminal it runs in. Short and with no ':', since the
/// TUI shows one cut line.
pub(crate) fn dial_error(e: &std::io::Error) -> String {
    if cfg!(target_os = "macos") && e.kind() == std::io::ErrorKind::HostUnreachable {
        format!(
            "{e}; Local Network privacy may be blocking this app or its terminal \
             (System Settings > Privacy & Security > Local Network)"
        )
    } else {
        e.to_string()
    }
}

/// How much of a server's algorithm list an error quotes.
const OFFER_MAX: usize = 256;

/// Names the kind of algorithm a server has none in common of, and what it
/// offers instead. No ':' after the first, where frontends cut. The list comes
/// from the server, so only the characters algorithm names use are kept, and
/// only so much of it.
fn no_common_algorithm(kind: &russh::AlgorithmKind, theirs: &[String]) -> String {
    let what = match kind {
        russh::AlgorithmKind::Kex => "key exchange method",
        russh::AlgorithmKind::Key => "host key type",
        russh::AlgorithmKind::Cipher => "cipher",
        russh::AlgorithmKind::Mac => "MAC",
        russh::AlgorithmKind::Compression => "compression",
    };
    let mut offer = String::new();
    // The ext-info and strict KEX markers name no method.
    for name in theirs
        .iter()
        .filter(|name| !name.starts_with("ext-info-") && !name.starts_with("kex-strict-"))
    {
        let name: String = name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || "@.-_+".contains(*c))
            .take(OFFER_MAX)
            .collect();
        if name.is_empty() {
            continue;
        }
        if !offer.is_empty() && offer.len() + name.len() > OFFER_MAX {
            offer.push_str(", ...");
            break;
        }
        if !offer.is_empty() {
            offer.push_str(", ");
        }
        offer.push_str(&name);
    }
    if offer.is_empty() {
        format!("SSH connection failed: no common {what}")
    } else {
        format!("SSH connection failed: no common {what}; the server offers {offer}")
    }
}

impl client::Handler for KnownHostsHandler {
    type Error = russh::Error;

    async fn kex_done(
        &mut self,
        _: Option<&[u8]>,
        _: &russh::Names,
        session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        *self
            .rsa_sigs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = rsa_sigs(session.remote_sshid());
        Ok(())
    }

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        // No certificate type is asked for, so a server cannot present one.
        let PublicKeyOrCertificate::PublicKey {
            key: server_public_key,
            ..
        } = server_public_key
        else {
            return Ok(false);
        };
        let fingerprint = fingerprint(server_public_key);
        let refusal = match known_hosts::check(&self.host, self.port, server_public_key) {
            Verdict::Known => return Ok(true),
            // Host not seen before — pause before authentication and require explicit
            // user confirmation with the host, key algorithm, and SHA-256 fingerprint.
            // Fails closed if no interactive prompter is registered, if rejected, or on timeout.
            Verdict::Unknown => {
                let algorithm = server_public_key.algorithm().to_string();
                self.awaiting_host_key.send_replace(true);
                let decision =
                    host_key::confirm_unknown(&self.host, self.port, &algorithm, &fingerprint)
                        .await;
                self.awaiting_host_key.send_replace(false);
                match decision {
                    Ok(HostKeyDecision::TrustAndSave) => {
                        match known_hosts::learn(&self.host, self.port, server_public_key) {
                            Ok(()) => tracing::info!(
                                host = %self.host,
                                port = self.port,
                                "recorded user-confirmed host key in known_hosts"
                            ),
                            Err(e) => tracing::warn!(
                                host = %self.host,
                                error = %e,
                                "could not record host key in known_hosts"
                            ),
                        }
                        *self
                            .new_key
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(fingerprint);
                        return Ok(true);
                    }
                    Ok(HostKeyDecision::TrustOnce) => {
                        tracing::info!(
                            host = %self.host,
                            port = self.port,
                            "user trusted unknown host key for this session only"
                        );
                        *self
                            .new_key
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(fingerprint);
                        return Ok(true);
                    }
                    Ok(HostKeyDecision::Reject) | Err(RejectReason::UserRejected) => {
                        format!(
                            "Host key not trusted: connection to {} ({algorithm} {fingerprint}) was cancelled by the user",
                            self.host
                        )
                    }
                    Err(RejectReason::TimedOut) => {
                        format!(
                            "Host key confirmation timed out: {} ({algorithm} {fingerprint}) was not trusted",
                            self.host
                        )
                    }
                    Err(RejectReason::NoPrompter) => {
                        format!(
                            "Unknown host key for {} ({algorithm} {fingerprint}): explicit confirmation is required before connecting",
                            self.host
                        )
                    }
                }
            }
            // A previously recorded key changed — refuse; possible MITM.
            Verdict::Changed {
                file,
                pinned,
                legacy,
            } => {
                tracing::warn!(
                    host = %self.host,
                    port = self.port,
                    "server key mismatch in known_hosts — possible MITM attack, refusing connection"
                );
                known_hosts::changed_message(
                    &self.host,
                    self.port,
                    server_public_key,
                    &file,
                    &pinned,
                    legacy,
                )
            }
            // Unreadable or corrupt known_hosts — fail closed rather than
            // accept an unverified key.
            Verdict::Unreadable(file, e) => {
                tracing::warn!(
                    host = %self.host,
                    error = %e,
                    "known_hosts check failed; refusing connection"
                );
                known_hosts::unreadable_message(&self.host, self.port, &file, &e)
            }
        };
        *self
            .refusal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(refusal);
        Ok(false)
    }

    async fn disconnected(
        &mut self,
        reason: client::DisconnectReason<Self::Error>,
    ) -> Result<(), Self::Error> {
        match reason {
            client::DisconnectReason::ReceivedDisconnect(_) => {
                self.hung_up.store(true, Ordering::SeqCst);
                Ok(())
            }
            client::DisconnectReason::Error(e) => {
                if matches!(e, russh::Error::NoAuthMethod) {
                    self.no_method.store(true, Ordering::SeqCst);
                }
                Err(e)
            }
        }
    }

    // Never an Err: that would end the whole connection, terminal and all.
    #[cfg_attr(not(unix), allow(unused_variables))]
    async fn server_channel_open_agent_forward(
        &mut self,
        channel: russh::Channel<client::Msg>,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        if self.lends_agent {
            reply.accept().await;
            // The proxy needs the session loop this callback is holding up.
            #[cfg(unix)]
            tokio::spawn(lend_agent(channel, self.ended.subscribe()));
        } else {
            // ssh(1) refuses these too: a server that asks for an agent nobody
            // offered may be after the keys in it.
            tracing::warn!(host = %self.host, "server opened an agent channel that was not offered; refused it");
            reply
                .reject(russh::ChannelOpenFailure::AdministrativelyProhibited)
                .await;
        }
        Ok(())
    }
}

/// A key's SHA-256 fingerprint, as ssh(1) prints it.
fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

/// Carries one forwarded agent channel to the local agent, as `ssh -A` does, for
/// no longer than the session lasts: an agent that never answers would otherwise
/// hold the task and its socket until it quits.
///
/// Ends with an EOF, never a close: the server closes once it has seen it.
#[cfg(unix)]
async fn lend_agent(mut channel: russh::Channel<client::Msg>, mut ended: watch::Receiver<()>) {
    let agent = match std::env::var_os("SSH_AUTH_SOCK") {
        Some(path) => tokio::net::UnixStream::connect(path).await,
        None => Err(std::io::ErrorKind::NotFound.into()),
    };
    let carried = match agent {
        Ok(mut agent) => {
            let writer = channel.make_writer();
            let mut remote = tokio::io::join(channel.make_reader(), writer);
            tokio::select! {
                carried = tokio::io::copy_bidirectional(&mut remote, &mut agent) => {
                    carried.map(drop)
                }
                // The session is gone, and the channel with it.
                _ = ended.changed() => return,
            }
        }
        Err(e) => Err(e),
    };
    // A clean copy has already sent its EOF.
    if let Err(e) = carried {
        tracing::debug!(error = %e, "could not lend the SSH agent");
        let _ = channel.eof().await;
    }
}

// ---------------------------------------------------------------------------
// Refused
// ---------------------------------------------------------------------------

/// A connection the server turned away on purpose: it refused every credential,
/// or its host key no longer matches `known_hosts`. A type of its own so a caller
/// that reconnects by itself can stop instead of piling up failed logins.
#[derive(Debug)]
pub(crate) struct Refused(pub(crate) String);

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

// ---------------------------------------------------------------------------
// KeyLoadFailed
// ---------------------------------------------------------------------------

/// The host's own identity file could not be loaded at all (issue #167): a bad
/// path, an unreadable file, or a key type russh cannot use. Unlike [`Refused`]
/// this is a local setup problem the server never heard of — the login must say
/// so instead of collapsing into "no key was accepted".
#[derive(Debug)]
pub(crate) struct KeyLoadFailed {
    message: String,
}

impl KeyLoadFailed {
    pub(crate) fn new(path: &str, reason: &anyhow::Error) -> Self {
        // The reason goes last: frontends cut messages at the first ':', and a
        // Windows path has one. `err`'s Display already names the path.
        let message = format!("SSH key could not be loaded from {path}: {reason:#}");
        Self { message }
    }
}

impl fmt::Display for KeyLoadFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for KeyLoadFailed {}

/// Whether `e` is, or wraps, a refused connection.
pub(crate) fn is_refused(e: &anyhow::Error) -> bool {
    e.chain().any(|cause| {
        cause.is::<Refused>()
            || matches!(
                cause.downcast_ref::<russh::Error>(),
                Some(russh::Error::UnknownKey)
            )
    })
}

/// A connect deadline passed before authentication began: the address could not
/// be reached in time. Its own type so the multi-address fallback (#60) can tell
/// a dead address from one that answered, without matching on message text. The
/// rendered text matches what the `anyhow!` at either site produced before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ConnectTimeout;

impl fmt::Display for ConnectTimeout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "SSH connection timed out ({} s)",
            CONNECT_TIMEOUT.as_secs()
        )
    }
}

impl std::error::Error for ConnectTimeout {}

/// The socket-error kinds that mean "this address could not be reached": the
/// connect-level failures a multi-address entry falls through on (#60).
fn is_tcp_kind(io: &std::io::Error) -> bool {
    matches!(
        io.kind(),
        std::io::ErrorKind::ConnectionRefused
            | std::io::ErrorKind::HostUnreachable
            | std::io::ErrorKind::NotConnected
            | std::io::ErrorKind::TimedOut
    )
}

/// Whether a failed connect is a connect-level failure the next declared address
/// may fix (#60): a TCP-refused or unreachable peer, or the connect deadline
/// passing. A host-key mismatch (a [`Refused`]), a locked key, a missing password
/// or any credential outcome surfaces immediately instead — those are answers
/// from a server that answered, not reachability problems.
fn is_connect_level(e: &anyhow::Error) -> bool {
    if e.chain().any(|cause| {
        cause.is::<Refused>() || cause.is::<PassphraseRequired>() || cause.is::<NoPassword>()
    }) {
        return false;
    }
    e.chain().any(|cause| {
        if cause.is::<ConnectTimeout>() {
            return true;
        }
        // Socket failures arrive as russh's transparent `IO` wrapper (its inner
        // error is not always a chain source of its own), or as a bare io::Error.
        match cause.downcast_ref::<russh::Error>() {
            Some(russh::Error::ConnectionTimeout) => return true,
            Some(russh::Error::IO(io)) => return is_tcp_kind(io),
            _ => {}
        }
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(is_tcp_kind)
    })
}

/// Prefixes a hop's error with where it failed. The message is flattened, as
/// before, but a refusal or a locked key stays recognisable through the jump
/// chain.
fn at_hop(e: anyhow::Error, context: String) -> anyhow::Error {
    let message = format!("{context}: {e:#}");
    if let Some(locked) = e
        .chain()
        .find_map(|c| c.downcast_ref::<PassphraseRequired>())
    {
        PassphraseRequired {
            path: locked.path.clone(),
            login: locked.login.clone(),
            message,
        }
        .into()
    } else if let Some(login) = no_password(&e) {
        NoPassword {
            login: login.to_owned(),
            message,
        }
        .into()
    } else if is_refused(&e) {
        Refused(message).into()
    } else {
        anyhow!(message)
    }
}

// ---------------------------------------------------------------------------
// PassphraseRequired
// ---------------------------------------------------------------------------

/// No credential got in, and an encrypted key was skipped for want of its
/// passphrase. Unlike [`Refused`] it is not final: once the key is unlocked
/// ([`crate::ssh::identity::unlock`]) the same login can succeed.
#[derive(Debug)]
pub(crate) struct PassphraseRequired {
    /// Canonical path of the encrypted key.
    path: String,
    /// The login key; a password typed for it helps as much as the passphrase.
    login: String,
    message: String,
}

impl PassphraseRequired {
    pub(crate) fn new(path: String, login: &str) -> Self {
        // The path goes last: frontends cut messages at the first ':', and a
        // Windows path has one.
        let message = format!("SSH key requires a passphrase: {path}");
        Self {
            path,
            login: login.to_string(),
            message,
        }
    }
}

impl fmt::Display for PassphraseRequired {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PassphraseRequired {}

/// The encrypted key a failed connection is waiting on, if that is why it failed.
pub fn passphrase_required(e: &anyhow::Error) -> Option<&str> {
    e.chain()
        .find_map(|cause| cause.downcast_ref::<PassphraseRequired>())
        .map(|locked| locked.path.as_str())
}

// ---------------------------------------------------------------------------
// NoPassword
// ---------------------------------------------------------------------------

/// No key got in and there was no password to try. Not final either: once one
/// is typed for the login elsewhere ([`password::remembered`]) the same
/// connection can go again.
#[derive(Debug)]
pub(crate) struct NoPassword {
    /// The login key the password is remembered under.
    login: String,
    message: String,
}

impl NoPassword {
    pub(crate) fn new(login: &str, host_name: &str) -> Self {
        // No ':' — frontends cut messages there, and the hint must survive.
        let message = format!(
            "SSH authentication failed for {host_name} (no key was accepted and no password is saved; open a terminal to enter it)"
        );
        Self {
            login: login.to_string(),
            message,
        }
    }
}

impl fmt::Display for NoPassword {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for NoPassword {}

/// The login a failed connection needs a password for, if that is why it failed.
pub(crate) fn no_password(e: &anyhow::Error) -> Option<&str> {
    e.chain()
        .find_map(|cause| cause.downcast_ref::<NoPassword>())
        .map(|missing| missing.login.as_str())
}

/// The login key a connection that stopped for a missing credential waits on:
/// a password typed for it elsewhere lets it go again.
pub(crate) fn waiting_login(e: &anyhow::Error) -> Option<&str> {
    e.chain().find_map(|cause| {
        cause
            .downcast_ref::<PassphraseRequired>()
            .map(|locked| locked.login.as_str())
            .or_else(|| cause.downcast_ref::<NoPassword>().map(|m| m.login.as_str()))
    })
}

// ---------------------------------------------------------------------------
// Passwords
// ---------------------------------------------------------------------------

/// Which login passwords a connection may use.
pub(crate) enum Passwords<'a> {
    /// The host's saved password and one typed for the login this session.
    /// Background work: pollers, tunnels that retry, snippets.
    Remembered,
    /// Keys only. Key setup checks a new key this way; any password would let
    /// a broken key pass.
    KeysOnly,
    /// As [`Passwords::Remembered`], then ask the user. A connection the user
    /// started and is watching.
    Ask(&'a mut dyn AskPassword),
}

/// How many passwords the user may type for one login before it fails.
const PASSWORD_PROMPTS: usize = 3;

/// The key a typed password is remembered under: the login plus every bastion
/// on the way, so a private address behind another bastion never gets it.
fn login_key(host: &Host, via: &[Host]) -> String {
    let login = |h: &Host| format!("{}@{}:{}", h.user, h.hostname, h.port);
    std::iter::once(login(host))
        .chain(via.iter().rev().map(login))
        .collect::<Vec<_>>()
        .join(" via ")
}

// ---------------------------------------------------------------------------
// SshConnection
// ---------------------------------------------------------------------------

/// An authenticated russh connection to one host, plus the jump-host
/// connections it is tunnelled through (empty for a direct connection).
///
/// The bastion handles are owned for the whole lifetime of the connection so
/// the chain outlives nothing it carries. Teardown runs the other way: the
/// target's session task holds the `direct-tcpip` stream of the hop below it,
/// so dropping this struct closes the target first and cascades outward.
/// Derefs to the target's [`Handle`], so callers open channels on it exactly as
/// before.
pub(crate) struct SshConnection {
    handle: Handle<KnownHostsHandler>,
    /// Bastions, nearest-first. Never used directly — kept alive by ownership.
    _jumps: Vec<Handle<KnownHostsHandler>>,
}

impl std::ops::Deref for SshConnection {
    type Target = Handle<KnownHostsHandler>;

    fn deref(&self) -> &Self::Target {
        &self.handle
    }
}

// ---------------------------------------------------------------------------
// SshSession
// ---------------------------------------------------------------------------

/// An authenticated SSH session ready for command execution.
///
/// Holds the russh client handle for the duration of its lifetime.
/// Drop → the connection is cleaned up by russh's internal tasks.
///
/// Wrapped in Arc to allow sharing across multiple operations (discovery + metrics).
#[derive(Clone)]
pub struct SshSession {
    handle: Arc<SshConnection>,
}

impl SshSession {
    /// Connect and authenticate to `host`.
    ///
    /// Authentication is attempted in order:
    /// 1. SSH agent: `SSH_AUTH_SOCK` on unix; the OpenSSH named pipe, then
    ///    PuTTY Pageant, on Windows — only when one is actually running.
    /// 2. Identity file specified in the host config (`identity_file`).
    /// 3. Default key files (`~/.ssh/id_ed25519`, `id_rsa`, etc.).
    /// 4. Password: one typed for this login earlier in the session, then the
    ///    one in the host config.
    ///
    /// A host with a `ProxyJump` is reached through its bastion chain; each hop
    /// authenticates the same way.
    ///
    /// Returns an error when no method succeeds or the connection times out.
    ///
    /// # Errors
    /// - Connection timeout (> 10 s per hop)
    /// - Authentication failure
    /// - Network error
    /// - An unresolvable `ProxyJump` chain (cycle or too many hops)
    pub async fn connect(host: &Host) -> anyhow::Result<Self> {
        Self::connect_with(host, Passwords::Remembered).await
    }

    /// [`SshSession::connect`] with a say over which passwords it may use.
    pub(crate) async fn connect_with(
        host: &Host,
        passwords: Passwords<'_>,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            handle: Arc::new(connect_and_auth(host, passwords).await?),
        })
    }

    /// Execute a shell command on the remote host and return its stdout.
    ///
    /// A new SSH channel is opened for each call so sessions can be
    /// reused across multiple commands. The remote exit status is ignored —
    /// use [`SshSession::run_command_checked`] when it carries the result.
    ///
    /// # Errors
    /// Returns an error on channel failure or if the command times out (30 s).
    pub async fn run_command(&self, cmd: &str) -> anyhow::Result<String> {
        Ok(self.exec(cmd).await?.0)
    }

    /// Like [`SshSession::run_command`] but returns an error when the remote
    /// command exits with a non-zero status. Use for `test`-style probes whose
    /// exit code is the answer (e.g. `sudo -n true`).
    ///
    /// # Errors
    /// As [`SshSession::run_command`], plus a non-zero remote exit status.
    pub async fn run_command_checked(&self, cmd: &str) -> anyhow::Result<String> {
        let (output, status) = self.exec(cmd).await?;
        match status {
            // A missing exit status is treated as success — failing a command
            // that likely worked is worse than missing a rare edge case.
            None | Some(0) => Ok(output),
            Some(code) => Err(anyhow!("remote command exited with status {code}")),
        }
    }

    /// Opens a channel, runs `cmd`, and returns its stdout and exit status.
    async fn exec(&self, cmd: &str) -> anyhow::Result<(String, Option<u32>)> {
        let mut channel = self
            .handle
            .channel_open_session()
            .await
            .context("open SSH channel")?;

        channel.exec(true, cmd).await.context("exec SSH command")?;

        time::timeout(Duration::from_secs(30), collect_output(&mut channel))
            .await
            .map_err(|_| anyhow!("command timed out (30 s): {}", cmd))?
            .context("read command output")
    }

    /// Runs `cmd` on a fresh channel, delivering each completed stdout line to
    /// `on_line` as it arrives, and returns everything once the command ends.
    ///
    /// The streaming counterpart of [`SshSession::run_command`] for long-running
    /// snippets (issue #153): there is deliberately **no** 30 s cap — a stream may
    /// run indefinitely, and the caller's cancel flag is the only escape hatch.
    /// stderr is discarded, matching `run_command`'s stdout-only contract.
    ///
    /// Cancellation is cooperative: `cancel` is polled every 250 ms while the
    /// channel is read, so a stop lands within that window even when the remote
    /// produces nothing. Stopping closes the session channel (the SSH protocol has
    /// no in-band signal for an exec channel), which sshd normally propagates to
    /// the remote process as SIGHUP.
    ///
    /// # Errors
    /// As [`SshSession::run_command`]: channel-open, exec, or read failures. A stop
    /// is **not** an error — it returns `Ok` with `StreamOutcome::stopped` set.
    pub async fn exec_stream(
        &self,
        cmd: &str,
        cancel: Arc<AtomicBool>,
        mut on_line: impl FnMut(String),
    ) -> anyhow::Result<StreamOutcome> {
        let mut channel = self
            .handle
            .channel_open_session()
            .await
            .context("open SSH channel")?;

        channel.exec(true, cmd).await.context("exec SSH command")?;

        let mut splitter = LineSplitter::new();
        let mut stdout = String::new();
        let mut exit_status = None;
        let mut stopped = false;

        loop {
            let msg = tokio::select! {
                received = channel.wait() => received,
                _ = wait_for_cancel(&cancel) => {
                    stopped = true;
                    break;
                }
            };
            match msg {
                Some(ChannelMsg::Data { data }) => {
                    for line in splitter.push(&data) {
                        // `.lines()` semantics, same normalisation as `collect_output`:
                        // every complete line gains its newline.
                        stdout.push_str(&line);
                        stdout.push('\n');
                        on_line(line);
                    }
                }
                Some(ChannelMsg::ExtendedData { .. }) => {} // stderr — discard, matching exec()
                Some(ChannelMsg::ExitStatus { exit_status: code }) => exit_status = Some(code),
                Some(ChannelMsg::Eof) => {} // ExitStatus may arrive after Eof
                Some(ChannelMsg::Close) | None => break,
                _ => {}
            }
        }

        // A trailing partial line is still output; collect_output's flat_map appends a
        // newline even for it, so mirror that for identical text.
        if let Some(line) = splitter.finish() {
            stdout.push_str(&line);
            stdout.push('\n');
            on_line(line);
        }

        Ok(StreamOutcome {
            stdout,
            exit_status,
            stopped,
        })
    }

    /// Opens a new SSH channel, requests the SFTP subsystem, and returns the
    /// channel as an async stream suitable for [`russh_sftp::client::SftpSession::new`].
    ///
    /// The `SshSession` **must** remain alive for the entire lifetime of the
    /// SFTP session — dropping it closes the underlying TCP connection.
    ///
    /// # Errors
    /// Returns an error if the channel cannot be opened or if the server rejects
    /// the SFTP subsystem request.
    pub async fn open_sftp_channel(
        &self,
    ) -> anyhow::Result<russh::ChannelStream<russh::client::Msg>> {
        let channel = self
            .handle
            .channel_open_session()
            .await
            .context("open SFTP session channel")?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .context("request SFTP subsystem")?;
        Ok(channel.into_stream())
    }

    /// Gracefully close the SSH connection.
    pub async fn disconnect(self) {
        let _ = self
            .handle
            .disconnect(russh::Disconnect::ByApplication, "", "en")
            .await;
    }
}

// ---------------------------------------------------------------------------
// Connection + authentication
// ---------------------------------------------------------------------------

/// Per-hop budget for the TCP connect and SSH handshake.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Connect to `host`, verify its host key, and authenticate — through the
/// host's `ProxyJump` chain when it has one. Everything but the terminal comes
/// through here: [`SshSession::connect`] (metrics, SFTP, key setup) and tunnels.
///
/// # Errors
/// Connection timeout (> 10 s per hop), host-key rejection, authentication
/// failure, or an unresolvable `ProxyJump` chain.
pub(crate) async fn connect_and_auth(
    host: &Host,
    passwords: Passwords<'_>,
) -> anyhow::Result<SshConnection> {
    connect_chain(host, passwords, false).await
}

/// [`connect_and_auth`] for an interactive shell, whose target lends the local
/// agent when `lends_agent` — decided once by the caller, which also offers it.
/// Bastions never do, as with `ssh -J -A`.
pub(crate) async fn connect_for_shell(
    host: &Host,
    passwords: Passwords<'_>,
    lends_agent: bool,
) -> anyhow::Result<SshConnection> {
    connect_chain(host, passwords, lends_agent).await
}

/// Whether a terminal to `host` lends the local agent. With no agent running there
/// is nothing to lend, and offering one anyway would leave the remote shell an
/// `SSH_AUTH_SOCK` that leads nowhere. Lending stays unix-only for now (the
/// carried stream speaks to `SSH_AUTH_SOCK`), so Windows never lends.
pub(crate) fn forwards_agent(host: &Host) -> bool {
    #[cfg(unix)]
    {
        host.forward_agent && agent_running()
    }
    #[cfg(not(unix))]
    {
        let _ = host;
        false
    }
}

/// Whether an agent answers locally: on unix, whether one answers at
/// `SSH_AUTH_SOCK` — the variable outlives an agent that has stopped. A local
/// connect, so it costs nothing to ask.
/// Crate-visible so the AI diagnostics (#17) reuse the same probe instead of
/// forking a second definition of "an agent answers locally".
#[cfg(unix)]
pub(crate) fn agent_running() -> bool {
    std::env::var_os("SSH_AUTH_SOCK")
        .is_some_and(|path| std::os::unix::net::UnixStream::connect(path).is_ok())
}

/// The OpenSSH agent service's pipe, or a running PuTTY Pageant: the two ways
/// an agent answers on Windows. Both probes fail at once when nothing listens.
/// Crate-visible so the AI diagnostics (#17) reuse the same probe (incl. the
/// wave-6 Pageant check) instead of forking a second definition.
#[cfg(windows)]
pub(crate) fn agent_running() -> bool {
    tokio::net::windows::named_pipe::ClientOptions::new()
        .open(AGENT_PIPE)
        .is_ok()
        || pageant::wmmessage::is_pageant_running()
}

/// Both entry points share it, so every native SSH path honors the same keys,
/// agent, passwords, known_hosts policy and bastions.
async fn connect_chain(
    host: &Host,
    mut passwords: Passwords<'_>,
    lends_agent: bool,
) -> anyhow::Result<SshConnection> {
    let chain = jump_chain(host).await?;

    // Walk the bastions outward: the first is reached directly, every later one
    // through its predecessor. The target then rides the last hop.
    let mut jumps: Vec<Handle<KnownHostsHandler>> = Vec::with_capacity(chain.len());
    for (i, hop) in chain.iter().enumerate() {
        let key = login_key(hop, &chain[..i]);
        let handle = match jumps.last() {
            None => connect_direct(hop, &key, &mut passwords, false).await,
            Some(via) => connect_tunnelled(via, hop, &key, &mut passwords, false).await,
        }
        .map_err(|e| at_hop(e, format!("ProxyJump via '{}' failed", hop.name)))?;
        jumps.push(handle);
    }

    let key = login_key(host, &chain);
    let handle = match (jumps.last(), chain.last()) {
        (Some(via), Some(last)) => {
            connect_target(host, &mut passwords, &key, lends_agent, Some(via))
                .await
                .map_err(|e| at_hop(e, format!("connecting via '{}' failed", last.name)))?
        }
        _ => connect_target(host, &mut passwords, &key, lends_agent, None).await?,
    };

    Ok(SshConnection {
        handle,
        _jumps: jumps,
    })
}

/// Connects the target `host` over its [`Host::connect_candidates`] addresses,
/// trying them in declared order (#60). A single-address entry — every
/// `~/.ssh/config` import and every manual host without an address list — makes
/// exactly one attempt, as before.
///
/// Only connect-level failures fall through to the next address: a refused or
/// unreachable peer, or the connect deadline passing before authentication began.
/// A host-key mismatch or a credential refusal is an answer *from* a server that
/// answered; it surfaces immediately instead of quietly retrying elsewhere. The
/// address that carried the connection is logged when an entry has several.
async fn connect_target(
    host: &Host,
    passwords: &mut Passwords<'_>,
    key: &str,
    lends_agent: bool,
    via: Option<&Handle<KnownHostsHandler>>,
) -> anyhow::Result<Handle<KnownHostsHandler>> {
    let candidates = host.connect_candidates();
    debug_assert!(
        !candidates.is_empty(),
        "connect_candidates never returns nothing"
    );
    let mut last_error: Option<anyhow::Error> = None;

    for (index, addr) in candidates.iter().enumerate() {
        // Every per-address piece — the dial target, the known_hosts lookup, the
        // preferred host-key types — follows the address being tried. The logical
        // host's name, user and port (and so its remembered-password key) are not.
        let candidate = address_host(host, addr);
        let result = match via {
            Some(via) => connect_tunnelled(via, &candidate, key, passwords, lends_agent).await,
            None => connect_direct(&candidate, key, passwords, lends_agent).await,
        };
        match result {
            Ok(handle) => {
                if candidates.len() > 1 {
                    tracing::info!(
                        host = %host.name,
                        address = %addr,
                        attempt = index + 1,
                        total = candidates.len(),
                        "SSH connection established"
                    );
                }
                return Ok(handle);
            }
            Err(e) if falls_through(candidates.len(), index, &e) => {
                tracing::warn!(
                    host = %host.name,
                    address = %addr,
                    error = format!("{e:#}"),
                    next = %candidates[index + 1],
                    "address unreachable; trying the next declared address"
                );
                last_error = Some(e);
            }
            Err(e) => return Err(e),
        }
    }

    // Only reached when every address failed at connect level.
    Err(last_error.expect("every candidate was attempted"))
}

/// Whether the attempt at `index` of `total` addresses should fall through to
/// the next one (#60): only while another address follows *and* the failure was
/// connect-level. Pure, so the rule is unit-testable without a server.
fn falls_through(total: usize, index: usize, err: &anyhow::Error) -> bool {
    index + 1 < total && is_connect_level(err)
}

/// `host` with [`Host::hostname`] replaced by `addr`, so the dial target and the
/// known_hosts lookup follow the address being tried (#60).
fn address_host(host: &Host, addr: &str) -> Host {
    let mut candidate = host.clone();
    if candidate.hostname != addr {
        candidate.hostname = addr.to_string();
    }
    candidate
}

/// Wall-clock budget one [`SshSession::connect`] needs for `host`: the per-hop
/// connect timeout and agent bound once for every bastion in its `ProxyJump`
/// chain, plus the target.
///
/// Callers that wrap the connect in a timeout of their own must scale it by
/// this — a fixed budget trips on a bastion chain before the connection has had
/// the time [`connect_and_auth`] is entitled to.
pub(crate) async fn connect_budget(host: &Host) -> Duration {
    // A chain that fails to resolve costs nothing to connect; the caller's own
    // attempt reports why.
    let hops = jump_chain(host).await.map_or(0, |chain| chain.len());
    // The agent's bound counts too, so a slow but working agent is not taken
    // for a dead host.
    (CONNECT_TIMEOUT + AGENT_BUDGET) * (hops as u32 + 1)
}

// The algorithms offered, spelled out from 1.1.4's (russh 0.46's defaults)
// rather than taken from russh, whose defaults change between releases: later
// ones drop the SHA-1 MACs that some network gear still needs.

const KEX_ORDER: &[kex::Name] = &[
    kex::CURVE25519,
    kex::CURVE25519_PRE_RFC_8731,
    kex::DH_G16_SHA512,
    kex::DH_G14_SHA256,
    // Last, so a server that works without them negotiates as it always did.
    // Some take nothing else (Cisco RoomOS).
    kex::ECDH_SHA2_NISTP256,
    kex::ECDH_SHA2_NISTP384,
    kex::ECDH_SHA2_NISTP521,
    // The one method without SHA-1 that OpenSSH before 5.7 has (RHEL 6).
    kex::DH_GEX_SHA256,
    kex::EXTENSION_SUPPORT_AS_CLIENT,
    kex::EXTENSION_SUPPORT_AS_SERVER,
    kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT,
    kex::EXTENSION_OPENSSH_STRICT_KEX_AS_SERVER,
];

const CIPHER_ORDER: &[cipher::Name] = &[
    cipher::CHACHA20_POLY1305,
    cipher::AES_256_GCM,
    // All some servers take (Cisco RoomOS).
    cipher::AES_128_GCM,
    cipher::AES_256_CTR,
    cipher::AES_192_CTR,
    cipher::AES_128_CTR,
];

const MAC_ORDER: &[mac::Name] = &[
    mac::HMAC_SHA512_ETM,
    mac::HMAC_SHA256_ETM,
    mac::HMAC_SHA512,
    mac::HMAC_SHA256,
    mac::HMAC_SHA1_ETM,
    mac::HMAC_SHA1,
];

const COMPRESSION_ORDER: &[compression::Name] = &[
    compression::NONE,
    compression::ZLIB,
    compression::ZLIB_LEGACY,
];

/// The russh client configuration for one hop: algorithms, timeouts,
/// keepalives, and the host key types already saved for it first.
fn client_config(host: &Host) -> Arc<client::Config> {
    Arc::new(client::Config {
        preferred: russh::Preferred {
            kex: Cow::Borrowed(KEX_ORDER),
            key: known_hosts::preferred(&host.hostname, host.port),
            cipher: Cow::Borrowed(CIPHER_ORDER),
            mac: Cow::Borrowed(MAC_ORDER),
            compression: Cow::Borrowed(COMPRESSION_ORDER),
            ..russh::Preferred::DEFAULT
        },
        // russh asks for 8192 bits, whose exponentiations stall the connecting
        // task for up to seconds; 4096 is group16's size.
        gex: client::GexParams::new(2048, 4096, 8192).expect("valid group sizes"),
        // No inactivity timeout: russh skips resetting it on the iteration that
        // sends a keepalive, so a peer that never answers `keepalive@openssh.com`
        // (common in appliance SSH stacks) was torn down after 30 s even while
        // its commands still ran. Liveness stays bounded by `keepalive_max`.
        keepalive_interval: Some(Duration::from_secs(15)),
        keepalive_max: 3,
        channel_buffer_size: CHANNEL_QUEUE,
        ..Default::default()
    })
}

/// How many messages russh queues for one channel before the whole connection
/// waits for it to be read: in effect no limit, as in russh 0.46. With russh's
/// 100, a paste echoed back while the terminal waited for window space, or one
/// tunnel client that stopped reading, froze the connection for good.
const CHANNEL_QUEUE: usize = 1 << 24;

/// Resolves `host`'s `ProxyJump` into the hops to connect before it.
///
/// The jump aliases are looked up in the merged host list, so a bastion defined
/// elsewhere in `~/.ssh/config` (or in `hosts.toml`) contributes its own
/// HostName/User/Port/IdentityFile. Loading is skipped entirely for the common
/// no-`ProxyJump` case.
///
/// # Errors
/// An unreadable host list, or a chain that cannot be resolved. Both fail the
/// connection: resolving a bastion alias against nothing would fall back to
/// dialling the alias as a hostname, which is a different machine.
async fn jump_chain(host: &Host) -> anyhow::Result<Vec<Host>> {
    if crate::ssh::jump::jump_value(host).is_none() {
        return Ok(Vec::new());
    }
    // load_all_hosts() is blocking file I/O — keep it off the async worker.
    let known = tokio::task::spawn_blocking(crate::config::load_all_hosts)
        .await
        .context("host list load panicked")?
        // Only the outer error: a parse error quotes the offending line of
        // hosts.toml, which may be a saved password.
        .map_err(|e| anyhow!("could not load hosts for ProxyJump resolution: {e}"))?;

    let chain = crate::ssh::jump::resolve_chain(host, &known)?;
    tracing::debug!(
        host = %host.name,
        via = %chain.iter().map(|h| h.name.as_str()).collect::<Vec<_>>().join(" -> "),
        "resolved ProxyJump chain"
    );
    Ok(chain)
}

/// Opens a TCP connection to `host` and authenticates.
async fn connect_direct(
    host: &Host,
    key: &str,
    passwords: &mut Passwords<'_>,
    lends_agent: bool,
) -> anyhow::Result<Handle<KnownHostsHandler>> {
    let dial = || dial_direct(host, lends_agent);
    finish_auth(dial().await?, host, key, dial, passwords).await
}

/// Reaches `host` through the already-connected bastion `via`: a `direct-tcpip`
/// channel on the bastion carries a second SSH session to the target, which is
/// verified and authenticated in its own right.
async fn connect_tunnelled(
    via: &Handle<KnownHostsHandler>,
    host: &Host,
    key: &str,
    passwords: &mut Passwords<'_>,
    lends_agent: bool,
) -> anyhow::Result<Handle<KnownHostsHandler>> {
    let dial = || dial_tunnelled(via, host, lends_agent);
    finish_auth(dial().await?, host, key, dial, passwords).await
}

/// A connection that has shaken hands and passed the host-key check, not yet
/// authenticated.
struct Dialed {
    handle: Handle<KnownHostsHandler>,
    link: Link,
    /// The session has wound down far enough for `link` to say why it ended.
    settled: bool,
    /// A login request here got no answer in time; nothing more is sent on it.
    broken: bool,
}

impl Dialed {
    /// Whether a login request can still go out on this connection.
    async fn usable(&mut self) -> bool {
        !self.broken && !self.closed().await
    }

    /// Whether the connection is gone. The first time, it waits (briefly) for
    /// the session to finish, so the handler has recorded how it ended.
    async fn closed(&mut self) -> bool {
        if !self.handle.is_closed() {
            return false;
        }
        if !self.settled {
            self.settled = true;
            let _ = time::timeout(Duration::from_secs(1), &mut self.handle).await;
        }
        true
    }
}

/// Runs an SSH handshake with [`CONNECT_TIMEOUT`], extending the deadline to
/// [`host_key::PROMPT_TIMEOUT`] only while `awaiting_host_key` is true so users
/// have time to inspect and confirm an unknown server fingerprint.
async fn handshake_with_timeout<F, T>(
    fut: F,
    awaiting_host_key: &watch::Receiver<bool>,
) -> anyhow::Result<T>
where
    F: Future<Output = T>,
{
    tokio::pin!(fut);
    let mut watch_rx = awaiting_host_key.clone();
    let deadline = time::sleep(CONNECT_TIMEOUT);
    tokio::pin!(deadline);
    let mut extended = false;

    loop {
        tokio::select! {
            res = &mut fut => return Ok(res),
            _ = &mut deadline => {
                if extended {
                    return Err(anyhow!("SSH host-key confirmation timed out"));
                }
                // Typed so the multi-address fallback (#60) can tell a dead address
                // from one that answered; the text is unchanged.
                return Err(ConnectTimeout.into());
            }
            changed = watch_rx.changed(), if !extended => {
                if changed.is_ok() && *watch_rx.borrow() {
                    extended = true;
                    deadline.as_mut().reset(time::Instant::now() + host_key::PROMPT_TIMEOUT);
                }
            }
        }
    }
}

/// Opens a TCP connection to `host` and verifies its host key.
async fn dial_direct(host: &Host, lends_agent: bool) -> anyhow::Result<Dialed> {
    let addr = format!("{}:{}", host.hostname, host.port);
    let (handler, link) = known_hosts_handler(host, lends_agent);
    let handle = handshake_with_timeout(
        client::connect(client_config(host), addr, handler),
        &link.awaiting_host_key,
    )
    .await?
    .map_err(|e| link.connect_error(e))?;
    Ok(Dialed {
        handle,
        link,
        settled: false,
        broken: false,
    })
}

/// Opens a `direct-tcpip` channel to `host` on the bastion `via` and runs the
/// SSH handshake over it.
async fn dial_tunnelled(
    via: &Handle<KnownHostsHandler>,
    host: &Host,
    lends_agent: bool,
) -> anyhow::Result<Dialed> {
    // The originator address is informational; ssh(1) reports the loopback it
    // forwards from, and servers only log it.
    //
    // Timed out like the handshake it precedes: the bastion answers only once
    // its own connect() to the target resolves, so a firewalled target would
    // otherwise park the caller for the bastion's whole SYN budget.
    let channel = time::timeout(
        CONNECT_TIMEOUT,
        via.channel_open_direct_tcpip(host.hostname.clone(), host.port as u32, "127.0.0.1", 0),
    )
    .await
    // The bastion could not reach the target in time: connect-level (#60), so a
    // multi-address entry may fall through to another address.
    .map_err(|_| anyhow::Error::from(ConnectTimeout))?
    .with_context(|| format!("open tunnel to {}:{}", host.hostname, host.port))?;

    let (handler, link) = known_hosts_handler(host, lends_agent);
    let handle = handshake_with_timeout(
        client::connect_stream(client_config(host), channel.into_stream(), handler),
        &link.awaiting_host_key,
    )
    .await?
    .map_err(|e| link.connect_error(e))?;
    Ok(Dialed {
        handle,
        link,
        settled: false,
        broken: false,
    })
}

/// The host-key verifier for `host`, and what it will report about the
/// connection. The lookup uses the target's own hostname/port even over a
/// tunnel, so `known_hosts` entries match what an `ssh -J` would record.
fn known_hosts_handler(host: &Host, lends_agent: bool) -> (KnownHostsHandler, Link) {
    let (ended_tx, ended) = watch::channel(());
    let (awaiting_tx, awaiting_rx) = watch::channel(false);
    let link = Link {
        hung_up: Arc::new(AtomicBool::new(false)),
        no_method: Arc::new(AtomicBool::new(false)),
        rsa_sigs: Arc::default(),
        new_key: Arc::new(Mutex::new(None)),
        refusal: Arc::new(Mutex::new(None)),
        awaiting_host_key: awaiting_rx,
        ended,
    };
    let handler = KnownHostsHandler {
        host: host.hostname.clone(),
        port: host.port,
        hung_up: Arc::clone(&link.hung_up),
        no_method: Arc::clone(&link.no_method),
        rsa_sigs: Arc::clone(&link.rsa_sigs),
        new_key: Arc::clone(&link.new_key),
        refusal: Arc::clone(&link.refusal),
        lends_agent,
        awaiting_host_key: awaiting_tx,
        ended: ended_tx,
    };
    (handler, link)
}

/// Authenticates the `first` connection as `host` (remembered passwords under
/// `key`), converting a refusal into an error. `dial` opens another connection
/// to the same hop, for keyboard-interactive.
async fn finish_auth<F, Fut>(
    first: Dialed,
    host: &Host,
    key: &str,
    dial: F,
    passwords: &mut Passwords<'_>,
) -> anyhow::Result<Handle<KnownHostsHandler>>
where
    F: Fn() -> Fut,
    Fut: Future<Output = anyhow::Result<Dialed>>,
{
    let Dialed { handle, link, .. } = first;
    let asking = matches!(passwords, Passwords::Ask(_));
    let rsa_sigs = *link
        .rsa_sigs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (handle, keys) = authenticate(handle, host, asking, rsa_sigs, &link.no_method).await?;
    let (encrypted_key, load_failure) = match keys {
        KeyAuth::Accepted => return Ok(handle),
        KeyAuth::Rejected {
            encrypted_key,
            load_failure,
        } => (encrypted_key, load_failure),
    };
    let mut first = Dialed {
        handle,
        link,
        settled: false,
        broken: false,
    };
    let no_method = |first: &Dialed| first.link.no_method.load(Ordering::SeqCst);
    if no_method(&first) || (first.closed().await && no_method(&first)) {
        return Err(Refused(format!(
            "SSH authentication failed for {}: the server offers no login method OmnySSH supports",
            host.name
        ))
        .into());
    }

    // The server login password, never a key passphrase, and tried last: keys
    // are what OmnySSH steers users towards. One typed this session goes first,
    // as it is newer than a saved one — but never to a host key first seen on
    // this connection: that is not the server it was typed for.
    let new_key = first.link.new_key();
    let typed = match passwords {
        Passwords::Remembered | Passwords::Ask(_) if new_key.is_none() => password::accepted(key),
        _ => None,
    };
    let saved = match passwords {
        Passwords::KeysOnly => None,
        _ => host.password.clone(),
    }
    .filter(|p| typed.as_ref() != Some(p));
    let known = typed.is_some() || saved.is_some();
    let mut refused = Vec::new();
    let mut spare = None;
    for (password, was_typed) in typed
        .map(|p| (p, true))
        .into_iter()
        .chain(saved.map(|p| (p, false)))
    {
        match offer(&mut first, &mut spare, &dial, host, key, &password).await {
            Offer::Here => return Ok(password_login(host, first.handle)),
            Offer::There(handle) => return Ok(password_login(host, handle)),
            Offer::Rejected => {
                if was_typed {
                    password::forget(key, &password);
                }
                refused.push(password);
            }
            Offer::Unavailable(e) => return Err(e),
        }
    }

    // A locked identity file is what the host is set up with: its passphrase
    // comes before any password (#97). A locked default key does not hold up a
    // password prompt — it may not be a key this server takes.
    // Issue #167: an identity file that cannot load at all never reaches the
    // server, so no password can fix it — the failure is named here instead of
    // being folded into "no key was accepted". A locked default key does not
    // hold this up either; ssh(1) skips files it cannot read.
    if let Some(err) = load_failure {
        match err {
            IdentityError::Load { path, source } => {
                return Err(KeyLoadFailed::new(&path, &source).into())
            }
            // note_encrypted only stores Load errors here; anything else is a bug.
            other => return Err(anyhow!("internal: unexpected load failure {other}")),
        }
    }
    let locked = match encrypted_key {
        Some((path, true)) => return Err(PassphraseRequired::new(path, key).into()),
        Some((path, false)) => Some(path),
        None => None,
    };

    if let Passwords::Ask(ask) = passwords {
        let asked = ask_password(
            &mut **ask,
            &mut first,
            &mut spare,
            &dial,
            host,
            key,
            &refused,
            new_key.as_deref(),
        )
        .await?;
        let refusal = match asked {
            Asked::In(Offer::There(handle)) => return Ok(password_login(host, handle)),
            Asked::In(_) => return Ok(password_login(host, first.handle)),
            Asked::Unanswered(NoAnswer::Cancelled) => {
                format!("SSH login cancelled for {}", host.name)
            }
            Asked::Unanswered(NoAnswer::TimedOut) => format!(
                "SSH login to {} gave up waiting for the password",
                host.name
            ),
            Asked::Refused => format!("SSH authentication failed for {}", host.name),
        };
        // No password got in: the key it skipped still may (#97).
        return Err(match locked {
            Some(path) => PassphraseRequired::new(path, key).into(),
            None => Refused(refusal).into(),
        });
    }

    if let Some(path) = locked {
        return Err(PassphraseRequired::new(path, key).into());
    }
    if !known && !matches!(passwords, Passwords::KeysOnly) {
        return Err(NoPassword::new(key, &host.name).into());
    }

    let message = format!("SSH authentication failed for {}", host.name);
    // Every attempt folds a dropped link into "not accepted". A connection that
    // is gone refused us only if the server hung up itself, as OpenSSH does
    // after too many failed logins.
    if first.closed().await && !first.link.hung_up.load(Ordering::SeqCst) {
        return Err(anyhow!(message));
    }
    Err(Refused(message).into())
}

/// How asking the user went.
enum Asked {
    /// A password got in: [`Offer::Here`] or [`Offer::There`].
    In(Offer),
    /// Every answer was refused.
    Refused,
    Unanswered(NoAnswer),
}

/// Asks the user for the password, up to [`PASSWORD_PROMPTS`] times.
#[allow(clippy::too_many_arguments)]
async fn ask_password<F, Fut>(
    ask: &mut dyn AskPassword,
    first: &mut Dialed,
    spare: &mut Option<Dialed>,
    dial: &F,
    host: &Host,
    key: &str,
    refused: &[String],
    new_key: Option<&str>,
) -> anyhow::Result<Asked>
where
    F: Fn() -> Fut,
    Fut: Future<Output = anyhow::Result<Dialed>>,
{
    let login = format!("{}@{}", host.user, host.hostname);
    let mut refused = refused.to_vec();
    let mut retry = false;
    for _ in 0..PASSWORD_PROMPTS {
        let prompt = Prompt {
            login: &login,
            retry,
            new_host_key: new_key,
        };
        let password = match ask.ask(prompt).await {
            Ok(password) => password,
            Err(no_answer) => return Ok(Asked::Unanswered(no_answer)),
        };
        retry = true;
        // Sending it again would only cost another failed login.
        if refused.contains(&password) {
            continue;
        }
        // Only a hang-up this answer caused ends the asking; one from the key
        // attempts before it just moves the answers to fresh connections.
        let first_open = first.usable().await;
        match offer(first, spare, dial, host, key, &password).await {
            Offer::Rejected => refused.push(password),
            Offer::Unavailable(e) => return Err(e),
            accepted => {
                password::remember(key, &password);
                return Ok(Asked::In(accepted));
            }
        }
        // OpenSSH hangs up after too many failed logins; ssh(1) stops there too.
        if first_open && first.closed().await && first.link.hung_up.load(Ordering::SeqCst) {
            break;
        }
    }
    Ok(Asked::Refused)
}

fn password_login(host: &Host, handle: Handle<KnownHostsHandler>) -> Handle<KnownHostsHandler> {
    tracing::info!(
        host = %host.name,
        "Connected via password authentication — consider setting up SSH key"
    );
    handle
}

/// How an offered password went.
enum Offer {
    /// Got in on the first connection.
    Here,
    /// Got in on a fresh connection.
    There(Handle<KnownHostsHandler>),
    /// The server said no.
    Rejected,
    /// No verdict: the connection could not be made or went away.
    Unavailable(anyhow::Error),
}

/// Offers `password` the way ssh(1) does: by the password method, and by
/// keyboard-interactive, which is all some servers take (UniFi consoles turn the
/// password method off). That part runs on a fresh connection, where the keys
/// tried before count against no MaxAuthTries, kept in `spare` for the next
/// answer. Which of the two a login takes is remembered, so a wrong password
/// costs one failed login, not two.
async fn offer<F, Fut>(
    first: &mut Dialed,
    spare: &mut Option<Dialed>,
    dial: &F,
    host: &Host,
    key: &str,
    password: &str,
) -> Offer
where
    F: Fn() -> Fut,
    Fut: Future<Output = anyhow::Result<Dialed>>,
{
    let method = password::method(key);
    let mut tried_password = false;
    if method != Some(Method::KeyboardInteractive) && first.usable().await {
        match password_auth(&mut first.handle, &host.user, password).await {
            Some(true) => {
                password::learn(key, Method::Password);
                return Offer::Here;
            }
            Some(false) => tried_password = true,
            // A server that refuses and hangs up (too many failures) gave its
            // verdict; any other silence is none, and the connection is done.
            None if first.closed().await && first.link.hung_up.load(Ordering::SeqCst) => {
                tried_password = true
            }
            None => first.broken = true,
        }
        if tried_password && method == Some(Method::Password) {
            return Offer::Rejected;
        }
    }

    let fresh = match spare.take() {
        Some(conn) if !conn.handle.is_closed() => conn,
        _ => match dial().await {
            Ok(conn) => conn,
            Err(e) => return Offer::Unavailable(e),
        },
    };
    // With known_hosts unwritable every connection meets the key anew: this one
    // must meet the same key as the first, whose fingerprint the user saw.
    if let (Some(seen), Some(now)) = (first.link.new_key(), fresh.link.new_key()) {
        if seen != now {
            return Offer::Unavailable(
                Refused(format!(
                    "SSH login to {} stopped: the host key changed between connections",
                    host.name
                ))
                .into(),
            );
        }
    }
    let mut fresh = if method == Some(Method::Password) {
        fresh
    } else {
        match kbd_login(fresh, host, password).await {
            (Some(conn), Kbd::Accepted) => {
                password::learn(key, Method::KeyboardInteractive);
                return Offer::There(conn.handle);
            }
            (conn, Kbd::Refused) => {
                password::learn(key, Method::KeyboardInteractive);
                *spare = conn;
                return Offer::Rejected;
            }
            // The password method already turned this password down.
            (_, Kbd::Broken) if tried_password => return Offer::Rejected,
            // The challenge went unanswered or was refused (#47): say so.
            (_, Kbd::WantsCode) => {
                return Offer::Unavailable(
                    Refused(format!(
                        "SSH login to {} asks for a verification code, which OmnySSH could not get through",
                        host.name
                    ))
                    .into(),
                )
            }
            (Some(conn), Kbd::NotOffered) => {
                password::learn(key, Method::Password);
                conn
            }
            _ => return Offer::Unavailable(anyhow!("SSH login to {} broke off", host.name)),
        }
    };
    if tried_password {
        return Offer::Rejected;
    }
    match password_auth(&mut fresh.handle, &host.user, password).await {
        Some(true) => {
            password::learn(key, Method::Password);
            Offer::There(fresh.handle)
        }
        Some(false) => Offer::Rejected,
        None => Offer::Unavailable(anyhow!("SSH login to {} broke off", host.name)),
    }
}

// ---------------------------------------------------------------------------
// Authentication helpers
// ---------------------------------------------------------------------------

/// How long one login request may wait for the server's verdict.
const AUTH_TIMEOUT: Duration = Duration::from_secs(30);

enum KeyAuth {
    Accepted,
    /// No key got in. `encrypted_key` is one skipped for want of its
    /// passphrase, and whether it is the host's own identity file.
    Rejected {
        encrypted_key: Option<(String, bool)>,
        /// An explicitly configured identity file that could not be loaded at
        /// all (issue #167): a bad path, an unreadable file, or a key type
        /// russh cannot use. Carried so the login failure names it instead of
        /// collapsing into "no key was accepted".
        load_failure: Option<IdentityError>,
    },
}

/// Tries the agent, the identity file and the default keys, in that order.
/// Agent keys matching the host's identity go first, as ssh(1) orders them; with
/// `IdentitiesOnly` the agent offers nothing else, and the default keys stay out
/// next to an identity file. `user_started`: a login the user is watching also
/// retries agent keys the user turned down before.
async fn authenticate(
    handle: Handle<KnownHostsHandler>,
    host: &Host,
    user_started: bool,
    rsa_sigs: RsaSigs,
    no_method: &Arc<AtomicBool>,
) -> anyhow::Result<(Handle<KnownHostsHandler>, KeyAuth)> {
    let rsa = RsaHash::new(rsa_sigs);
    let user = host.user.clone();
    let mut encrypted_key: Option<(String, bool)> = None;
    // Issue #167: a configured identity file that cannot be loaded is worth
    // naming in the final error — ssh(1) does ("Error reading key file"),
    // OmnySSH used to swallow it at debug level.
    let mut load_failure: Option<IdentityError> = None;

    // 1. Try SSH agent first — it handles passphrase-protected keys and is the
    //    most common auth method for non-interactive clients.
    // Only when one is actually running: a connect to nothing would just burn
    // the timeout.
    let identities = Identities {
        keys: host_identities(host).await,
        only: host.identities_only,
    };
    let (handle, accepted, turned_down, mut rsa) = if agent_running() {
        agent_login(handle, &user, user_started, identities, rsa, no_method).await?
    } else {
        (handle, false, Vec::new(), rsa)
    };
    if accepted {
        return Ok((handle, KeyAuth::Accepted));
    }
    let mut handle = handle;

    // 2. Try explicit identity_file from host config. Here and below a key the
    //    server already turned down through the agent is not offered again: every
    //    refusal counts towards its MaxAuthTries.
    if let Some(key_path) = &host.identity_file {
        if !refused_before(key_path, &turned_down).await {
            // Issue #148: when an OpenSSH certificate pairs with this key — a
            // configured CertificateFile, or one discovered beside the identity by
            // ssh(1)'s convention — the login goes through certificate auth. An
            // explicit CertificateFile that will not load surfaces its error here;
            // nothing downgrades silently.
            match identity::resolve_certificate(host.certificate_file.as_deref(), key_path) {
                Some(source) => {
                    let (cert_path, explicit) = match source {
                        identity::CertificateSource::Explicit(path) => (path, true),
                        identity::CertificateSource::Discovered(path) => (path, false),
                    };
                    match try_cert_auth(
                        &mut handle,
                        &user,
                        key_path,
                        &cert_path,
                        explicit,
                        &mut rsa,
                        no_method,
                    )
                    .await
                    {
                        Ok(true) => return Ok((handle, KeyAuth::Accepted)),
                        Ok(false) => {}
                        Err(e) => note_encrypted(&mut encrypted_key, &mut load_failure, e, true)?,
                    }
                }
                None => match try_key_auth(&mut handle, &user, key_path, &mut rsa, no_method).await
                {
                    Ok(true) => return Ok((handle, KeyAuth::Accepted)),
                    Ok(false) => {}
                    Err(e) => note_encrypted(&mut encrypted_key, &mut load_failure, e, true)?,
                },
            }
        }
    }

    // 3. Try default key files — mirrors what the `ssh` binary does when no
    //    -i flag is given. Skips files that don't exist. A locked one is worth a
    //    prompt only without an identity file: ssh(1) would not offer it then.
    if host.identities_only && host.identity_file.is_some() {
        return Ok((
            handle,
            KeyAuth::Rejected {
                encrypted_key,
                load_failure,
            },
        ));
    }
    for key_path in default_key_paths() {
        if key_path.exists() {
            let path_str = key_path.to_string_lossy().into_owned();
            if refused_before(&path_str, &turned_down).await {
                continue;
            }
            // Issue #148: a certificate discovered beside a default identity is
            // used the same way. A configured CertificateFile stays tied to the
            // IdentityFile above — pairing it with an unrelated default key would
            // only burn MaxAuthTries, as ssh(1) does not either.
            match identity::resolve_certificate(None, &path_str) {
                Some(identity::CertificateSource::Discovered(cert_path)) => {
                    match try_cert_auth(
                        &mut handle,
                        &user,
                        &path_str,
                        &cert_path,
                        false,
                        &mut rsa,
                        no_method,
                    )
                    .await
                    {
                        Ok(true) => return Ok((handle, KeyAuth::Accepted)),
                        Ok(false) => {}
                        Err(e) if host.identity_file.is_none() => {
                            note_encrypted(&mut encrypted_key, &mut load_failure, e, false)?
                        }
                        Err(e) => stalled(e)?,
                    }
                }
                _ => match try_key_auth(&mut handle, &user, &path_str, &mut rsa, no_method).await {
                    Ok(true) => return Ok((handle, KeyAuth::Accepted)),
                    Ok(false) => {}
                    Err(e) if host.identity_file.is_none() => {
                        note_encrypted(&mut encrypted_key, &mut load_failure, e, false)?
                    }
                    Err(e) => stalled(e)?,
                },
            }
        }
    }

    Ok((
        handle,
        KeyAuth::Rejected {
            encrypted_key,
            load_failure,
        },
    ))
}

/// Key + certificate login (issue #148): the same key ssh(1) would offer, signed
/// alongside its OpenSSH certificate through russh's `authenticate_openssh_cert`.
/// Passphrase-protected keys work as they do for [`try_key_auth`] — the cached
/// unlock applies — and an unusable *discovered* cert warns and falls back to the
/// plain key. An *explicit* CertificateFile (one the user configured by name) is
/// different: its failure surfaces instead of silently downgrading, so a typo in
/// `hosts.toml` or `~/.ssh/config` cannot turn a cert login into a plain-key one
/// the server may reject after counting attempts.
///
/// Deferred: an end-to-end login against a server that trusts the signing CA.
/// russh's server-side verification setup is heavy for unit scope; discovery and
/// loading are covered by the tests in [`crate::ssh::identity`].
async fn try_cert_auth(
    handle: &mut Handle<KnownHostsHandler>,
    user: &str,
    key_path: &str,
    cert_path: &str,
    explicit: bool,
    rsa: &mut RsaHash,
    no_method: &AtomicBool,
) -> anyhow::Result<bool> {
    // Loading the key and the certificate are both file I/O — one blocking task.
    let path = key_path.to_string();
    let cert = cert_path.to_string();
    let loaded =
        tokio::task::spawn_blocking(move || -> anyhow::Result<(PrivateKey, Certificate)> {
            let key_pair = identity::load_key_pair(&path)?;
            let cert = russh::keys::load_openssh_certificate(&cert)
                .with_context(|| format!("could not load the certificate {cert}"))?;
            Ok((key_pair, cert))
        })
        .await
        // One `?`: the join error is fatal, but the inner load result stays a value —
        // a discovered cert's failure falls back below instead of ending the login.
        .context("spawn_blocking panicked")?;

    let (key_pair, cert) = match loaded {
        Ok(pair) => pair,
        Err(e) if !explicit => {
            tracing::warn!(
                error = %e,
                "the certificate beside the identity file is unusable; falling back to plain key auth"
            );
            return try_key_auth(handle, user, key_path, rsa, no_method).await;
        }
        Err(e) => return Err(e),
    };

    // russh signs file keys itself, so giving up on the wait leaves it free.
    let result = time::timeout(
        AUTH_TIMEOUT,
        handle.authenticate_openssh_cert(user, Arc::new(key_pair), cert),
    )
    .await
    .map_err(|_| Stalled)?
    .context("authenticate_openssh_cert")?;
    note_methods(&result, no_method);
    Ok(result.success())
}
/// Whether the key at `path` is one the server turned down through the agent.
/// Never an RSA key: some agents sign with SHA-1 whatever hash is asked for, and
/// the file key then signs as [`RsaHash`] says.
async fn refused_before(path: &str, turned_down: &[PublicKey]) -> bool {
    if turned_down.is_empty() {
        return false;
    }
    let path = path.to_string();
    tokio::task::spawn_blocking(move || identity::public_key(&path))
        .await
        .ok()
        .flatten()
        // Fingerprint, not whole-key equality: agent keys carry a comment the
        // file-loaded key does not (russh 0.65).
        .is_some_and(|key| {
            let fp = fingerprint(&key);
            !key.algorithm().is_rsa() && turned_down.iter().any(|k| fingerprint(k) == fp)
        })
}

/// The hash an RSA key signs with on one connection: the best the server lists
/// in `server-sig-algs`, else rsa-sha2-256, which more servers take (Dropbear
/// has no rsa-sha2-512). SHA-1 only for a server that lists nothing else, or is
/// too old to list anything, as PuTTY and ssh(1) before 8.8 sign for it. Asked
/// once: a server that lists nothing makes every ask wait a second.
struct RsaHash {
    sigs: RsaSigs,
    /// Once known; `Some(None)` signs with SHA-1.
    hash: Option<Option<HashAlg>>,
}

impl RsaHash {
    fn new(sigs: RsaSigs) -> Self {
        // A server too old for rsa-sha2 sends no server-sig-algs to wait for.
        let hash = (sigs == RsaSigs::Sha1).then_some(None);
        Self { sigs, hash }
    }

    /// `None` for a key that is not RSA, or one signing with SHA-1.
    async fn for_key(
        &mut self,
        handle: &Handle<KnownHostsHandler>,
        key: &PublicKey,
    ) -> Option<HashAlg> {
        if !key.algorithm().is_rsa() {
            return None;
        }
        if self.hash.is_none() {
            let listed = time::timeout(AUTH_TIMEOUT, handle.best_supported_rsa_hash()).await;
            self.hash = Some(match listed.ok().and_then(Result::ok).flatten() {
                Some(Some(hash)) => Some(hash),
                // ssh-rsa alone.
                Some(None) if self.sigs != RsaSigs::Sha2Unlisted => None,
                _ => Some(HashAlg::Sha256),
            });
        }
        self.hash.flatten()
    }
}

/// What a server's version string says about RSA key signatures.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
enum RsaSigs {
    /// Whatever `server-sig-algs` lists.
    #[default]
    AsListed,
    /// OpenSSH before 7.2 or Dropbear before 2020.79: SHA-1 only.
    Sha1,
    /// OpenSSH 7.4 lists only ssh-rsa yet takes rsa-sha2, as ssh(1) knows.
    Sha2Unlisted,
}

fn rsa_sigs(ident: &[u8]) -> RsaSigs {
    let ident = String::from_utf8_lossy(ident);
    let software = ident.splitn(3, '-').nth(2).unwrap_or_default();
    let version = |rest: &str| -> (u32, u32) {
        let mut parts = rest.split(|c: char| !c.is_ascii_digit());
        let major = parts
            .next()
            .and_then(|p| p.parse().ok())
            .unwrap_or(u32::MAX);
        let minor = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        (major, minor)
    };
    if let Some(rest) = software.strip_prefix("OpenSSH_") {
        match version(rest) {
            v if v < (7, 2) => RsaSigs::Sha1,
            (7, 4) => RsaSigs::Sha2Unlisted,
            _ => RsaSigs::AsListed,
        }
    } else if let Some(rest) = software.strip_prefix("dropbear_") {
        if version(rest) < (2020, 79) {
            RsaSigs::Sha1
        } else {
            RsaSigs::AsListed
        }
    } else {
        RsaSigs::AsListed
    }
}

/// Which agent keys a login offers, and in what order.
struct Identities {
    /// The host's own keys, offered first.
    keys: Vec<PublicKey>,
    /// `IdentitiesOnly`: offer no other.
    only: bool,
}

impl Identities {
    /// The agent's keys in the order to offer them; the rest keep the agent's.
    fn order(&self, agent: Vec<PublicKey>) -> Vec<PublicKey> {
        let (mut offers, others): (Vec<_>, Vec<_>) =
            // Match by fingerprint: russh 0.65 keys from the agent carry their
            // comment, file-loaded ones do not, and ssh_key::PublicKey equality
            // includes the comment.
            agent.into_iter().partition(|key| {
                let fp = fingerprint(key);
                self.keys.iter().any(|k| fingerprint(k) == fp)
            });
        if !self.only {
            offers.extend(others);
        }
        offers
    }
}

/// The public keys `host` is set up with: its identity file's, or under
/// `IdentitiesOnly` the default keys', as ssh(1) takes them. File reads, so off
/// the async workers.
async fn host_identities(host: &Host) -> Vec<PublicKey> {
    let paths: Vec<String> = match (&host.identity_file, host.identities_only) {
        (Some(path), _) => vec![path.clone()],
        (None, true) => default_key_paths()
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect(),
        (None, false) => return Vec::new(),
    };
    tokio::task::spawn_blocking(move || {
        paths
            .iter()
            .filter_map(|path| identity::public_key(path))
            .collect()
    })
    .await
    .unwrap_or_default()
}

/// A key the server did not answer for in time: the connection is left in an
/// unknown state, so the login stops here.
#[derive(Debug, thiserror::Error)]
#[error("the SSH server did not answer the login in time")]
struct Stalled;

fn stalled(err: anyhow::Error) -> anyhow::Result<()> {
    if err.is::<Stalled>() {
        return Err(err);
    }
    tracing::debug!(error = %err, "public-key authentication attempt failed");
    Ok(())
}

fn note_encrypted(
    encrypted_key: &mut Option<(String, bool)>,
    load_failure: &mut Option<IdentityError>,
    err: anyhow::Error,
    identity_file: bool,
) -> anyhow::Result<()> {
    match err.downcast_ref::<IdentityError>() {
        Some(IdentityError::Encrypted(path)) => {
            if encrypted_key.is_none() {
                *encrypted_key = Some((path.clone(), identity_file));
            }
            Ok(())
        }
        // Issue #167: a configured identity file that cannot be loaded is a
        // setup problem, not a server verdict — remember it so the login
        // failure can name it. Only the first one counts; ssh(1) stops at the
        // first unreadable key too.
        Some(IdentityError::Load { .. }) if identity_file && load_failure.is_none() => {
            *load_failure = err.downcast::<IdentityError>().ok();
            Ok(())
        }
        _ => stalled(err),
    }
}

/// Returns the standard default SSH private key paths in priority order.
/// FIDO (`id_*_sk`) keys are left out: russh cannot sign with them, so a
/// locked one would ask for a passphrase that could never help.
fn default_key_paths() -> Vec<std::path::PathBuf> {
    let Some(home) = dirs::home_dir() else {
        return vec![];
    };
    let ssh = home.join(".ssh");
    ["id_ed25519", "id_rsa", "id_ecdsa"]
        .iter()
        .map(|name| ssh.join(name))
        .collect()
}

async fn try_key_auth(
    handle: &mut Handle<KnownHostsHandler>,
    user: &str,
    key_path: &str,
    rsa: &mut RsaHash,
    no_method: &AtomicBool,
) -> anyhow::Result<bool> {
    // load_secret_key is synchronous (file I/O) — offload to blocking pool.
    let path = key_path.to_string();
    let key_pair = tokio::task::spawn_blocking(move || identity::load_key_pair(&path))
        .await
        .context("spawn_blocking panicked")??;
    let hash = rsa.for_key(handle, key_pair.public_key()).await;

    // russh signs file keys itself, so giving up on the wait leaves it free.
    let result = time::timeout(
        AUTH_TIMEOUT,
        handle.authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key_pair), hash)),
    )
    .await
    .map_err(|_| Stalled)?
    .context("authenticate_publickey")?;
    note_methods(&result, no_method);
    Ok(result.success())
}

/// Notes a login the server turned down while naming only methods OmnySSH does
/// not have (such as gssapi-with-mic): no password or key can get in then.
fn note_methods(result: &client::AuthResult, no_method: &AtomicBool) {
    use russh::MethodKind::{KeyboardInteractive, Password, PublicKey};
    if let client::AuthResult::Failure {
        remaining_methods, ..
    } = result
    {
        let usable =
            |m: &russh::MethodKind| matches!(m, PublicKey | Password | KeyboardInteractive);
        if !remaining_methods.is_empty() && !remaining_methods.iter().any(usable) {
            no_method.store(true, Ordering::SeqCst);
        }
    }
}

/// How long the SSH agent gets to answer the connect and the key listing. An
/// agent that accepts and never replies must not stall the whole login.
const AGENT_TIMEOUT: Duration = Duration::from_secs(5);

/// How long one agent signature may take. It can wait on the user (a confirm
/// dialog, a PIN, Touch ID).
const SIGN_TIMEOUT: Duration = Duration::from_secs(60);

/// Upper bound on the agent's share of one hop's login, for callers that time
/// the whole connect (so a slow but working agent is not taken for a dead host).
const AGENT_BUDGET: Duration = Duration::from_secs(70);

/// Agent keys whose signature was turned down or timed out, by fingerprint.
/// Background logins skip them, so a confirm dialog the user said no to does
/// not come back every time a poller reconnects.
fn refused_agent_keys() -> MutexGuard<'static, HashSet<String>> {
    static REFUSED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    REFUSED
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// A key's entry in [`refused_agent_keys`]. Some agents never sign with SHA-1,
/// which only old servers ask for, so that refusal is kept apart: other hosts
/// still get the key.
fn refusal_entry(key: &PublicKey, hash: Option<HashAlg>) -> String {
    let fingerprint = fingerprint(key);
    if key.algorithm().is_rsa() && hash.is_none() {
        format!("{fingerprint} ssh-rsa")
    } else {
        fingerprint
    }
}

/// Runs the agent's keys in a task that owns the connection. A caller that gives
/// up mid-signature (a poller restarted, a tunnel stopped) then only detaches;
/// the task itself ends within the signing bound.
///
/// Also returns the keys the server turned down, and the RSA hash if it asked.
async fn agent_login(
    handle: Handle<KnownHostsHandler>,
    user: &str,
    user_started: bool,
    identities: Identities,
    mut rsa: RsaHash,
    no_method: &Arc<AtomicBool>,
) -> anyhow::Result<(Handle<KnownHostsHandler>, bool, Vec<PublicKey>, RsaHash)> {
    let user = user.to_string();
    let no_method = Arc::clone(no_method);
    tokio::spawn(async move {
        let mut handle = handle;
        let mut turned_down = Vec::new();
        let accepted = try_agent_auth(
            &mut handle,
            &user,
            user_started,
            &identities,
            &mut turned_down,
            &mut rsa,
            &no_method,
        )
        .await
        .unwrap_or(false);
        (handle, accepted, turned_down, rsa)
    })
    .await
    .context("SSH agent login failed")
}

async fn try_agent_auth(
    handle: &mut Handle<KnownHostsHandler>,
    user: &str,
    user_started: bool,
    identities: &Identities,
    turned_down: &mut Vec<PublicKey>,
    rsa: &mut RsaHash,
    no_method: &AtomicBool,
) -> anyhow::Result<bool> {
    use russh::keys::agent::AgentIdentity;

    let (agent, listed) = time::timeout(AGENT_TIMEOUT, async {
        let mut agent = connect_agent().await?;
        let listed = agent
            .request_identities()
            .await
            .context("request agent identities")?;
        Ok::<_, anyhow::Error>((agent, listed))
    })
    .await
    .map_err(|_| anyhow!("SSH agent did not answer"))??;
    // Plain keys only: OmnySSH does not log in with certificates.
    let listed = listed
        .into_iter()
        .filter_map(|identity| match identity {
            AgentIdentity::PublicKey { key, .. } => Some(key),
            AgentIdentity::Certificate { .. } => None,
        })
        .collect();

    let stalled = Arc::new(AtomicBool::new(false));
    let mut signer = AgentSigner {
        agent: Some(agent),
        failed: Arc::new(tokio::sync::Notify::new()),
        refused: false,
        stalled: Arc::clone(&stalled),
    };
    for pubkey in identities.order(listed) {
        let hash = rsa.for_key(handle, &pubkey).await;
        if !user_started && refused_agent_keys().contains(&refusal_entry(&pubkey, hash)) {
            continue;
        }
        // Fresh per key: a refusal must not cut the next key's attempt short.
        let failed = Arc::new(tokio::sync::Notify::new());
        signer.failed = Arc::clone(&failed);
        signer.refused = false;
        let result = {
            let attempt =
                handle.authenticate_publickey_with(user, pubkey.clone(), hash, &mut signer);
            tokio::pin!(attempt);
            tokio::select! {
                biased;
                done = &mut attempt => Some(done),
                () = failed.notified() => {
                    // russh got the buffer back unsigned, sent nothing and now
                    // waits for a reply that will not come. Let it finish handing
                    // the buffer over.
                    let _ = time::timeout(Duration::from_millis(100), &mut attempt).await;
                    None
                }
            }
        };
        match result {
            Some(Ok(client::AuthResult::Success)) => return Ok(true),
            // The agent would not sign: the server never turned this key down.
            Some(Ok(result @ client::AuthResult::Failure { .. })) if !signer.refused => {
                note_methods(&result, no_method);
                turned_down.push(pubkey)
            }
            Some(Ok(client::AuthResult::Failure { .. })) => {}
            Some(Err(_)) => {}
            None if stalled.load(Ordering::SeqCst) => {
                tracing::debug!("SSH agent stopped answering; trying other methods");
                return Ok(false);
            }
            // Turned down: the agent is fine, and a later key may sign.
            None => {}
        }
    }
    Ok(false)
}

/// The pipe the OpenSSH agent service listens on; ssh-add reaches it by name.
#[cfg(windows)]
const AGENT_PIPE: &str = r"\\.\pipe\openssh-ssh-agent";

/// The local agent behind a type-erased stream, so one signer serves the unix
/// socket, the Windows named pipe and PuTTY Pageant alike.
type LocalAgent = russh::keys::agent::client::AgentClient<
    Box<dyn russh::keys::agent::client::AgentStream + Send + Unpin>,
>;

#[cfg(unix)]
async fn connect_agent() -> anyhow::Result<LocalAgent> {
    russh::keys::agent::client::AgentClient::connect_env()
        .await
        .map(|agent| agent.dynamic())
        .context("connect to SSH agent")
}

/// On Windows the OpenSSH agent's pipe first — ssh(1) prefers it when both it
/// and Pageant run — then a running PuTTY Pageant.
#[cfg(windows)]
async fn connect_agent() -> anyhow::Result<LocalAgent> {
    use russh::keys::agent::client::AgentClient;
    match AgentClient::connect_named_pipe(AGENT_PIPE).await {
        Ok(agent) => Ok(agent.dynamic()),
        Err(pipe_error) => {
            tracing::debug!(error = %pipe_error, "no OpenSSH agent pipe; trying Pageant");
            AgentClient::connect_pageant()
                .await
                .map(|agent| agent.dynamic())
                .context("connect to SSH agent")
        }
    }
}

/// Signs through the SSH agent without ever leaving russh waiting.
///
/// russh treats a signer error as final for the connection: it keeps waiting
/// for the signature and swallows every later auth request, so one refused or
/// stalled signature hung the login. Handing the buffer back unchanged makes
/// russh send nothing and carry on, and [`try_agent_auth`] moves on to the
/// other methods.
struct AgentSigner {
    agent: Option<LocalAgent>,
    failed: Arc<tokio::sync::Notify>,
    /// The agent did not sign for the current key.
    refused: bool,
    /// Set when a signature timed out: the agent is hung, not just unwilling.
    stalled: Arc<AtomicBool>,
}

impl russh::Signer for AgentSigner {
    type Error = russh::AgentAuthError;

    async fn auth_sign(
        &mut self,
        key: &russh::keys::agent::AgentIdentity,
        hash_alg: Option<HashAlg>,
        to_sign: Vec<u8>,
    ) -> Result<Vec<u8>, Self::Error> {
        let mut signed = None;
        if let Some(agent) = self.agent.as_mut() {
            let request = agent.sign_request(key, hash_alg, to_sign.clone());
            match time::timeout(SIGN_TIMEOUT, request).await {
                Ok(result) => signed = result.ok(),
                // A timed-out request leaves the agent connection mid-reply.
                Err(_) => {
                    self.agent = None;
                    self.stalled.store(true, Ordering::SeqCst);
                }
            }
        }
        let entry = refusal_entry(&key.public_key(), hash_alg);
        match signed {
            Some(data) => {
                refused_agent_keys().remove(&entry);
                Ok(data)
            }
            None => {
                refused_agent_keys().insert(entry);
                self.refused = true;
                self.failed.notify_one();
                Ok(to_sign)
            }
        }
    }
}

/// Password-method login: `Some(verdict)`, or `None` when there is none — the
/// connection went away or the server took too long, and it is not used again.
async fn password_auth(
    handle: &mut Handle<KnownHostsHandler>,
    user: &str,
    password: &str,
) -> Option<bool> {
    // No reply for us to owe here, so giving up on the wait is safe.
    match time::timeout(AUTH_TIMEOUT, handle.authenticate_password(user, password)).await {
        Ok(Ok(result)) if result.success() => Some(true),
        Ok(Ok(_)) if !handle.is_closed() => Some(false),
        _ => None,
    }
}

/// Rounds of server prompts one keyboard-interactive login may take.
const KBD_ROUNDS: usize = 4;

/// How long each keyboard-interactive reply may take; a wrong password makes
/// PAM stall for a few seconds.
const KBD_TIMEOUT: Duration = Duration::from_secs(20);

/// How long a round whose answer was a challenge (#47) may take: verifying a
/// one-time code — a Duo push, an SMS relay — can take tens of seconds where a
/// wrong password only stalls PAM. Kept under sshd's outer `ChallengeResponseTimeout`
/// (120 s), which bounds the exchange server-side.
const KBD_CHALLENGE_TIMEOUT: Duration = Duration::from_secs(90);

/// How a keyboard-interactive login went.
enum Kbd {
    Accepted,
    /// The server was sent the password and did not take it.
    Refused,
    /// The server does not do keyboard-interactive, or not in a way the
    /// password can answer.
    NotOffered,
    /// The server asked for a one-time code or another challenge (#47), which
    /// went unanswered — no frontend to ask, the user cancelled — or was turned
    /// down after being shown.
    WantsCode,
    /// No clean end (timeout, the session died): the connection is not reused.
    Broken,
}

/// Keyboard-interactive login answering the password prompt with `password`,
/// on a connection where it is the first method. Runs in a task that owns the
/// connection, so a caller that gives up only detaches. Hands the connection
/// back unless it broke. `host` names the server for challenge prompts (#47).
async fn kbd_login(conn: Dialed, host: &Host, password: &str) -> (Option<Dialed>, Kbd) {
    let host_name = host.name.clone();
    let login = format!("{}@{}", host.user, host.hostname);
    let (user, password) = (host.user.clone(), password.to_string());
    tokio::spawn(async move {
        let mut conn = conn;
        match kbd_exchange(&mut conn, &host_name, &login, &user, &password).await {
            Kbd::Broken => {
                release(conn.handle).await;
                (None, Kbd::Broken)
            }
            outcome => (Some(conn), outcome),
        }
    })
    .await
    .unwrap_or((None, Kbd::Broken))
}

async fn kbd_exchange(
    conn: &mut Dialed,
    host_name: &str,
    login: &str,
    user: &str,
    password: &str,
) -> Kbd {
    use russh::client::KeyboardInteractiveAuthResponse as Reply;

    let Dialed { handle, link, .. } = conn;
    let mut password = Some(password);
    let mut wants_code = false;
    let mut reply = kbd_wait(
        &mut link.ended,
        handle.authenticate_keyboard_interactive_start(user, None),
    )
    .await;
    for round in 0.. {
        let prompts = match reply {
            Some(Ok(Reply::Success)) => return Kbd::Accepted,
            Some(Ok(Reply::Failure { .. })) if wants_code => return Kbd::WantsCode,
            // Refused only if the password went out; prompts it could not
            // answer (a user name, several fields) are as good as no offer.
            Some(Ok(Reply::Failure { .. })) if password.is_none() => return Kbd::Refused,
            Some(Ok(Reply::Failure { .. })) => return Kbd::NotOffered,
            Some(Ok(Reply::InfoRequest { prompts, .. })) if round <= KBD_ROUNDS => prompts,
            _ => return Kbd::Broken,
        };
        // Always answered: russh waits for the answer and swallows everything
        // else meanwhile. Past the round cap, no answers at all, which makes the
        // server give up. A challenge (#47) goes to the user with the server's
        // own text; that round gets a longer wait, since verifying a one-time
        // code can take tens of seconds where a wrong password only stalls PAM.
        let mut challenge = false;
        let answers = if round < KBD_ROUNDS {
            match challenge_round(&prompts, host_name, login).await {
                Challenge::Answered(answer) => {
                    // A refusal after a challenge shown is about the code, not
                    // the password: report it as such.
                    wants_code = true;
                    challenge = true;
                    vec![answer]
                }
                Challenge::None => kbd_answers(&prompts, &mut password, &mut wants_code),
            }
        } else {
            Vec::new()
        };
        let limit = if challenge {
            KBD_CHALLENGE_TIMEOUT
        } else {
            KBD_TIMEOUT
        };
        reply = kbd_wait_for(
            &mut link.ended,
            limit,
            handle.authenticate_keyboard_interactive_respond(answers),
        )
        .await;
    }
    Kbd::Broken
}

/// A keyboard-interactive step, given up after [`KBD_TIMEOUT`] or as soon as the
/// session ends.
async fn kbd_wait<T>(
    ended: &mut watch::Receiver<()>,
    step: impl Future<Output = Result<T, russh::Error>>,
) -> Option<Result<T, russh::Error>> {
    kbd_wait_for(ended, KBD_TIMEOUT, step).await
}

/// A keyboard-interactive step, given up after `limit` or as soon as the session
/// ends.
async fn kbd_wait_for<T>(
    ended: &mut watch::Receiver<()>,
    limit: Duration,
    step: impl Future<Output = Result<T, russh::Error>>,
) -> Option<Result<T, russh::Error>> {
    tokio::select! {
        reply = time::timeout(limit, step) => reply.ok(),
        _ = ended.changed() => None,
    }
}

/// Drops a connection that may have a server prompt waiting for us, answering
/// it blank first; a prompt arriving later finds nobody to hand it to and ends
/// the session.
async fn release(mut handle: Handle<KnownHostsHandler>) {
    let _ = time::timeout(
        Duration::ZERO,
        handle.authenticate_keyboard_interactive_respond(Vec::new()),
    )
    .await;
}

/// Answers to one round of keyboard-interactive prompts: the password goes, once,
/// to a lone hidden prompt; anything else (a visible question, several fields)
/// gets blanks the server will refuse. A prompt for a one-time code gets a blank
/// too — the password must not end up at a 2FA service — and is noted in
/// `wants_code`.
fn kbd_answers(
    prompts: &[russh::client::Prompt],
    password: &mut Option<&str>,
    wants_code: &mut bool,
) -> Vec<String> {
    match prompts {
        [only] if !only.echo && asks_for_code(&only.prompt) => {
            *wants_code = true;
            vec![String::new()]
        }
        [only] if !only.echo => vec![password.take().unwrap_or_default().to_string()],
        _ => vec![String::new(); prompts.len()],
    }
}

/// Whether a prompt asks for a one-time code rather than the password. A deny
/// list, so "Password:" in any language still gets the password. Whole words
/// only, and never from a `user@host` (OpenSSH puts one in front): a user or
/// host name is no hint.
fn asks_for_code(prompt: &str) -> bool {
    let prompt = prompt.to_lowercase();
    let words: Vec<&str> = prompt
        .split_whitespace()
        .filter(|chunk| !chunk.contains('@'))
        .flat_map(|chunk| chunk.split(|c: char| !c.is_alphanumeric()))
        .filter(|w| !w.is_empty())
        .collect();
    words.windows(2).any(|pair| pair == ["one", "time"])
        || words.iter().any(|word| {
            matches!(
                *word,
                "code" | "token" | "otp" | "passcode" | "2fa" | "yubikey" | "duo" | "pin"
            ) || word.starts_with("verif")
        })
}

/// How a keyboard-interactive challenge round (#47) went.
enum Challenge {
    /// The user answered; send this to the server.
    Answered(String),
    /// Nothing to ask, or the answer was cancelled: fall back to turning the
    /// challenge down as before.
    None,
}

/// A round whose only prompt classifies as a code/challenge (#47) is asked of
/// the user with the server's own text, verbatim; whatever else (a password
/// prompt, several fields) is left to [`kbd_answers`].
async fn challenge_round(
    prompts: &[russh::client::Prompt],
    host_name: &str,
    login: &str,
) -> Challenge {
    match prompts {
        [only] if asks_for_code(&only.prompt) => {
            match password::ask_challenge(host_name, login, &only.prompt, only.echo).await {
                Ok(answer) => Challenge::Answered(answer),
                Err(_) => Challenge::None,
            }
        }
        _ => Challenge::None,
    }
}

// ---------------------------------------------------------------------------
// Output collection
// ---------------------------------------------------------------------------

async fn collect_output(
    channel: &mut russh::Channel<russh::client::Msg>,
) -> anyhow::Result<(String, Option<u32>)> {
    let mut buf = Vec::new();
    let mut exit_status = None;
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Data { ref data }) => {
                buf.extend_from_slice(data);
            }
            Some(ChannelMsg::ExtendedData { .. }) => {
                // stderr — discard to avoid corrupting stdout-only parser input
            }
            Some(ChannelMsg::ExitStatus { exit_status: code }) => {
                // Record it but keep reading: trailing stdout may still arrive
                // before the channel is closed.
                exit_status = Some(code);
            }
            Some(ChannelMsg::Eof) => {
                // Continue reading — ExitStatus may arrive after Eof.
            }
            Some(ChannelMsg::Close) | None => break,
            _ => {}
        }
    }
    // Use .lines() semantics: replace \r\n → \n for cross-platform safety.
    let raw = String::from_utf8_lossy(&buf);
    let normalised: String = raw.lines().flat_map(|l| [l, "\n"]).collect();
    Ok((normalised, exit_status))
}

/// The result of a streamed command execution ([`SshSession::exec_stream`]).
#[derive(Debug)]
pub struct StreamOutcome {
    /// All stdout seen — the same text `run_command` would return for the same
    /// command run to completion.
    pub stdout: String,
    /// The remote exit status, if it arrived before the stream ended.
    pub exit_status: Option<u32>,
    /// True when the caller's cancel flag stopped the read early — a stop is a
    /// normal outcome, not an error.
    pub stopped: bool,
}

/// Completes when `cancel` is set; polled at 250 ms so a stop lands promptly even
/// while no SSH message arrives. Never completes otherwise — `tokio::select!`
/// simply drops it once the channel side wins the race.
async fn wait_for_cancel(cancel: &AtomicBool) {
    loop {
        time::sleep(Duration::from_millis(250)).await;
        if cancel.load(Ordering::Relaxed) {
            return;
        }
    }
}

/// Splits a byte stream into complete lines as chunks arrive (issue #153). Bytes
/// are buffered until a newline completes their line, so a multi-byte UTF-8 code
/// point split across chunks decodes correctly — a continuation byte never
/// equals `\n`, so a chunk boundary can only fall between whole characters.
#[derive(Default)]
pub(crate) struct LineSplitter {
    pending: Vec<u8>,
}

impl LineSplitter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one chunk; returns the lines it completed (newline stripped, a trailing
    /// `\r` dropped for CRLF safety). A chunk with no newline yields no lines.
    pub fn push(&mut self, data: &[u8]) -> Vec<String> {
        self.pending.extend_from_slice(data);
        let mut lines = Vec::new();
        while let Some(pos) = self.pending.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.pending.drain(..=pos).collect();
            line.pop(); // the '\n'
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            lines.push(String::from_utf8_lossy(&line).into_owned());
        }
        lines
    }

    /// The trailing partial line once the stream ends — `None` when the stream ended
    /// on a newline or produced nothing at all. A lone trailing `\r` is dropped for
    /// display safety (`collect_output` would keep it; this one character aside, the
    /// streamed text matches).
    pub fn finish(&mut self) -> Option<String> {
        if self.pending.is_empty() {
            return None;
        }
        let mut rest = std::mem::take(&mut self.pending);
        if rest.last() == Some(&b'\r') {
            rest.pop();
        }
        Some(String::from_utf8_lossy(&rest).into_owned())
    }
}

#[cfg(test)]
mod line_splitter_tests {
    use super::LineSplitter;

    #[test]
    fn complete_lines_come_out_as_they_complete() {
        let mut splitter = LineSplitter::new();
        assert_eq!(splitter.push(b"one\ntwo\n"), vec!["one", "two"]);
        assert_eq!(splitter.finish(), None);
    }

    #[test]
    fn a_line_split_across_chunks_waits_for_its_newline() {
        let mut splitter = LineSplitter::new();
        assert_eq!(splitter.push(b"ab"), Vec::<String>::new());
        assert_eq!(splitter.push(b"cd\n"), vec!["abcd"]);
    }

    #[test]
    fn crlf_line_endings_are_trimmed() {
        let mut splitter = LineSplitter::new();
        assert_eq!(splitter.push(b"a\r\nb\r\n"), vec!["a", "b"]);
    }

    #[test]
    fn a_trailing_partial_line_survives_finish() {
        let mut splitter = LineSplitter::new();
        assert_eq!(splitter.push(b"x\npar"), vec!["x"]);
        assert_eq!(splitter.finish(), Some("par".to_string()));
    }

    #[test]
    fn finish_is_none_on_a_clean_stream() {
        let mut splitter = LineSplitter::new();
        assert_eq!(splitter.push(b"x\n"), vec!["x"]);
        assert_eq!(splitter.finish(), None);
    }

    #[test]
    fn a_multi_byte_code_point_split_across_chunks_decodes_once_the_line_completes() {
        let mut splitter = LineSplitter::new();
        // "héllo\n" — cut between é's two bytes.
        let bytes = "héllo\n".as_bytes();
        let split_at = 3; // 'h' is 1 byte, é is 2: the cut lands mid-é
        assert_eq!(splitter.push(&bytes[..split_at]), Vec::<String>::new());
        assert_eq!(splitter.push(&bytes[split_at..]), vec!["héllo"]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Issue #167: an identity file that cannot load must be remembered and
    // surfaced, not swallowed into "no key was accepted".
    #[test]
    fn a_load_failure_of_the_identity_file_is_remembered() {
        let mut encrypted_key = None;
        let mut load_failure = None;
        let err = anyhow::Error::from(IdentityError::Load {
            path: String::from("/keys/id_ed25519"),
            source: anyhow::anyhow!("Permission denied (os error 13)"),
        });
        note_encrypted(&mut encrypted_key, &mut load_failure, err, true).expect("not fatal");
        match load_failure {
            Some(IdentityError::Load { path, .. }) => {
                assert_eq!(path, "/keys/id_ed25519");
            }
            other => panic!("expected a Load error, got {other:?}"),
        }
        // An encrypted key is still routed to the passphrase prompt.
        assert!(encrypted_key.is_none());
    }

    #[test]
    fn a_default_key_load_failure_stays_swallowed() {
        let mut encrypted_key = None;
        let mut load_failure = None;
        let err = anyhow::Error::from(IdentityError::Load {
            path: String::from("/home/u/.ssh/id_rsa"),
            source: anyhow::anyhow!("invalid format"),
        });
        // identity_file=false: ssh(1) skips unreadable default keys silently.
        note_encrypted(&mut encrypted_key, &mut load_failure, err, false).expect("not fatal");
        assert!(load_failure.is_none());
    }

    #[test]
    fn a_load_failure_message_names_the_path_and_reason() {
        let e = KeyLoadFailed::new(
            "/keys/id_ed25519",
            &anyhow::anyhow!("Permission denied (os error 13)"),
        );
        assert_eq!(
            e.to_string(),
            "SSH key could not be loaded from /keys/id_ed25519: Permission denied (os error 13)"
        );
    }

    #[test]
    fn a_locked_key_stays_recognisable_through_a_jump_host() {
        let locked = anyhow::Error::from(PassphraseRequired::new(
            String::from("/k/id"),
            "root@10.0.0.5:22",
        ));
        let hop = at_hop(locked, String::from("ProxyJump via 'bastion' failed"));
        assert_eq!(passphrase_required(&hop), Some("/k/id"));
        assert_eq!(waiting_login(&hop), Some("root@10.0.0.5:22"));
        assert!(!is_refused(&hop));
        assert_eq!(
            hop.to_string(),
            "ProxyJump via 'bastion' failed: SSH key requires a passphrase: /k/id"
        );
    }

    /// The fall-through rule (#60): only connect-level failures — TCP refused or
    /// unreachable, or the connect deadline — move to the next declared address.
    /// Host-key mismatches and credential refusals are answers from a server and
    /// surface immediately; the last address never falls through.
    #[test]
    fn only_connect_level_failures_fall_through_to_the_next_address() {
        let total = 2;

        // A refused TCP peer: fall through, in declared order.
        let peer_refused = anyhow::Error::from(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "connection refused",
        ));
        assert!(falls_through(total, 0, &peer_refused));

        // The connect deadline: fall through.
        assert!(falls_through(total, 0, &ConnectTimeout.into()));

        // A host-key mismatch (MITM) surfaces immediately…
        let mitm = anyhow::Error::from(Refused(String::from("server key mismatch")));
        assert!(!is_connect_level(&mitm));
        assert!(!falls_through(total, 0, &mitm));

        // …and so does an authentication failure.
        let auth = anyhow!("SSH authentication failed for web");
        assert!(!falls_through(total, 0, &auth));

        // A locked key and a missing password are decisions, not reachability.
        let locked = anyhow::Error::from(PassphraseRequired::new(
            String::from("/k/id"),
            "root@10.0.0.5:22",
        ));
        assert!(!falls_through(total, 0, &locked));

        // The last address never falls through, whatever failed.
        assert!(!falls_through(total, 1, &peer_refused));
    }

    /// Socket failures arrive wrapped by russh and flattened by `at_hop`; the
    /// inner `io::Error` stays recognisable for the fallback decision (#60).
    #[test]
    fn a_socket_failure_wrapped_by_russh_is_connect_level() {
        let io = std::io::Error::new(std::io::ErrorKind::HostUnreachable, "no route to host");
        let wrapped = anyhow::Error::from(russh::Error::IO(io)).context("SSH connection failed");
        assert!(is_connect_level(&wrapped));

        // An algorithm mismatch is a server answer, not a dead address.
        let algo = anyhow!("SSH connection failed: no common key exchange method");
        assert!(!is_connect_level(&algo));
    }

    /// The per-address swap touches only the dial address (#60).
    #[test]
    fn address_host_swaps_only_the_address() {
        let host = Host {
            name: String::from("gw"),
            hostname: String::from("gw.example.com"),
            addresses: vec![String::from("203.0.113.10")],
            ..Host::default()
        };
        let candidate = address_host(&host, "203.0.113.10");
        assert_eq!(candidate.hostname, "203.0.113.10");
        assert_eq!(candidate.name, "gw");
        // The logical host is untouched by the swap.
        assert_eq!(host.hostname, "gw.example.com");
    }

    #[test]
    fn a_missing_password_stays_recognisable_through_a_jump_host() {
        let missing = anyhow::Error::from(NoPassword::new("root@10.0.0.5:22", "db"));
        let hop = at_hop(missing, String::from("connecting via 'bastion' failed"));
        assert_eq!(no_password(&hop), Some("root@10.0.0.5:22"));
        assert_eq!(waiting_login(&hop), Some("root@10.0.0.5:22"));
        assert!(!is_refused(&hop));
        // Frontends cut at the first ':'; the reason must come before it.
        assert!(!NoPassword::new("k", "db").to_string().contains(':'));
    }

    #[test]
    fn a_password_is_remembered_per_login_and_bastion() {
        let host = |name: &str, user: &str, hostname: &str| Host {
            name: name.to_string(),
            user: user.to_string(),
            hostname: hostname.to_string(),
            ..Host::default()
        };
        let db = host("db", "root", "10.0.0.5");
        let via_a = [host("a", "ops", "a.example.com")];
        let via_b = [host("b", "ops", "b.example.com")];
        assert_ne!(login_key(&db, &via_a), login_key(&db, &via_b));
        assert_ne!(login_key(&db, &[]), login_key(&db, &via_a));
        assert_ne!(
            login_key(&db, &[]),
            login_key(&host("db", "admin", "10.0.0.5"), &[])
        );
    }

    fn prompt(text: &str, echo: bool) -> russh::client::Prompt {
        russh::client::Prompt {
            prompt: text.to_string(),
            echo,
        }
    }

    #[test]
    fn the_password_answers_one_hidden_prompt_only() {
        let (mut password, mut code) = (Some("secret"), false);
        let hidden = [prompt("Password: ", false)];
        assert_eq!(kbd_answers(&hidden, &mut password, &mut code), ["secret"]);
        // A second ask (a retry) must not get it again.
        assert_eq!(kbd_answers(&hidden, &mut password, &mut code), [""]);
        assert!(!code);
    }

    #[test]
    fn other_prompts_are_answered_blank() {
        let (mut password, mut code) = (Some("secret"), false);
        assert!(kbd_answers(&[], &mut password, &mut code).is_empty());
        assert_eq!(
            kbd_answers(&[prompt("Username: ", true)], &mut password, &mut code),
            [""]
        );
        let two = [prompt("Password: ", false), prompt("Code: ", false)];
        assert_eq!(kbd_answers(&two, &mut password, &mut code), ["", ""]);
        assert_eq!(
            password,
            Some("secret"),
            "never spent on a prompt it did not answer"
        );
    }

    #[test]
    fn a_code_prompt_never_gets_the_password() {
        for text in [
            "Verification code: ",
            "Enter PASSCODE:",
            "One-time password (OATH) for `root':",
            "Duo two-factor login",
            "PIN: ",
        ] {
            let (mut password, mut code) = (Some("secret"), false);
            assert_eq!(
                kbd_answers(&[prompt(text, false)], &mut password, &mut code),
                [""],
                "{text}"
            );
            assert!(code, "{text}");
        }
        // Localised password prompts still get it.
        for text in [
            "Password: ",
            "Passwort: ",
            "Contraseña: ",
            "(root@udm) Password:",
            "(vscode@gitcode) Password:",
            "Password for duo-admin@host:",
        ] {
            let (mut password, mut code) = (Some("secret"), false);
            assert_eq!(
                kbd_answers(&[prompt(text, false)], &mut password, &mut code),
                ["secret"],
                "{text}"
            );
        }
    }

    #[test]
    fn a_locked_key_is_found_under_added_context() {
        let e = anyhow::Error::from(PassphraseRequired::new(String::from("/k/id"), "k"))
            .context("SFTP SSH connect");
        assert_eq!(passphrase_required(&e), Some("/k/id"));
    }

    // Some agents sign with SHA-1 whatever is asked for, so an RSA key the server
    // turned down through the agent is still worth offering from its file.
    #[tokio::test]
    async fn only_a_non_rsa_key_refused_through_the_agent_is_skipped() {
        use russh::keys::ssh_key::LineEnding;
        let dir = tempfile::tempdir().expect("tempdir");
        let mut rng = russh::keys::key::safe_rng();
        let rsa = russh::keys::ssh_key::private::RsaKeypair::random(&mut rng, 2048).expect("rsa");
        let keys = [
            ("id_rsa", russh::keys::PrivateKey::from(rsa)),
            (
                "id_ed25519",
                russh::keys::PrivateKey::random(&mut rng, russh::keys::Algorithm::Ed25519)
                    .expect("ed25519"),
            ),
        ];
        for (name, key) in &keys {
            let path = dir.path().join(name);
            key.write_openssh_file(&path, LineEnding::LF)
                .expect("write key");
            let path = path.to_string_lossy().into_owned();
            let turned_down = [key.public_key().clone()];
            let skipped = refused_before(&path, &turned_down).await;
            assert_eq!(skipped, *name == "id_ed25519", "{name}");
        }
    }

    #[test]
    fn only_an_unreachable_host_hints_at_local_network_access() {
        use std::io::{Error, ErrorKind};

        let others = [
            Error::from(ErrorKind::ConnectionRefused),
            Error::from(ErrorKind::TimedOut),
            Error::from(ErrorKind::NetworkUnreachable),
        ];
        for e in others {
            assert_eq!(dial_error(&e), e.to_string());
        }
        let (_, link) = known_hosts_handler(&Host::default(), false);
        let refused = link.connect_error(russh::Error::IO(ErrorKind::ConnectionRefused.into()));
        assert_eq!(
            format!("{refused:#}"),
            format!(
                "SSH connection failed: {}",
                Error::from(ErrorKind::ConnectionRefused)
            )
        );

        #[cfg(target_os = "macos")]
        {
            // EHOSTUNREACH, what a Local Network refusal comes back as.
            let e = Error::from_raw_os_error(65);
            let message = dial_error(&e);
            assert!(
                message.starts_with("No route to host (os error 65); "),
                "{message}"
            );
            assert!(
                message.contains("Privacy & Security > Local Network"),
                "{message}"
            );
            assert!(message.contains("this app or its terminal"), "{message}");
            assert!(!message.contains(':'), "{message}");
            // EHOSTDOWN is a host that is off.
            let down = Error::from_raw_os_error(64);
            assert_eq!(dial_error(&down), down.to_string());
            // The dial of an SSH connection says it too, after the reason.
            let e = link.connect_error(russh::Error::IO(e));
            assert_eq!(
                format!("{e:#}"),
                format!("SSH connection failed: {message}")
            );
        }
        #[cfg(not(target_os = "macos"))]
        {
            let e = Error::from(ErrorKind::HostUnreachable);
            assert_eq!(dial_error(&e), e.to_string());
        }
    }

    #[test]
    fn a_missing_algorithm_is_named_with_the_offer() {
        let offer = [String::from("aes128-gcm@openssh.com")];
        assert_eq!(
            no_common_algorithm(&russh::AlgorithmKind::Cipher, &offer),
            "SSH connection failed: no common cipher; the server offers aes128-gcm@openssh.com"
        );
        assert_eq!(
            no_common_algorithm(&russh::AlgorithmKind::Mac, &[]),
            "SSH connection failed: no common MAC"
        );
    }

    #[test]
    fn only_servers_before_rsa_sha2_sign_with_sha1() {
        for old in [
            "SSH-2.0-OpenSSH_5.3",
            "SSH-2.0-OpenSSH_6.6.1p1 Ubuntu-2ubuntu2",
            "SSH-2.0-OpenSSH_7.1",
            "SSH-2.0-dropbear_2019.78",
        ] {
            assert_eq!(rsa_sigs(old.as_bytes()), RsaSigs::Sha1, "{old}");
        }
        for new in [
            "SSH-2.0-OpenSSH_7.2",
            "SSH-2.0-OpenSSH_7.5",
            "SSH-2.0-OpenSSH_10.2p1 Ubuntu-2ubuntu3.6",
            "SSH-2.0-dropbear_2020.79",
            "SSH-2.0-Go",
            "SSH-2.0-OpenSSH_for_Windows_9.5",
            "garbage",
        ] {
            assert_eq!(rsa_sigs(new.as_bytes()), RsaSigs::AsListed, "{new}");
        }
        assert_eq!(
            rsa_sigs(b"SSH-2.0-OpenSSH_7.4p1 Debian-10+deb9u7"),
            RsaSigs::Sha2Unlisted
        );
    }

    #[test]
    fn the_quoted_offer_is_cleaned_and_bounded() {
        let offer = [
            "ecdh-sha2-nistp256",
            "ext-info-s",
            "kex-strict-s-v00@openssh.com",
            "odd\u{1b}[2J: name\n",
        ]
        .map(String::from);
        let message = no_common_algorithm(&russh::AlgorithmKind::Kex, &offer);
        assert_eq!(
            message,
            "SSH connection failed: no common key exchange method; \
             the server offers ecdh-sha2-nistp256, odd2Jname"
        );

        let long = vec!["x".repeat(100); 10];
        let message = no_common_algorithm(&russh::AlgorithmKind::Key, &long);
        assert!(message.len() < 100 + OFFER_MAX, "{message}");
        assert!(message.ends_with(", ..."), "{message}");
        assert_eq!(message.matches(':').count(), 1, "{message}");

        let huge = [String::from("y").repeat(10_000)];
        let message = no_common_algorithm(&russh::AlgorithmKind::Key, &huge);
        assert!(message.len() < 100 + OFFER_MAX, "{message}");
    }
}
