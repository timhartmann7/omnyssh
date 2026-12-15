//! Dynamic port forwarding — the `ssh -D` / `DynamicForward` model.
//!
//! Each dynamic forward is a local SOCKS5 proxy on `127.0.0.1:<port>`. Every
//! CONNECT through one rides its own `direct-tcpip` channel over the host's SSH
//! connection, so the server resolves the target — as [`crate::ssh::tunnel`]'s
//! fixed forwards do. The listeners bind before the first dial and are held
//! until the tunnel stops; they only serve while the connection is up.

use std::future::poll_fn;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time;

use crate::ssh::session::SshConnection;
use crate::ssh::tunnel::{pump, LIVENESS_CHECK};

// ---------------------------------------------------------------------------
// The wire (RFC 1928)
// ---------------------------------------------------------------------------

/// The SOCKS version both sides speak.
const VERSION: u8 = 0x05;
/// The only method offered: no authentication, as ssh's `-D` does by default.
const NO_AUTH: u8 = 0x00;
/// Greeting reply when no offered method is one this proxy speaks.
const METHOD_NO_ACCEPTABLE: u8 = 0xFF;

/// CONNECT — the only command this proxy carries.
const CMD_CONNECT: u8 = 0x01;
/// Reply codes, as the request reply carries them.
const REP_SUCCESS: u8 = 0x00;
const REP_GENERAL_FAILURE: u8 = 0x01;
const REP_CONNECTION_REFUSED: u8 = 0x05;
const REP_COMMAND_NOT_SUPPORTED: u8 = 0x07;
const REP_ADDRESS_TYPE_NOT_SUPPORTED: u8 = 0x08;

/// Address types a CONNECT may carry.
const ATYP_V4: u8 = 0x01;
const ATYP_DOMAIN: u8 = 0x03;
const ATYP_V6: u8 = 0x04;

// ---------------------------------------------------------------------------
// Parsing — pure, so the tests need no network
// ---------------------------------------------------------------------------

/// Why a request could not be parsed. Every case ends the connection quietly,
/// as a malformed client deserves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Malformed {
    /// The peer stopped sending mid-message.
    Truncated,
    /// An address type this proxy does not speak.
    AddressType(u8),
    /// A domain that is not valid UTF-8.
    InvalidDomain,
}

/// Where a CONNECT wants to go, as the wire encodes it. A domain goes through
/// to the server untouched, so the server resolves DNS — as ssh does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Target {
    /// An IPv4 address, four bytes as they arrive.
    V4([u8; 4]),
    /// A hostname for the server to resolve.
    Domain(String),
    /// An IPv6 address, sixteen bytes as they arrive.
    V6([u8; 16]),
}

/// A parsed CONNECT: where to go and on which port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Request {
    pub target: Target,
    pub port: u16,
}

/// What a parsed request asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Parsed {
    /// CONNECT to [`Request::target`] on [`Request::port`].
    Connect(Request),
    /// Any other command — UDP ASSOCIATE among them; this proxy carries none.
    Unsupported(u8),
}

/// Parses a whole request, starting at its command byte.
fn parse_request(bytes: &[u8]) -> Result<Parsed, Malformed> {
    let (&command, rest) = bytes.split_first().ok_or(Malformed::Truncated)?;
    if command != CMD_CONNECT {
        return Ok(Parsed::Unsupported(command));
    }
    let (&atyp, rest) = rest.split_first().ok_or(Malformed::Truncated)?;
    match atyp {
        ATYP_V4 => {
            let (address, rest) = take::<4>(rest)?;
            let (port, _) = take_port(rest)?;
            Ok(Parsed::Connect(Request {
                target: Target::V4(address),
                port,
            }))
        }
        ATYP_V6 => {
            let (address, rest) = take::<16>(rest)?;
            let (port, _) = take_port(rest)?;
            Ok(Parsed::Connect(Request {
                target: Target::V6(address),
                port,
            }))
        }
        ATYP_DOMAIN => {
            let (&len, rest) = rest.split_first().ok_or(Malformed::Truncated)?;
            let (domain, rest) = take_bytes(usize::from(len), rest)?;
            let (port, _) = take_port(rest)?;
            let domain = String::from_utf8(domain).map_err(|_| Malformed::InvalidDomain)?;
            Ok(Parsed::Connect(Request {
                target: Target::Domain(domain),
                port,
            }))
        }
        other => Err(Malformed::AddressType(other)),
    }
}

/// The next `N` bytes, or a truncation.
fn take<const N: usize>(bytes: &[u8]) -> Result<([u8; N], &[u8]), Malformed> {
    if bytes.len() < N {
        return Err(Malformed::Truncated);
    }
    let (head, rest) = bytes.split_at(N);
    Ok((head.try_into().expect("length checked"), rest))
}

/// The next `len` bytes, or a truncation.
fn take_bytes(len: usize, bytes: &[u8]) -> Result<(Vec<u8>, &[u8]), Malformed> {
    if bytes.len() < len {
        return Err(Malformed::Truncated);
    }
    let (head, rest) = bytes.split_at(len);
    Ok((head.to_vec(), rest))
}

/// The big-endian port that follows an address.
fn take_port(bytes: &[u8]) -> Result<(u16, &[u8]), Malformed> {
    if bytes.len() < 2 {
        return Err(Malformed::Truncated);
    }
    Ok((u16::from_be_bytes([bytes[0], bytes[1]]), &bytes[2..]))
}

/// Whether the greeting offers a method this proxy speaks.
fn accepts(methods: &[u8]) -> bool {
    methods.contains(&NO_AUTH)
}

/// The two-byte greeting reply: the chosen method, or none acceptable.
fn method_reply(chosen: bool) -> [u8; 2] {
    [
        VERSION,
        if chosen {
            NO_AUTH
        } else {
            METHOD_NO_ACCEPTABLE
        },
    ]
}

/// The ten-byte reply that follows a request: version, code, reserved, and a
/// bind address of `0.0.0.0:0`, as ssh sends it.
fn reply(rep: u8) -> [u8; 10] {
    let mut bytes = [0u8; 10];
    bytes[0] = VERSION;
    bytes[1] = rep;
    bytes[3] = ATYP_V4;
    bytes
}

// ---------------------------------------------------------------------------
// Serving
// ---------------------------------------------------------------------------

/// Binds one SOCKS listener per port, or none: a tunnel missing one of its
/// ports would look up while quietly not serving it.
pub(crate) async fn bind_all(ports: &[u16]) -> Result<Vec<TcpListener>, String> {
    let mut bound = Vec::with_capacity(ports.len());
    for &port in ports {
        // Loopback only, always: a SOCKS proxy relays to arbitrary targets and
        // must never be reachable from outside the machine — anyone who could
        // reach it could route traffic through the SSH connection.
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let listener = TcpListener::bind(address)
            .await
            .map_err(|e| format!("cannot listen on {address}: {e}"))?;
        bound.push(listener);
    }
    Ok(bound)
}

/// Serves the SOCKS listeners over `conn`, the way [`crate::ssh::tunnel`]'s
/// forward loop serves its fixed forwards. The returned handle ends the service
/// when aborted or dropped — which is what the tunnel does when the connection
/// goes down; every per-connection task dies with it, since their channels do.
pub(crate) fn serve(conn: Arc<SshConnection>, listeners: Arc<[TcpListener]>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut streams = JoinSet::new();
        let mut liveness = time::interval(LIVENESS_CHECK);
        loop {
            tokio::select! {
                accepted = accept(&listeners) => match accepted {
                    Ok((socket, peer)) => {
                        streams.spawn(connection(Arc::clone(&conn), socket, peer));
                    }
                    // Per-connection trouble such as a full file table; the
                    // listener itself is fine, so back off briefly instead of
                    // spinning.
                    Err(e) => {
                        tracing::warn!(error = %e, "accepting a SOCKS connection failed");
                        time::sleep(Duration::from_millis(100)).await;
                    }
                },
                _ = liveness.tick() => {
                    if conn.is_closed() {
                        return;
                    }
                }
                Some(_) = streams.join_next() => {}
            }
        }
    })
}

/// The next connection on any listener.
async fn accept(listeners: &[TcpListener]) -> io::Result<(TcpStream, SocketAddr)> {
    poll_fn(|cx| {
        for socket in listeners {
            if let Poll::Ready(accepted) = socket.poll_accept(cx) {
                return Poll::Ready(accepted);
            }
        }
        Poll::Pending
    })
    .await
}

/// One SOCKS5 connection: handshake, then the pipe over its own channel.
async fn connection(conn: Arc<SshConnection>, socket: TcpStream, peer: SocketAddr) {
    if let Err(e) = socks5(conn, socket, peer).await {
        tracing::debug!(error = %e, "SOCKS5 connection ended");
    }
}

/// Speaks SOCKS5 with one client and carries its CONNECT over `conn`.
/// Consumes whatever else the client already sent, then lets the close ride a clean
/// FIN. Closing a socket whose receive queue still holds unread bytes makes Windows
/// send an RST — and an RST destroys data the peer has not read yet, swallowing the
/// refusal reply this proxy just wrote (the Linux stack delivers it before the FIN,
/// so the flaw only showed on windows-latest CI). The client stops sending once it
/// holds the reply, so a short idle timeout ends the drain.
async fn drain_before_close(socket: &mut TcpStream) {
    let mut buf = [0u8; 512];
    loop {
        // Plain `read`, not `read_buf`: the bytes-crate `BufMut` resolution in this
        // tree keeps refusing both arrays and slices — draining wants no generics.
        match time::timeout(Duration::from_millis(250), socket.read(&mut buf)).await {
            Ok(Ok(0)) | Ok(Err(_)) => return,
            Ok(Ok(_)) => {}
            Err(_) => return, // timed out: the client is waiting for the reply
        }
    }
}

/// Speaks SOCKS5 with one client and carries its CONNECT over `conn`.
async fn socks5(
    conn: Arc<SshConnection>,
    mut socket: TcpStream,
    peer: SocketAddr,
) -> io::Result<()> {
    // Greeting: version, method count, methods.
    let mut header = [0u8; 2];
    socket.read_exact(&mut header).await?;
    if header[0] != VERSION {
        return Ok(()); // a version this proxy cannot speak; close quietly
    }
    let mut methods = vec![0u8; usize::from(header[1])];
    socket.read_exact(&mut methods).await?;
    let chosen = accepts(&methods);
    socket.write_all(&method_reply(chosen)).await?;
    if !chosen {
        return Ok(()); // nothing in common; the client hangs up on 0xFF
    }

    // The command first, so an unsupported one is refused before its body.
    let mut command = [0u8; 1];
    socket.read_exact(&mut command).await?;
    if command[0] != CMD_CONNECT {
        socket.write_all(&reply(REP_COMMAND_NOT_SUPPORTED)).await?;
        drain_before_close(&mut socket).await;
        return Ok(());
    }
    let mut atyp = [0u8; 1];
    socket.read_exact(&mut atyp).await?;

    // Read the address and port in full, then parse the whole request at once —
    // the parsing stays pure and testable off the wire.
    let mut request = vec![command[0], atyp[0]];
    match atyp[0] {
        ATYP_V4 => request.extend_from_slice(&read(&mut socket, 4).await?),
        ATYP_V6 => request.extend_from_slice(&read(&mut socket, 16).await?),
        ATYP_DOMAIN => {
            let mut len = [0u8; 1];
            socket.read_exact(&mut len).await?;
            request.push(len[0]);
            request.extend_from_slice(&read(&mut socket, usize::from(len[0])).await?);
        }
        _other => {
            socket
                .write_all(&reply(REP_ADDRESS_TYPE_NOT_SUPPORTED))
                .await?;
            return Ok(());
        }
    }
    let mut port = [0u8; 2];
    socket.read_exact(&mut port).await?;
    request.extend_from_slice(&port);

    let parsed = match parse_request(&request) {
        Ok(Parsed::Connect(request)) => request,
        // Unreachable after the checks above; a client that still confused us
        // gets a quiet close, as a malformed request deserves.
        _ => return Ok(()),
    };

    // The originator is the SOCKS client's real peer, as ssh reports it — and a
    // domain goes through untouched so the server resolves DNS.
    let (host, target_port) = match parsed.target {
        Target::V4(ip) => (Ipv4Addr::from(ip).to_string(), parsed.port),
        Target::V6(ip) => (Ipv6Addr::from(ip).to_string(), parsed.port),
        Target::Domain(domain) => (domain, parsed.port),
    };
    let mut channel = match conn
        .channel_open_direct_tcpip(
            &host,
            u32::from(target_port),
            peer.ip().to_string(),
            u32::from(peer.port()),
        )
        .await
    {
        Ok(channel) => channel,
        Err(e) => {
            // The connection itself failing is an internal problem; a server
            // that will not open the channel — target unreachable, forwarding
            // forbidden — is a refusal, as ssh maps it.
            let rep = if conn.is_closed() {
                REP_GENERAL_FAILURE
            } else {
                REP_CONNECTION_REFUSED
            };
            tracing::debug!(error = %e, host, target_port, "SOCKS5 CONNECT could not be opened");
            socket.write_all(&reply(rep)).await?;
            return Ok(());
        }
    };
    socket.write_all(&reply(REP_SUCCESS)).await?;
    if let Err(e) = pump(socket, &mut channel).await {
        tracing::debug!(error = %e, "SOCKS5 connection ended");
    }
    // A channel does not close when dropped: without this, every CONNECT would
    // hold its channel, and the server's socket to the target, until the tunnel
    // itself went down.
    let _ = channel.close().await;
    Ok(())
}

/// Exactly `len` more bytes from the wire.
async fn read(socket: &mut TcpStream, len: usize) -> io::Result<Vec<u8>> {
    let mut buf = vec![0u8; len];
    socket.read_exact(&mut buf).await?;
    Ok(buf)
}

// ---------------------------------------------------------------------------
// Tests — the wire alone; no network needed
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connect_with_an_ipv4_target_parses() {
        // CONNECT 127.0.0.1:80.
        let bytes = [0x01, 0x01, 127, 0, 0, 1, 0x00, 0x50];
        assert_eq!(
            parse_request(&bytes),
            Ok(Parsed::Connect(Request {
                target: Target::V4([127, 0, 0, 1]),
                port: 80,
            }))
        );
    }

    #[test]
    fn a_connect_with_a_domain_target_parses() {
        // CONNECT example.org:8080.
        let mut bytes = vec![0x01, 0x03, 11];
        bytes.extend_from_slice(b"example.org");
        bytes.extend_from_slice(&8080u16.to_be_bytes());
        assert_eq!(
            parse_request(&bytes),
            Ok(Parsed::Connect(Request {
                target: Target::Domain(String::from("example.org")),
                port: 8080,
            }))
        );
    }

    #[test]
    fn a_connect_with_an_ipv6_target_parses() {
        // CONNECT [fe80::1]:22.
        let mut bytes = vec![0x01, 0x04];
        bytes.extend_from_slice(&[0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
        bytes.extend_from_slice(&22u16.to_be_bytes());
        let mut expected = [0u8; 16];
        expected[0] = 0xfe;
        expected[1] = 0x80;
        expected[15] = 1;
        assert_eq!(
            parse_request(&bytes),
            Ok(Parsed::Connect(Request {
                target: Target::V6(expected),
                port: 22,
            }))
        );
    }

    #[test]
    fn udp_associate_is_unsupported() {
        // The command alone decides; the body never matters.
        let bytes = [0x02, 0x01, 0, 0, 0, 0, 0, 0];
        assert_eq!(parse_request(&bytes), Ok(Parsed::Unsupported(0x02)));
    }

    #[test]
    fn a_greeting_without_a_spoken_method_gets_no_acceptable() {
        assert!(!accepts(&[0x02]));
        assert!(accepts(&[0x02, NO_AUTH]));
        assert_eq!(method_reply(false), [VERSION, METHOD_NO_ACCEPTABLE]);
        assert_eq!(method_reply(true), [VERSION, NO_AUTH]);
    }

    #[test]
    fn the_replies_have_the_rfc_shape() {
        assert_eq!(
            reply(REP_SUCCESS),
            [0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(reply(REP_COMMAND_NOT_SUPPORTED)[1], 0x07);
    }

    #[test]
    fn truncated_requests_error_cleanly() {
        assert_eq!(parse_request(&[]), Err(Malformed::Truncated));
        assert_eq!(parse_request(&[0x01]), Err(Malformed::Truncated)); // no address type
        assert_eq!(
            parse_request(&[0x01, 0x01, 127, 0, 0]),
            Err(Malformed::Truncated)
        ); // v4 cut short
        assert_eq!(parse_request(&[0x01, 0x03, 5]), Err(Malformed::Truncated)); // domain claims five
        assert_eq!(
            parse_request(&[0x01, 0x03, 2, b'a']),
            Err(Malformed::Truncated) // domain and port never arrive
        );
    }

    #[test]
    fn an_unknown_address_type_is_reported() {
        assert_eq!(
            parse_request(&[0x01, 0x09]),
            Err(Malformed::AddressType(0x09))
        );
    }

    #[test]
    fn a_non_utf8_domain_is_rejected() {
        let bytes = [0x01, 0x03, 2, 0xFF, 0xFE, 0x00, 0x50];
        assert_eq!(parse_request(&bytes), Err(Malformed::InvalidDomain));
    }
}
