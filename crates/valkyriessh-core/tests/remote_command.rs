//! Per-host remote command and forced TTY (issue #163), end to end against an
//! in-process SSH server that records what each session channel requests: a host
//! with `remote_command` must see `pty-request` **before** `exec-request` (the
//! `ssh -t host 'cmd'` shape — never a bare exec without the TTY), while a plain
//! host still gets its interactive shell, and the metrics/probe exec path in
//! `session.rs` is untouched by all of it.

use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use russh::keys::{Algorithm, PrivateKey};
use russh::server::{self, Auth, ChannelOpenHandle, Msg, Session};
use russh::{Channel, ChannelId, Pty};
use tokio::net::TcpListener;

use valkyriessh_core::event::CoreEvent;
use valkyriessh_core::ssh::client::Host;
use valkyriessh_core::ssh::pty::PtyManager;
use valkyriessh_core::ssh::session::SshSession;

const PASSWORD: &str = "remote-command-test";

/// Keeps trust-on-first-use off the real `~/.ssh`, and the local agent's keys
/// out of the login.
fn isolate_home() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let home = tempfile::tempdir().expect("tempdir").keep();
        std::env::set_var("HOME", &home);
        std::env::set_var("USERPROFILE", &home);
        std::env::remove_var("SSH_AUTH_SOCK");
        let (hk_tx, mut hk_rx) = tokio::sync::mpsc::channel(32);
        valkyriessh_core::ssh::host_key::register_prompter(hk_tx);
        std::thread::spawn(move || {
            while let Some(evt) = hk_rx.blocking_recv() {
                if let CoreEvent::HostKeyVerificationRequired { request_id, .. } = evt {
                    let _ = valkyriessh_core::ssh::host_key::answer(
                        request_id,
                        valkyriessh_core::ssh::host_key::HostKeyDecision::TrustAndSave,
                    );
                }
            }
        });
    });
}

/// Records every channel-level request a session makes, in order.
#[derive(Clone)]
struct Recorder {
    events: Arc<Mutex<Vec<String>>>,
}

impl Recorder {
    fn record(&self, event: impl Into<String>) {
        self.events.lock().expect("events lock").push(event.into());
    }
}

impl server::Handler for Recorder {
    type Error = russh::Error;

    async fn auth_password(&mut self, _user: &str, password: &str) -> Result<Auth, Self::Error> {
        Ok(if password == PASSWORD {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn channel_open_session(
        &mut self,
        _channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        _channel: ChannelId,
        _term: &str,
        _col_width: u32,
        _row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(Pty, u32)],
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.record("pty-request");
        Ok(())
    }

    async fn shell_request(
        &mut self,
        _channel: ChannelId,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.record("shell-request");
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.record(format!("exec-request {}", String::from_utf8_lossy(data)));
        // Finish the way a real server does so output-collecting callers
        // (`run_command`) complete instead of hanging on a live channel.
        session.data(channel, b"ok\n".to_vec())?;
        session.exit_status_request(channel, 0)?;
        session.eof(channel)?;
        session.close(channel)?;
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.data(channel, data.to_vec())?;
        Ok(())
    }
}

/// Serves on a loopback port; every connection shares the caller's event log.
async fn serve(events: Arc<Mutex<Vec<String>>>) -> std::net::SocketAddr {
    let key = PrivateKey::random(&mut russh::keys::key::safe_rng(), Algorithm::Ed25519)
        .expect("host key");
    let config = Arc::new(server::Config {
        keys: vec![key],
        window_size: 24 * 1024,
        auth_rejection_time: Duration::ZERO,
        auth_rejection_time_initial: Some(Duration::ZERO),
        ..Default::default()
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let _ = server::run_stream(
                Arc::clone(&config),
                socket,
                Recorder {
                    events: Arc::clone(&events),
                },
            )
            .await;
        }
    });
    addr
}

fn test_host(addr: std::net::SocketAddr) -> Host {
    Host {
        name: String::from("kiosk"),
        hostname: addr.ip().to_string(),
        port: addr.port(),
        user: String::from("tester"),
        password: Some(PASSWORD.to_string()),
        ..Host::default()
    }
}

/// Waits until `pred` holds on the event log, or panics with what was seen.
async fn wait_until(events: &Arc<Mutex<Vec<String>>>, pred: impl Fn(&[String]) -> bool) {
    for _ in 0..500 {
        // Scoped so the guard is provably dropped before the sleep's await —
        // clippy's await-holder lint rejects a manual `drop` in the loop body.
        let matched = {
            let log = events.lock().expect("events lock");
            pred(&log)
        };
        if matched {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!(
        "condition never met; events so far: {:?}",
        events.lock().expect("events lock")
    );
}

/// A host with a remote command gets the command **on** a PTY: `pty-request`
/// first, then `exec-request` with the verbatim command — and no shell.
#[tokio::test]
async fn a_remote_command_runs_on_a_forced_tty() {
    isolate_home();
    let events = Arc::new(Mutex::new(Vec::new()));
    let addr = serve(Arc::clone(&events)).await;
    let host = Host {
        remote_command: Some(String::from("/bin/sh -l")),
        force_tty: true,
        ..test_host(addr)
    };

    let (tx, mut _events) = tokio::sync::mpsc::channel(64);
    let mut ptys = PtyManager::new();
    let id = ptys.open(&host, 80, 24, tx).expect("open");

    wait_until(&events, |log| {
        log.iter().any(|e| e.starts_with("exec-request"))
    })
    .await;
    assert_eq!(
        *events.lock().expect("events lock"),
        vec![
            String::from("pty-request"),
            String::from("exec-request /bin/sh -l")
        ],
        "the command must run on a PTY it requested first, with no shell"
    );

    ptys.close(id);
}

/// Without a remote command the interactive shell is unchanged: `pty-request`
/// then `shell-request`, and never an exec.
#[tokio::test]
async fn a_plain_host_still_gets_its_shell() {
    isolate_home();
    let events = Arc::new(Mutex::new(Vec::new()));
    let addr = serve(Arc::clone(&events)).await;

    let (tx, mut _events) = tokio::sync::mpsc::channel(64);
    let mut ptys = PtyManager::new();
    let id = ptys.open(&test_host(addr), 80, 24, tx).expect("open");

    wait_until(&events, |log| log.iter().any(|e| e == "shell-request")).await;
    assert_eq!(
        *events.lock().expect("events lock"),
        vec![String::from("pty-request"), String::from("shell-request")],
        "the plain login shell must be untouched by issue #163"
    );

    ptys.close(id);
}

/// A whitespace-only command counts as unset: the tab gets a shell, not an
/// instant-exit session running nothing.
#[tokio::test]
async fn a_blank_remote_command_falls_back_to_the_shell() {
    isolate_home();
    let events = Arc::new(Mutex::new(Vec::new()));
    let addr = serve(Arc::clone(&events)).await;
    let host = Host {
        remote_command: Some(String::from("   ")),
        ..test_host(addr)
    };

    let (tx, mut _events) = tokio::sync::mpsc::channel(64);
    let mut ptys = PtyManager::new();
    let id = ptys.open(&host, 80, 24, tx).expect("open");

    wait_until(&events, |log| log.iter().any(|e| e == "shell-request")).await;
    assert_eq!(
        *events.lock().expect("events lock"),
        vec![String::from("pty-request"), String::from("shell-request")]
    );

    ptys.close(id);
}

/// Regression pin: the metrics/probe exec path (`SshSession::run_command`) still
/// opens a plain channel and execs — no PTY, no shell — exactly as before.
#[tokio::test]
async fn the_metrics_exec_path_is_unchanged() {
    isolate_home();
    let events = Arc::new(Mutex::new(Vec::new()));
    let addr = serve(Arc::clone(&events)).await;
    // Even a host configured with a remote command: metrics must not pick it up.
    let host = Host {
        remote_command: Some(String::from("/bin/sh -l")),
        force_tty: true,
        ..test_host(addr)
    };

    let session = SshSession::connect(&host).await.expect("connect");
    let output = session.run_command("uname -a").await.expect("run_command");

    assert_eq!(output.trim(), "ok");
    assert_eq!(
        *events.lock().expect("events lock"),
        vec![String::from("exec-request uname -a")],
        "the exec path must stay a bare exec with no PTY and no shell"
    );
}
