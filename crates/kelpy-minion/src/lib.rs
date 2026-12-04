//! Minion mode: this Kelpy's tools served over MCP (Streamable HTTP, over TLS, on a port of its own) to another Kelpy
//! or to any MCP client. A minion is an executor: it plans nothing and needs no AI provider. Each client sends the
//! minion's token and is asked about once on the minion's interfaces, unless its address was allowed; its calls go through the same rules as the
//! model's own and show in a conversation of that client. Turned on with `--minion` or from the interfaces, it is
//! open only while Kelpy runs, and closes after a while without calls.

mod clients;
mod handler;
mod switch;
pub mod tls;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::time::Duration;

use axum::extract::{Request, State};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use http::StatusCode;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::service::TowerToHyperService;
use kelpy_common::unix_now;
use kelpy_core::agent::Agent;
use kelpy_core::connections::Connections;
use rmcp::model::RequestStateCodec;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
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

/// The path MCP is served at.
pub const MCP_PATH: &str = "/mcp";

/// How long a connection has to finish the TLS handshake.
const HANDSHAKE: Duration = Duration::from_secs(10);

/// No browser page may call a minion: an `Origin` never matches this.
const NO_ORIGIN: &str = "https://kelpy-minion.invalid:443";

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
    pub agent: Arc<Agent>,
    pub connections: Arc<Connections>,
    /// Closes the minion after this long without calls.
    pub idle: Option<Duration>,
    /// Marks Kelpy busy while a call is served.
    pub busy: Busy,
}

/// A minion serving, until stopped.
pub struct Minion {
    pub port: u16,
    /// What each client must send, as `Authorization: Bearer <token>`.
    pub token: String,
    /// The certificate's fingerprint: of the minion's CA, or of the owner's certificate.
    pub fingerprint: String,
    /// The minion's CA, as PEM, for clients to trust; none with the owner's certificate.
    pub ca_pem: Option<String>,
    /// The names and addresses the certificate is valid for.
    pub names: Vec<String>,
    stop: CancellationToken,
    tasks: TaskTracker,
    clients: Arc<Clients>,
}

impl Minion {
    /// The address clients connect to, through `name`, one of [`Minion::names`].
    pub fn url(&self, name: &str) -> String {
        let host = match name.parse::<IpAddr>() {
            Ok(IpAddr::V6(address)) => format!("[{address}]"),
            _ => name.to_owned(),
        };
        format!("https://{host}:{}{MCP_PATH}", self.port)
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
    token: String,
    busy_kelpy: Busy,
    clients: Arc<Clients>,
    /// When the last request came, in Unix seconds, and how many are under way: the idle close waits for both.
    last: AtomicI64,
    busy: AtomicUsize,
}

/// The address a request came from.
#[derive(Clone, Copy)]
struct Peer(SocketAddr);

/// Starts a minion as `options` say.
pub async fn start(options: MinionOptions) -> Result<Minion, MinionError> {
    let names = tls::names(&options.names);
    let certificate = match &options.certificate {
        Some((cert, key)) => tls::theirs(cert, key)?,
        None => tls::ours(&options.data_dir, names.clone())?,
    };
    let listener = TcpListener::bind(SocketAddr::new(
        IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        options.port,
    ))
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
    let token = token();
    let shared = Arc::new(Shared {
        token: token.clone(),
        busy_kelpy: Arc::clone(&options.busy),
        clients: Arc::clone(&clients),
        last: AtomicI64::new(unix_now()),
        busy: AtomicUsize::new(0),
    });

    let agent = Arc::clone(&options.agent);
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
            })
        },
        Arc::new(LocalSessionManager::default()),
        config,
    );
    let router = axum::Router::new()
        .route_service(MCP_PATH, mcp)
        .layer(middleware::from_fn_with_state(Arc::clone(&shared), admit));

    let acceptor = TlsAcceptor::from(Arc::clone(&certificate.config));
    let (serving, stopping) = (tasks.clone(), stop.clone());
    tasks.spawn(async move {
        loop {
            let (stream, peer) = tokio::select! {
                () = stopping.cancelled() => break,
                accepted = listener.accept() => match accepted {
                    Ok(accepted) => accepted,
                    Err(_) => continue,
                },
            };
            let (acceptor, router, stopping) = (acceptor.clone(), router.clone(), stopping.clone());
            serving.spawn(async move {
                let Ok(Ok(stream)) = tokio::time::timeout(HANDSHAKE, acceptor.accept(stream)).await
                else {
                    return;
                };
                let service = tower::ServiceExt::map_request(
                    router,
                    move |mut request: http::Request<hyper::body::Incoming>| {
                        request.extensions_mut().insert(Peer(peer));
                        request
                    },
                );
                let builder = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new());
                let connection = builder
                    .serve_connection(TokioIo::new(stream), TowerToHyperService::new(service));
                tokio::select! {
                    _ = connection => {}
                    () = stopping.cancelled() => {}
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
    Ok(Minion {
        port,
        token,
        fingerprint: certificate.fingerprint,
        ca_pem: certificate.ca_pem,
        names: if certificate.names.is_empty() {
            names
        } else {
            certificate.names
        },
        stop,
        tasks,
        clients,
    })
}

/// Lets a request through only with the minion's token, from a client allowed on the minion, which goes with it to
/// the handler.
async fn admit(State(shared): State<Arc<Shared>>, mut request: Request, next: Next) -> Response {
    shared.last.store(unix_now(), Ordering::Relaxed);
    let sent = request
        .headers()
        .get(http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or_default();
    if !bool::from(sent.as_bytes().ct_eq(shared.token.as_bytes())) {
        return (
            StatusCode::UNAUTHORIZED,
            "Send the minion's token as Authorization: Bearer <token>. It is shown where the minion was turned on.",
        )
            .into_response();
    }
    let Some(Peer(peer)) = request.extensions().get::<Peer>().copied() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let agent = request
        .headers()
        .get(http::header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let client: Arc<Client> = match shared.clients.admit(peer.ip(), &agent).await {
        Ok(client) => client,
        Err(Refused::Refused) => {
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
    };
    request.extensions_mut().insert(client);
    let _kelpy_busy = (shared.busy_kelpy)();
    shared.busy.fetch_add(1, Ordering::Relaxed);
    let response = next.run(request).await;
    shared.busy.fetch_sub(1, Ordering::Relaxed);
    shared.last.store(unix_now(), Ordering::Relaxed);
    response
}

/// A new token: 32 random bytes as hex.
fn token() -> String {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).expect("the system's random source works");
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
