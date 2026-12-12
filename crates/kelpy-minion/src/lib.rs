//! Minion mode: this Kelpy's tools served over MCP (Streamable HTTP, over TLS, on a port of its own) to another Kelpy
//! or to any MCP client. A minion is an executor: it plans nothing and needs no AI provider. Each client sends the
//! minion's token and is asked about once on the minion's interfaces, unless its address was allowed; its calls go through the same rules as the
//! model's own and show in a conversation of that client. Turned on with `--minion` or from the interfaces, it is
//! open only while Kelpy runs, and closes after a while without calls.

mod clients;
mod handler;
mod switch;
pub mod tls;

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Request, State};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use http::StatusCode;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::service::TowerToHyperService;
use kelpy_common::{lock, unix_now};
use kelpy_core::agent::{Agent, Modes};
use kelpy_core::connections::Connections;
use kelpy_core::private_file;
use rmcp::model::RequestStateCodec;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio_rustls::LazyConfigAcceptor;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use clients::{Client, Clients, Refused};
use handler::Handler;

pub use clients::{ADMIT_WAIT, Network};
pub use switch::{MinionView, Switch, SwitchOptions};

/// Marks Kelpy busy while a call is served, for its idle stop: the guard it returns is dropped once the call ends.
pub type Busy = Arc<dyn Fn() -> Box<dyn Send> + Send + Sync>;

/// The port Minion mode listens on, unless told another: fixed, so that a firewall can let only it through.
pub const DEFAULT_PORT: u16 = 7439;

/// Where the token is kept between starts, readable by the owner only: the clients' configurations hold it.
const TOKEN_FILE: &str = "minion-token";

/// The path MCP is served at.
pub const MCP_PATH: &str = "/mcp";

/// How long a connection has to finish the TLS handshake.
const HANDSHAKE: Duration = Duration::from_secs(10);

/// No browser page may call a minion: an `Origin` never matches this.
const NO_ORIGIN: &str = "https://kelpy-minion.invalid:443";

/// The most a request may send, as for the MCP service itself.
const MAX_BODY: usize = 4 * 1024 * 1024;

/// The header naming the MCP session of a request, up to protocol 2025-11-25.
const SESSION_HEADER: &str = "mcp-session-id";

/// The most MCP sessions whose client is remembered: past it they are forgotten, and their clients start again.
const MAX_SESSIONS: usize = 1024;

#[derive(Debug, thiserror::Error)]
pub enum MinionError {
    #[error("cannot listen on port {port}: {error}")]
    Listen { port: u16, error: std::io::Error },
    #[error("the minion's certificate: {0}")]
    Certificate(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

impl From<rcgen::Error> for MinionError {
    fn from(error: rcgen::Error) -> Self {
        Self::Certificate(error.to_string())
    }
}

/// How to start a minion.
pub struct MinionOptions {
    /// The port; 0 lets the system choose.
    pub port: u16,
    /// Where clients connect from without asking.
    pub allowed: Vec<Network>,
    /// Where the minion's CA is kept.
    pub data_dir: PathBuf,
    /// The owner's certificate chain and key (PEM), in place of the minion's own CA.
    pub certificate: Option<(PathBuf, PathBuf)>,
    /// Names or addresses clients reach this computer by, besides those found.
    pub names: Vec<String>,
    /// On this computer only (127.0.0.1), over plain HTTP, without a certificate: for clients that come through an
    /// SSH tunnel, which encrypts already.
    pub local: bool,
    /// The System access and Approval mode a new client's conversation starts with: Read-only and Ask unless
    /// the administrator chose otherwise (`--minion-access`, `--minion-approval`).
    pub modes: Modes,
    pub agent: Arc<Agent>,
    pub connections: Arc<Connections>,
    /// Closes the minion after this long without calls.
    pub idle: Option<Duration>,
    /// Marks Kelpy busy while a call is served.
    pub busy: Busy,
    /// How long a call keeps its client's request before answering that it is not finished yet, with a ticket for
    /// `await_call`: [`HOLD`], shorter in tests.
    pub hold: Duration,
}

/// How long a call waiting for approval, or still running, keeps its client's request: well under the time clients
/// give a call before giving it up (Claude Code in VS Code was seen giving up after about 40 s, Codex waits 60 s by
/// default), so that a late approval still finds the call.
pub const HOLD: Duration = Duration::from_secs(20);

/// A minion serving, until stopped.
pub struct Minion {
    pub port: u16,
    /// On this computer only, over plain HTTP (see [`MinionOptions::local`]).
    pub local: bool,
    /// The certificate's fingerprint: of the minion's CA, or of the owner's certificate; empty when local.
    pub fingerprint: String,
    /// The minion's CA, as PEM, for clients to trust; none with the owner's certificate.
    pub ca_pem: Option<String>,
    /// The names and addresses clients may reach the minion by, as known: with its own CA, any other name a client
    /// uses gets a certificate too.
    pub names: Vec<String>,
    stop: CancellationToken,
    tasks: TaskTracker,
    clients: Arc<Clients>,
    shared: Arc<Shared>,
    data_dir: PathBuf,
    /// What a new client's conversation starts with, read as each one connects.
    modes: Arc<Mutex<Modes>>,
}

impl Minion {
    /// What each client must send, as `Authorization: Bearer <token>`: the same from one start to the next.
    pub fn token(&self) -> String {
        lock(&self.shared.token).clone()
    }

    /// Replaces the token with a new one, kept for the next starts too: the clients are dropped, and those that
    /// connect again with the new token are asked about again.
    pub fn renew_token(&self) -> Result<String, MinionError> {
        let token = new_token(&self.data_dir)?;
        // Under the token's lock: a request finds the old token with the clients of the old one, or the new with
        // none (see `admit`).
        let mut current = lock(&self.shared.token);
        *current = token.clone();
        self.clients.clear();
        Ok(token)
    }

    /// The address clients connect to, through `name`, one of [`Minion::names`].
    pub fn url(&self, name: &str) -> String {
        let host = match name.parse::<IpAddr>() {
            Ok(IpAddr::V6(address)) => format!("[{address}]"),
            _ => name.to_owned(),
        };
        let scheme = if self.local { "http" } else { "https" };
        format!("{scheme}://{host}:{}{MCP_PATH}", self.port)
    }

    /// Disconnects the client of the connection `connection` (see [`Clients::disconnect`]): returns its label, if it
    /// was connected.
    pub fn disconnect(&self, connection: u64) -> Option<String> {
        self.clients.disconnect(connection)
    }

    /// Changes what new clients' conversations start with; those already made keep theirs.
    pub fn set_modes(&self, modes: Modes) {
        *lock(&self.modes) = modes;
    }

    /// Signalled once the minion stopped: asked to, or closed after a while without calls.
    pub fn stopped(&self) -> CancellationToken {
        self.stop.clone()
    }

    /// Stops listening, ends every connection and forgets the clients, within `grace`. Tells whether everything
    /// ended in time.
    pub async fn stop(&self, grace: Duration) -> bool {
        self.stop.cancel();
        self.tasks.close();
        let ended = tokio::time::timeout(grace, self.tasks.wait()).await.is_ok();
        self.clients.clear();
        ended
    }
}

/// Shared by the requests of one minion.
struct Shared {
    token: Mutex<String>,
    busy_kelpy: Busy,
    clients: Arc<Clients>,
    /// When the last request came, in Unix seconds, and how many are under way: the idle close waits for both.
    last: AtomicI64,
    busy: AtomicUsize,
    /// The client of each MCP session, as it named itself when the session began: its later requests do not say.
    sessions: Mutex<HashMap<String, String>>,
}

/// The address a request came from.
#[derive(Clone, Copy)]
struct Peer(SocketAddr);

/// Starts a minion as `options` say.
pub async fn start(options: MinionOptions) -> Result<Minion, MinionError> {
    let (names, certificate) = if options.local {
        (vec!["localhost".to_owned(), "127.0.0.1".to_owned()], None)
    } else {
        let names = tls::names(&options.names);
        let certificate = match &options.certificate {
            Some((cert, key)) => tls::theirs(cert, key)?,
            None => tls::ours(&options.data_dir, names.clone())?,
        };
        (names, Some(certificate))
    };
    let address = if options.local {
        Ipv4Addr::LOCALHOST
    } else {
        Ipv4Addr::UNSPECIFIED
    };
    let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(address), options.port))
        .await
        .map_err(|error| MinionError::Listen {
            port: options.port,
            error,
        })?;
    let port = listener.local_addr()?.port();
    let (stop, tasks) = (CancellationToken::new(), TaskTracker::new());
    let clients = Arc::new(Clients::new(
        Arc::clone(&options.connections),
        options.allowed.clone(),
        tasks.clone(),
        stop.clone(),
    ));
    let shared = Arc::new(Shared {
        token: Mutex::new(stored_token(&options.data_dir)?),
        busy_kelpy: Arc::clone(&options.busy),
        clients: Arc::clone(&clients),
        last: AtomicI64::new(unix_now()),
        busy: AtomicUsize::new(0),
        sessions: Mutex::default(),
    });

    let agent = Arc::clone(&options.agent);
    let modes = Arc::new(Mutex::new(options.modes));
    let serving_modes = Arc::clone(&modes);
    let hold = options.hold;
    // Seals what a client sends back with its answer to a question: a key of this start.
    let mut key = [0; 32];
    getrandom::fill(&mut key).expect("the system's random source works");
    let seal =
        Arc::new(RequestStateCodec::try_new(key.to_vec()).expect("a 32-byte key is long enough"));
    // The token, checked before anything, stands in for the Host check: a page that rebinds a name to this computer
    // does not have it. Browsers are refused by their Origin.
    let config = StreamableHttpServerConfig::default()
        .disable_allowed_hosts()
        .with_allowed_origins([NO_ORIGIN])
        .with_cancellation_token(stop.child_token());
    let mcp = StreamableHttpService::new(
        move || {
            Ok(Handler {
                agent: Arc::clone(&agent),
                seal: Arc::clone(&seal),
                modes: Arc::clone(&serving_modes),
                hold,
            })
        },
        Arc::new(LocalSessionManager::default()),
        config,
    );
    let router = axum::Router::new()
        .route_service(MCP_PATH, mcp)
        .layer(middleware::from_fn_with_state(Arc::clone(&shared), admit));

    let tls = certificate
        .as_ref()
        .map(|certificate| Arc::clone(&certificate.tls));
    let (serving, stopping) = (tasks.clone(), stop.clone());
    let connections = Arc::clone(&options.connections);
    tasks.spawn(async move {
        loop {
            let (stream, peer) = tokio::select! {
                () = stopping.cancelled() => break,
                accepted = listener.accept() => match accepted {
                    Ok(accepted) => accepted,
                    Err(_) => continue,
                },
            };
            let (tls, router, stopping) = (tls.clone(), router.clone(), stopping.clone());
            let peer = (peer, Arc::clone(&connections));
            serving.spawn(async move {
                let Some(tls) = tls else {
                    serve(stream, router, peer, stopping).await;
                    return;
                };
                // The certificate is chosen once the client has said which name it connects by.
                let local = stream.local_addr().ok().map(|local| local.ip());
                let handshake = async {
                    let start =
                        LazyConfigAcceptor::new(rustls::server::Acceptor::default(), stream)
                            .await
                            .ok()?;
                    let config = tls
                        .config_for(start.client_hello().server_name(), local)
                        .ok()?;
                    start.into_stream(config).await.ok()
                };
                if let Ok(Some(stream)) = tokio::time::timeout(HANDSHAKE, handshake).await {
                    serve(stream, router, peer, stopping).await;
                }
            });
        }
    });
    if let Some(idle) = options.idle {
        let (shared, stopping) = (Arc::clone(&shared), stop.clone());
        tasks.spawn(async move {
            let every = idle
                .min(Duration::from_secs(30))
                .max(Duration::from_secs(1));
            loop {
                tokio::select! {
                    () = stopping.cancelled() => break,
                    () = tokio::time::sleep(every) => {}
                }
                let quiet = unix_now() - shared.last.load(Ordering::Relaxed);
                if shared.busy.load(Ordering::Relaxed) == 0
                    && u64::try_from(quiet).unwrap_or(0) >= idle.as_secs()
                {
                    stopping.cancel();
                    break;
                }
            }
        });
    }
    let (fingerprint, ca_pem, names) = match certificate {
        Some(certificate) if !certificate.names.is_empty() => (
            certificate.fingerprint,
            certificate.ca_pem,
            certificate.names,
        ),
        Some(certificate) => (certificate.fingerprint, certificate.ca_pem, names),
        None => (String::new(), None, names),
    };
    Ok(Minion {
        port,
        local: options.local,
        fingerprint,
        ca_pem,
        names,
        stop,
        tasks,
        clients,
        shared,
        data_dir: options.data_dir,
        modes,
    })
}

/// Serves HTTP on the connection `io` from `peer`, until it ends or the minion stops. A connection that ends in error,
/// such as one cut by the client or a tunnel before its answer was sent, is noted in `logs/remote.log`: the client
/// sees only that its answer stopped.
async fn serve<IO>(
    io: IO,
    router: axum::Router,
    (peer, connections): (SocketAddr, Arc<Connections>),
    stopping: CancellationToken,
) where
    IO: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let service = tower::ServiceExt::map_request(
        router,
        move |mut request: http::Request<hyper::body::Incoming>| {
            request.extensions_mut().insert(Peer(peer));
            request
        },
    );
    let builder = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new());
    let connection = builder.serve_connection(TokioIo::new(io), TowerToHyperService::new(service));
    tokio::select! {
        served = connection => if let Err(error) = served {
            connections.note(&format!(
                "minion: the HTTP connection from {peer} ended in error, an answer perhaps unfinished: {error}"
            ));
        },
        () = stopping.cancelled() => {}
    }
}

/// Lets a request through only with the minion's token, from a client allowed on the minion, which goes with it to
/// the handler.
async fn admit(State(shared): State<Arc<Shared>>, request: Request, next: Next) -> Response {
    shared.last.store(unix_now(), Ordering::Relaxed);
    // Read first: the request is not held across the waits below.
    let [sent, session, user_agent] = [
        http::header::AUTHORIZATION.as_str(),
        SESSION_HEADER,
        http::header::USER_AGENT.as_str(),
    ]
    .map(|name| {
        request
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    });
    let sent = sent.unwrap_or_default();
    let sent = sent.strip_prefix("Bearer ").unwrap_or_default();
    // The token and the clients known with it, read together: a token renewed from here on refuses the request.
    let (token, generation) = {
        let token = lock(&shared.token);
        (token.clone(), shared.clients.generation())
    };
    if !bool::from(sent.as_bytes().ct_eq(token.as_bytes())) {
        // 403, not 401: MCP clients take a 401 as a request to sign in with OAuth, which a minion does not use, and
        // then fail without saying that the token is wrong.
        return (
            StatusCode::FORBIDDEN,
            "Wrong or missing token: send the minion's token as Authorization: Bearer <token>. It is shown where the minion was turned on.",
        )
            .into_response();
    }
    let Some(Peer(peer)) = request.extensions().get::<Peer>().copied() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let user_agent = user_agent.unwrap_or_default();
    let ending = request.method() == http::Method::DELETE;
    // The body is read here to find who the client says it is, then handed on as it came.
    let (parts, body) = request.into_parts();
    let Ok(body) = axum::body::to_bytes(body, MAX_BODY).await else {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            "The request is too large for the minion.",
        )
            .into_response();
    };
    let agent = match (clients::named(&body), &session) {
        (Some(named), _) => named,
        (None, Some(session)) => match lock(&shared.sessions).get(session) {
            Some(agent) => agent.clone(),
            // As the MCP service would answer: the client starts a new session.
            None => return (StatusCode::NOT_FOUND, "Not Found: Session not found").into_response(),
        },
        (None, None) => clients::shown(&user_agent),
    };
    let mut request = Request::from_parts(parts, axum::body::Body::from(body));
    let client: Arc<Client> = match shared
        .clients
        .admit(peer.ip(), agent.clone(), generation)
        .await
    {
        Ok(client) => client,
        Err(Refused::Denied) => {
            return (
                StatusCode::FORBIDDEN,
                "This client was refused on the minion.",
            )
                .into_response();
        }
        Err(Refused::Waiting) => {
            return (
                StatusCode::FORBIDDEN,
                "This client is waiting to be allowed on the minion: allow it there, then connect again.",
            )
                .into_response();
        }
        Err(Refused::Renewed) => {
            return (
                StatusCode::FORBIDDEN,
                "The minion's token was renewed: send the new one, shown where the minion was turned on.",
            )
                .into_response();
        }
    };
    request.extensions_mut().insert(client);
    let _kelpy_busy = (shared.busy_kelpy)();
    shared.busy.fetch_add(1, Ordering::Relaxed);
    let response = next.run(request).await;
    shared.busy.fetch_sub(1, Ordering::Relaxed);
    shared.last.store(unix_now(), Ordering::Relaxed);
    let begun = response
        .headers()
        .get(SESSION_HEADER)
        .and_then(|value| value.to_str().ok());
    let mut sessions = lock(&shared.sessions);
    if let Some(begun) = begun.filter(|begun| session.as_deref() != Some(begun)) {
        if sessions.len() >= MAX_SESSIONS {
            sessions.clear();
        }
        sessions.insert(begun.to_owned(), agent);
    }
    if let Some(session) = session.filter(|_| ending) {
        sessions.remove(&session);
    }
    drop(sessions);
    response
}

/// The token kept in `data_dir`: made and kept there if missing, or if what is there is not one.
fn stored_token(data_dir: &Path) -> Result<String, MinionError> {
    if let Ok(kept) = std::fs::read_to_string(data_dir.join(TOKEN_FILE)) {
        let kept = kept.trim();
        if kept.len() == 64 && kept.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Ok(kept.to_owned());
        }
    }
    new_token(data_dir)
}

/// A new token, 32 random bytes as hex, kept in `data_dir` in place of the one before.
fn new_token(data_dir: &Path) -> Result<String, MinionError> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).expect("the system's random source works");
    let token: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    std::fs::create_dir_all(data_dir)?;
    private_file::write(&data_dir.join(TOKEN_FILE), token.as_bytes())?;
    Ok(token)
}
