//! Dynamic port forwarding end to end, against an in-process SSH server.
//!
//! The server takes one password and opens `direct-tcpip` channels to loopback
//! targets, so a SOCKS client here speaks the real protocol over a real tunnel:
//! handshake, CONNECT, channel traffic — without a system `sshd`.

use std::sync::{Once, OnceLock};
use std::time::Duration;

use russh::keys::{Algorithm, PrivateKey};
use russh::server::{self, Auth, ChannelOpenHandle, Msg, Session};
use russh::Channel;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

use valkyriessh_core::event::CoreEvent;
use valkyriessh_core::ssh::client::Host;
use valkyriessh_core::ssh::tunnel::{TunnelManager, TunnelStatus};

const PASSWORD: &str = "dynamic-test";

/// Keeps trust-on-first-use off the real `~/.ssh/known_hosts`, and the local
/// agent's keys out of the login.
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

/// Serializes the test bodies: they allocate ephemeral ports in overlapping
/// windows, and two concurrent tests can be handed the same port before either
/// uses it. One test at a time keeps each window to itself.
async fn serial() -> tokio::sync::MutexGuard<'static, ()> {
    static SERIAL: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    SERIAL
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

// ---------------------------------------------------------------------------
// SSH server
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct TestServer;

impl server::Handler for TestServer {
    type Error = russh::Error;

    async fn auth_password(&mut self, _user: &str, password: &str) -> Result<Auth, Self::Error> {
        Ok(if password == PASSWORD {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    /// Every key is turned down, as the tunnel only knows passwords here.
    async fn auth_publickey(
        &mut self,
        _user: &str,
        _key: russh::server::VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        Ok(Auth::reject())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host_to_connect: &str,
        port_to_connect: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        // Like sshd, refuse the channel when the target does not answer.
        let target = format!("{host_to_connect}:{port_to_connect}");
        let Ok(mut socket) = TcpStream::connect(target).await else {
            return Ok(());
        };
        reply.accept().await;
        tokio::spawn(async move {
            let mut stream = channel.into_stream();
            let _ = tokio::io::copy_bidirectional(&mut socket, &mut stream).await;
        });
        Ok(())
    }
}

/// A fresh Ed25519 key.
fn ed25519() -> PrivateKey {
    PrivateKey::random(&mut russh::keys::key::safe_rng(), Algorithm::Ed25519).expect("ed25519 key")
}

async fn ssh_server() -> u16 {
    let key = ed25519();
    let config = std::sync::Arc::new(server::Config {
        keys: vec![key],
        auth_rejection_time: Duration::ZERO,
        auth_rejection_time_initial: Some(Duration::ZERO),
        ..Default::default()
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let _ = server::run_stream(std::sync::Arc::clone(&config), socket, TestServer).await;
        }
    });
    port
}

/// A target service that echoes back whatever it is sent, prefixed with `tag`.
async fn echo_service(tag: &'static str) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 256];
                while let Ok(n) = socket.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let reply = [tag.as_bytes(), &buf[..n]].concat();
                    if socket.write_all(&reply).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    port
}

/// A loopback port nothing listens on right now.
async fn free_port() -> u16 {
    let probe = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    probe.local_addr().expect("addr").port()
}

// ---------------------------------------------------------------------------
// The tunnel side
// ---------------------------------------------------------------------------

fn host(name: &str, ssh_port: u16, socks_port: u16) -> Host {
    Host {
        name: name.to_string(),
        hostname: String::from("127.0.0.1"),
        user: String::from("tester"),
        port: ssh_port,
        password: Some(PASSWORD.to_string()),
        dynamic_forwards: vec![socks_port],
        ..Host::default()
    }
}

/// Starts the tunnel and waits until it reports itself up.
async fn tunnel_up(
    name: &str,
    ssh_port: u16,
    socks_port: u16,
) -> (TunnelManager, mpsc::Receiver<CoreEvent>) {
    let (tx, mut rx) = mpsc::channel(64);
    let mut manager = TunnelManager::new(tx);
    manager.start(host(name, ssh_port, socks_port));
    loop {
        let event = tokio::time::timeout(Duration::from_secs(30), rx.recv())
            .await
            .expect("a status within 30s")
            .expect("the manager is alive");
        if let CoreEvent::TunnelStatusChanged(changed, TunnelStatus::Up) = event {
            if changed == name {
                return (manager, rx);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The SOCKS5 client side — hand-built bytes, the real protocol
// ---------------------------------------------------------------------------

/// Speaks the greeting and checks that no-auth was accepted.
async fn socks_greeting(socket: &mut TcpStream) {
    socket
        .write_all(&[0x05, 0x01, 0x00])
        .await
        .expect("greeting");
    let mut reply = [0u8; 2];
    socket.read_exact(&mut reply).await.expect("method reply");
    assert_eq!(reply, [0x05, 0x00], "no-auth should be accepted");
}

/// CONNECTs to `target:tport` as a domain and returns once it is granted.
async fn socks_connect(socket: &mut TcpStream, target: &str, tport: u16) {
    let mut request = vec![0x01, 0x03, target.len() as u8];
    request.extend_from_slice(target.as_bytes());
    request.extend_from_slice(&tport.to_be_bytes());
    socket.write_all(&request).await.expect("request");
    let mut reply = [0u8; 10];
    socket.read_exact(&mut reply).await.expect("CONNECT reply");
    assert_eq!(reply[1], 0x00, "CONNECT should be granted");
}

/// Sends a UDP ASSOCIATE request and returns its reply code.
async fn socks_udp_associate(socket: &mut TcpStream) -> u8 {
    socket
        .write_all(&[0x02, 0x01, 0, 0, 0, 0, 0, 0])
        .await
        .expect("request");
    let mut reply = [0u8; 10];
    socket
        .read_exact(&mut reply)
        .await
        .expect("ASSOCIATE reply");
    reply[1]
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_dynamic_forward_proxies_and_serves_a_second_connection() {
    let _serial = serial().await;
    isolate_home();
    let ssh_port = ssh_server().await;
    let echo_port = echo_service("echo:").await;
    let socks_port = free_port().await;
    let (manager, _rx) = tunnel_up("dyn", ssh_port, socks_port).await;

    // The first CONNECT round-trips through the SSH connection to the echo.
    let mut socket = TcpStream::connect(("127.0.0.1", socks_port))
        .await
        .expect("connect");
    socks_greeting(&mut socket).await;
    socks_connect(&mut socket, "127.0.0.1", echo_port).await;
    socket.write_all(b"hello").await.expect("write");
    let mut buf = [0u8; 10]; // "echo:" + "hello"
    socket.read_exact(&mut buf).await.expect("read");
    assert_eq!(&buf, b"echo:hello");

    // A second connection on the same port works after the first is done.
    let mut second = TcpStream::connect(("127.0.0.1", socks_port))
        .await
        .expect("connect");
    socks_greeting(&mut second).await;
    socks_connect(&mut second, "127.0.0.1", echo_port).await;
    second.write_all(b"again").await.expect("write");
    let mut buf = [0u8; 10]; // "echo:" + "again"
    second.read_exact(&mut buf).await.expect("read");
    assert_eq!(&buf, b"echo:again");

    manager.shutdown();
}

#[tokio::test]
async fn udp_associate_is_refused_with_command_not_supported() {
    let _serial = serial().await;
    isolate_home();
    let ssh_port = ssh_server().await;
    let socks_port = free_port().await;
    let (manager, _rx) = tunnel_up("dyn", ssh_port, socks_port).await;

    let mut socket = TcpStream::connect(("127.0.0.1", socks_port))
        .await
        .expect("connect");
    socks_greeting(&mut socket).await;
    assert_eq!(
        socks_udp_associate(&mut socket).await,
        0x07,
        "UDP ASSOCIATE should be refused"
    );

    manager.shutdown();
}
