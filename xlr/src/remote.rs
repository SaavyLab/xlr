//! The xlr wire protocol: one JSON request and one JSON response, each a
//! single line, per mutually authenticated TLS connection.

use crate::{
    identity::{Fingerprint, Identity, pairing_code},
    tls::{self, PinnedServer},
    trust::{Peers, Role},
};
use rustls::{ClientConnection, ServerConnection, StreamOwned, pki_types::ServerName};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv6Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

pub const DEFAULT_PORT: u16 = 7373;
const MAX_REQUEST: u64 = 64 * 1024;
const MAX_RESPONSE: u64 = 16 * 1024 * 1024;
const MAX_CONCURRENT_CONNECTIONS: usize = 16;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const IO_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "method", rename_all = "kebab-case")]
pub enum Request {
    /// Introduces the client; answers with its role, or starts pairing.
    Hello {
        name: String,
        /// Set by `xlr pair`: the port the client itself serves on, so the
        /// host can add it back once approved when `serve_address` is absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        serve_port: Option<u16>,
        /// Set by `xlr pair` when the client has a stable advertised address
        /// (from `--advertise` or `[host] address`), preferred over the raw
        /// socket IP.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        serve_address: Option<String>,
    },
    /// This host's view of its hardware.
    Status,
    /// Change one Dante receiver subscription (requires `control` role).
    Route {
        receiver: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        #[serde(default)]
        dry_run: bool,
    },
    /// Change this host's default PipeWire sink or source (requires `control` role).
    PipewireDefault {
        target: String,
        #[serde(default)]
        dry_run: bool,
    },
    /// Revert the most recent unreverted journal entry on this host (requires `control` role).
    Undo {
        #[serde(default)]
        dry_run: bool,
    },
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Response {
    /// The answering host's own name (`[host] name`), on every response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RemoteError>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RemoteError {
    /// `pairing-required`, `forbidden`, `bad-request`, or `failed`.
    pub kind: String,
    pub message: String,
    /// The pairing code, with `pairing-required`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

impl Response {
    fn ok(result: Value) -> Self {
        Self {
            host: None,
            result: Some(result),
            error: None,
        }
    }

    fn error(kind: &str, message: impl Into<String>, code: Option<String>) -> Self {
        Self {
            host: None,
            result: None,
            error: Some(RemoteError {
                kind: kind.to_owned(),
                message: message.into(),
                code,
            }),
        }
    }
}

/// Adds `port` when `address` has none.
pub fn with_port(address: &str, port: u16) -> String {
    if address.parse::<Ipv6Addr>().is_ok() {
        return format!("[{address}]:{port}");
    }
    let has_port = address.rsplit_once(':').is_some_and(|(host, candidate)| {
        !host.is_empty() && !host.ends_with(':') && candidate.parse::<u16>().is_ok()
    });
    if has_port {
        address.to_owned()
    } else {
        format!("{address}:{port}")
    }
}

/// Adds the default port when `address` has none.
pub fn with_default_port(address: &str) -> String {
    with_port(address, DEFAULT_PORT)
}

/// Validates a host or `host:port` string and attaches `default_port` if
/// no port was supplied.
pub fn validate_address(address: &str, default_port: u16) -> Result<String, String> {
    let trimmed = address.trim();
    if trimmed.is_empty()
        || trimmed.len() > 253
        || trimmed
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(format!(
            "invalid address `{address}`: must be a non-empty host or host:port without whitespace"
        ));
    }
    Ok(with_port(trimmed, default_port))
}

/// Sends one request. Returns the response and the fingerprint the host
/// presented (which equals `pinned` whenever `pinned` is given).
pub fn call(
    identity: &Identity,
    address: &str,
    pinned: Option<Fingerprint>,
    request: &Request,
) -> Result<(Response, Fingerprint), String> {
    let address = with_default_port(address);
    let socket = address
        .to_socket_addrs()
        .map_err(|error| format!("{address}: {error}"))?
        .next()
        .ok_or_else(|| format!("{address}: no address"))?;
    let tcp = TcpStream::connect_timeout(&socket, CONNECT_TIMEOUT)
        .map_err(|error| format!("{address}: {error}"))?;
    tcp.set_read_timeout(Some(IO_TIMEOUT)).ok();
    tcp.set_write_timeout(Some(IO_TIMEOUT)).ok();
    let verifier = PinnedServer::new(pinned);
    let config =
        tls::client_config(identity, verifier.clone()).map_err(|error| error.to_string())?;
    let connection =
        ClientConnection::new(config, ServerName::try_from("xlr").expect("valid name"))
            .map_err(|error| error.to_string())?;
    let mut stream = StreamOwned::new(connection, tcp);

    let fail = |error: io::Error| format!("{address}: {error}");
    let mut line = serde_json::to_vec(request).expect("requests serialize");
    line.push(b'\n');
    stream.write_all(&line).map_err(fail)?;
    stream.flush().map_err(fail)?;
    let mut body = Vec::new();
    match Read::by_ref(&mut stream)
        .take(MAX_RESPONSE)
        .read_to_end(&mut body)
    {
        Ok(_) => {}
        // A peer that closes without close_notify after a full response.
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof && !body.is_empty() => {}
        Err(error) => return Err(fail(error)),
    }
    let seen = verifier
        .seen()
        .ok_or_else(|| format!("{address}: no certificate presented"))?;
    let response = serde_json::from_slice(&body)
        .map_err(|error| format!("{address}: malformed response: {error}"))?;
    Ok((response, seen))
}

/// Callback for `Role::Control` mutations; receives the request and an audit
/// actor string (`peer:<short-fingerprint>`).
pub type ControlHandler = Box<dyn Fn(&Request, &str) -> Result<Value, String> + Send + Sync>;

/// What a running server needs to answer requests.
pub struct Server {
    pub home: PathBuf,
    pub identity: Identity,
    /// Answers `Status`. Called with the local hardware lock held.
    pub status: Box<dyn Fn() -> Result<Value, String> + Send + Sync>,
    /// Answers `Route`, `PipewireDefault`, and `Undo`. Called with the local
    /// hardware lock held only when the peer has `Role::Control`.
    pub control: Option<ControlHandler>,
}

/// Accepts connections forever, bounding concurrent handler threads.
pub fn serve(listen: SocketAddr, server: Server) -> Result<(), String> {
    let listener = TcpListener::bind(listen).map_err(|error| format!("{listen}: {error}"))?;
    serve_listener(listener, server)
}

/// Serves on an already-bound listener.
pub fn serve_listener(listener: TcpListener, server: Server) -> Result<(), String> {
    let listen = listener
        .local_addr()
        .map_err(|error| format!("local_addr: {error}"))?;
    let config = tls::server_config(&server.identity).map_err(|error| error.to_string())?;
    let server = Arc::new(server);
    let hardware = Arc::new(Mutex::new(()));
    let active = Arc::new(ActiveConnections::new(MAX_CONCURRENT_CONNECTIONS));
    eprintln!(
        "xlr serve: listening on {listen} as {}",
        server.identity.fingerprint.short()
    );
    for tcp in listener.incoming() {
        let Ok(tcp) = tcp else { continue };
        let peer = tcp
            .peer_addr()
            .map_or_else(|_| "?".to_owned(), |addr| addr.to_string());
        let Some(slot) = active.try_acquire() else {
            eprintln!("xlr serve: rejecting {peer}: too many concurrent connections");
            continue;
        };
        let (config, server, hardware) = (config.clone(), server.clone(), hardware.clone());
        thread::spawn(move || {
            let _slot = slot;
            if let Err(error) = handle(tcp, config, &server, &hardware) {
                eprintln!("xlr serve: {peer}: {error}");
            }
        });
    }
    Ok(())
}

struct ActiveConnections {
    count: AtomicUsize,
    limit: usize,
}

struct ConnectionSlot {
    active: Arc<ActiveConnections>,
}

impl ActiveConnections {
    fn new(limit: usize) -> Self {
        Self {
            count: AtomicUsize::new(0),
            limit,
        }
    }

    fn try_acquire(self: &Arc<Self>) -> Option<ConnectionSlot> {
        let mut current = self.count.load(Ordering::Acquire);
        loop {
            if current >= self.limit {
                return None;
            }
            match self.count.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Some(ConnectionSlot {
                        active: Arc::clone(self),
                    });
                }
                Err(actual) => current = actual,
            }
        }
    }

    #[cfg(test)]
    fn current(&self) -> usize {
        self.count.load(Ordering::Acquire)
    }
}

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        self.active.count.fetch_sub(1, Ordering::AcqRel);
    }
}

fn handle(
    tcp: TcpStream,
    config: Arc<rustls::ServerConfig>,
    server: &Server,
    hardware: &Mutex<()>,
) -> Result<(), String> {
    let peer_ip = tcp.peer_addr().ok().map(|address| address.ip());
    tcp.set_read_timeout(Some(HANDSHAKE_TIMEOUT)).ok();
    tcp.set_write_timeout(Some(HANDSHAKE_TIMEOUT)).ok();
    let connection = ServerConnection::new(config).map_err(|error| error.to_string())?;
    let mut stream = StreamOwned::new(connection, tcp);
    while stream.conn.is_handshaking() {
        stream
            .conn
            .complete_io(&mut stream.sock)
            .map_err(|error| format!("handshake: {error}"))?;
    }
    let client = stream
        .conn
        .peer_certificates()
        .and_then(|certificates| certificates.first())
        .map(|certificate| Fingerprint::of(certificate))
        .ok_or("no client certificate")?;

    let mut line = String::new();
    BufReader::new(Read::by_ref(&mut stream).take(MAX_REQUEST))
        .read_line(&mut line)
        .map_err(|error| error.to_string())?;
    stream.sock.set_read_timeout(Some(IO_TIMEOUT)).ok();
    stream.sock.set_write_timeout(Some(IO_TIMEOUT)).ok();
    let mut response = match serde_json::from_str::<Request>(&line) {
        Err(error) => Response::error("bad-request", error.to_string(), None),
        Ok(request) => respond(&request, &client, peer_ip, server, hardware),
    };
    response.host = Some(hostname());
    eprintln!(
        "xlr serve: {} {} -> {}",
        client.short(),
        line.trim(),
        response
            .error
            .as_ref()
            .map_or("ok", |error| error.kind.as_str())
    );
    let mut body = serde_json::to_vec(&response).expect("responses serialize");
    body.push(b'\n');
    stream.write_all(&body).map_err(|error| error.to_string())?;
    stream.conn.send_close_notify();
    stream.flush().map_err(|error| error.to_string())
}

fn respond(
    request: &Request,
    client: &Fingerprint,
    peer_ip: Option<std::net::IpAddr>,
    server: &Server,
    hardware: &Mutex<()>,
) -> Response {
    let existing_role = match Peers::load(&server.home) {
        Ok(peers) => peers.role(client),
        Err(error) => return Response::error("failed", error, None),
    };
    let role = match existing_role {
        Some(role) => role,
        None => {
            let (name, address) = match request {
                Request::Hello {
                    name,
                    serve_port,
                    serve_address,
                } => {
                    let advertised = match serve_address {
                        Some(raw) => {
                            match validate_address(raw, serve_port.unwrap_or(DEFAULT_PORT)) {
                                Ok(valid) => Some(valid),
                                Err(error) => return Response::error("bad-request", error, None),
                            }
                        }
                        None => serve_port
                            .zip(peer_ip)
                            .map(|(port, ip)| SocketAddr::new(ip, port).to_string()),
                    };
                    (name.as_str(), advertised)
                }
                Request::Status
                | Request::Route { .. }
                | Request::PipewireDefault { .. }
                | Request::Undo { .. } => ("", None),
            };
            let code = pairing_code(&server.identity.fingerprint, client);
            match Peers::update(&server.home, |peers| {
                if let Some(role) = peers.role(client) {
                    return Ok(Some(role));
                }
                peers.request(client, name, code.clone(), address);
                Ok(None)
            }) {
                Ok(Some(role)) => role,
                Ok(None) => {
                    return Response::error(
                        "pairing-required",
                        format!(
                            "not paired yet; approve on this host with `xlr peers approve {}`",
                            code.replace(' ', "")
                        ),
                        Some(code),
                    );
                }
                Err(error) => return Response::error("failed", error, None),
            }
        }
    };
    match request {
        Request::Hello { .. } => Response::ok(serde_json::json!({ "role": role })),
        Request::Status => match role {
            Role::Read | Role::Control => {
                let _guard = hardware.lock().expect("not poisoned");
                match (server.status)() {
                    Ok(value) => Response::ok(value),
                    Err(error) => Response::error("failed", error, None),
                }
            }
        },
        Request::Route { .. } | Request::PipewireDefault { .. } | Request::Undo { .. } => {
            if role != Role::Control {
                return Response::error(
                    "forbidden",
                    "control role required; grant on this host with `xlr peers role <peer> control`",
                    None,
                );
            }
            let Some(handler) = &server.control else {
                return Response::error(
                    "failed",
                    "control requests are not enabled on this server",
                    None,
                );
            };
            let actor = format!("peer:{}", client.short());
            let _guard = hardware.lock().expect("not poisoned");
            match handler(request, &actor) {
                Ok(value) => Response::ok(value),
                Err(error) => Response::error("failed", error, None),
            }
        }
    }
}

/// This machine's name as other hosts will see it.
pub fn hostname() -> String {
    crate::config::host_name()
}

/// The xlr home, or an error explaining how to set one.
pub fn home() -> Result<PathBuf, String> {
    crate::config::home().ok_or_else(|| "cannot determine the xlr home; set XLR_HOME".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_port_is_added_only_when_missing() {
        assert_eq!(with_default_port("mac-mini"), "mac-mini:7373");
        assert_eq!(with_default_port("10.0.0.2:9000"), "10.0.0.2:9000");
        assert_eq!(with_default_port("10.0.0.2"), "10.0.0.2:7373");
        assert_eq!(with_default_port("::1"), "[::1]:7373");
        assert_eq!(with_default_port("[::1]:9000"), "[::1]:9000");
    }

    #[test]
    fn requests_have_a_stable_wire_shape() {
        assert_eq!(
            serde_json::to_string(&Request::Hello {
                name: "desk".to_owned(),
                serve_port: None,
                serve_address: None,
            })
            .unwrap(),
            r#"{"method":"hello","name":"desk"}"#
        );
        assert_eq!(
            serde_json::to_string(&Request::Hello {
                name: "desk".to_owned(),
                serve_port: None,
                serve_address: Some("desktop.taildc0632.ts.net:7373".to_owned()),
            })
            .unwrap(),
            r#"{"method":"hello","name":"desk","serve_address":"desktop.taildc0632.ts.net:7373"}"#
        );
        assert_eq!(
            serde_json::to_string(&Request::Status).unwrap(),
            r#"{"method":"status"}"#
        );
    }

    #[test]
    fn connection_slots_enforce_limit_and_release_on_drop() {
        let active = Arc::new(ActiveConnections::new(2));
        let first = active.try_acquire().expect("slot 1");
        let second = active.try_acquire().expect("slot 2");
        assert!(active.try_acquire().is_none());
        assert_eq!(active.current(), 2);
        drop(first);
        assert_eq!(active.current(), 1);
        let third = active.try_acquire().expect("slot 3");
        assert_eq!(active.current(), 2);
        drop((second, third));
        assert_eq!(active.current(), 0);
    }

    #[test]
    fn pairing_then_approval_over_real_tls() {
        let base = std::env::temp_dir().join(format!("xlr-remote-test-{}", std::process::id()));
        let (server_home, client_home) = (base.join("server"), base.join("client"));
        let server_identity = Identity::load_or_create(&server_home).unwrap();
        let server_fingerprint = server_identity.fingerprint.clone();
        let client = Identity::load_or_create(&client_home).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let home = server_home.clone();
        thread::spawn(move || {
            serve_listener(
                listener,
                Server {
                    home,
                    identity: server_identity,
                    status: Box::new(|| Ok(serde_json::json!({ "hello": "world" }))),
                    control: Some(Box::new(|request, actor| {
                        Ok(serde_json::json!({ "actor": actor, "request": request }))
                    })),
                },
            )
        });
        let connect = |pinned: Option<Fingerprint>, request: Request| {
            call(&client, &address.to_string(), pinned, &request)
        };

        let (invalid, _) = connect(
            None,
            Request::Hello {
                name: "desk".to_owned(),
                serve_port: None,
                serve_address: Some("bad host".to_owned()),
            },
        )
        .unwrap();
        assert_eq!(invalid.error.unwrap().kind, "bad-request");

        let (first, seen) = connect(
            None,
            Request::Hello {
                name: "desk".to_owned(),
                serve_port: None,
                serve_address: Some("desktop.taildc0632.ts.net".to_owned()),
            },
        )
        .unwrap();
        assert_eq!(seen, server_fingerprint);
        let error = first.error.expect("pairing required");
        assert_eq!(error.kind, "pairing-required");
        let code = error.code.unwrap();
        assert_eq!(code, pairing_code(&server_fingerprint, &client.fingerprint));

        let pending = Peers::load(&server_home).unwrap();
        assert_eq!(
            pending.pending[client.fingerprint.as_str()]
                .address
                .as_deref(),
            Some("desktop.taildc0632.ts.net:7373")
        );

        let (denied, _) = connect(Some(seen.clone()), Request::Status).unwrap();
        assert_eq!(denied.error.unwrap().kind, "pairing-required");

        Peers::update(&server_home, |peers| {
            peers.approve(&code, Role::Read)?;
            Ok(())
        })
        .unwrap();
        let (status, _) = connect(Some(seen.clone()), Request::Status).unwrap();
        assert_eq!(status.result.unwrap()["hello"], "world");

        // Read role is forbidden from issuing control requests.
        let (forbidden, _) = connect(Some(seen.clone()), Request::Undo { dry_run: true }).unwrap();
        assert_eq!(forbidden.error.unwrap().kind, "forbidden");

        // Promoting to Control role unlocks control requests with actor attribution.
        Peers::update(&server_home, |peers| {
            peers.set_role("desk", Role::Control)?;
            Ok(())
        })
        .unwrap();
        let (allowed, _) = connect(Some(seen), Request::Undo { dry_run: true }).unwrap();
        assert!(allowed.error.is_none());
        let payload = allowed.result.unwrap();
        assert_eq!(
            payload["actor"].as_str(),
            Some(format!("peer:{}", client.fingerprint.short()).as_str())
        );

        let wrong = Fingerprint::of(b"someone else");
        let mismatch = connect(Some(wrong), Request::Status).unwrap_err();
        assert!(mismatch.contains("is pinned"), "{mismatch}");
        std::fs::remove_dir_all(base).unwrap();
    }
}
