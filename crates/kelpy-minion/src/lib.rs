//! Minion mode: this Kelpy's tools served over MCP (Streamable HTTP, over TLS, on a port of its own) to another Kelpy
//! or to any MCP client. A minion is an executor: it plans nothing and needs no AI provider. Each client sends the
//! token of one of the minion's accesses (see [`accesses`]); its calls go through the same rules as the model's own
//! and show in a conversation of that client. Turned on with `--minion` or from the interfaces, it is
//! open only while Kelpy runs, and closes after a while without calls.

pub mod accesses;
mod clients;
mod handler;
mod switch;
pub mod tls;
mod uploads;

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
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
use rmcp::model::RequestStateCodec;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use tokio::net::TcpListener;
use tokio_rustls::LazyConfigAcceptor;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use accesses::{Grant, Pairing};
use clients::{Client, Clients, Refused, Via};
use handler::Handler;

pub use clients::{ADMIT_WAIT, Network};
pub use switch::{
    AccessView, IDLE_CLOSE, MinionView, PairingView, Settings, Switch, SwitchOptions, settings_for,
};

/// Marks Kelpy busy while a call is served, for its idle stop: the guard it returns is dropped once the call ends.
pub type Busy = Arc<dyn Fn() -> Box<dyn Send> + Send + Sync>;

/// The port Minion mode listens on, unless told another: fixed, so that a firewall can let only it through.
pub const DEFAULT_PORT: u16 = 7439;

/// The path MCP is served at.
pub const MCP_PATH: &str = "/mcp";

/// The path the minion's CA is served at, to anyone: it is public, and a client compares its fingerprint with the
/// one Kelpy's console shows before trusting it, as SSH asks on a first connection.
pub const CA_PATH: &str = "/ca.pem";

/// The path a pairing code is exchanged at for a temporary access, without a token: `POST` with
/// `{"code": "ABCD-EFGH", "name": "what the client is"}` as JSON, answered with the access's token.
pub const PAIR_PATH: &str = "/pair";

/// The path a client uploads a file at, any kind of file, for `upload_file` to place: `PUT` with the file as the
/// body and the token as for MCP, answered with the upload's id, size and SHA-256 as JSON. The bytes never pass
/// through a model.
pub const UPLOAD_PATH: &str = "/upload";

/// How often the uploads expired are removed.
const PRUNE_EVERY: Duration = Duration::from_secs(60);

/// The most a pairing request may send.
const MAX_PAIR_BODY: usize = 4 * 1024;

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
    Access(String),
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
    /// Asks about each new client, whatever its access, as for a new SSH host: off, only the accesses that confirm
    /// ask.
    pub confirm: bool,
    /// Gives each new client Full trust as it comes in (see [`Clients::set_trusted`]): its calls run without asking.
    pub trust_new: bool,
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
    /// The accesses, each with its token, as kept from one start to the next.
    pub fn accesses(&self) -> Vec<Grant> {
        lock(&self.shared.grants).clone()
    }

    /// A new access named `name`, kept for the next starts too.
    pub fn add_access(&self, name: &str) -> Result<Grant, MinionError> {
        let grant = accesses::grant(name).map_err(MinionError::Access)?;
        let mut grants = lock(&self.shared.grants);
        if grants.len() >= accesses::MAX_ACCESSES {
            return Err(MinionError::Access(format!(
                "At most {} accesses: remove one first",
                accesses::MAX_ACCESSES
            )));
        }
        let mut kept = grants.clone();
        kept.push(grant.clone());
        accesses::save(&self.data_dir, &kept)?;
        *grants = kept;
        Ok(grant)
    }

    /// Removes the access `id`: its clients are dropped, and its token lets nobody in. Tells whether it was there.
    pub fn remove_access(&self, id: &str) -> Result<bool, MinionError> {
        let mut grants = lock(&self.shared.grants);
        let kept: Vec<Grant> = grants
            .iter()
            .filter(|grant| grant.id != id)
            .cloned()
            .collect();
        if kept.len() == grants.len() {
            return Ok(false);
        }
        accesses::save(&self.data_dir, &kept)?;
        *grants = kept;
        // Under the accesses' lock: a request finds the old token with the clients of the old one, or none (see
        // `admit`).
        self.clients.clear(id);
        Ok(true)
    }

    /// Gives the access `id` a new token, kept for the next starts too: its clients are dropped, and those that
    /// connect again with the new token are let in, or asked about, again.
    pub fn renew_access(&self, id: &str) -> Result<Option<Grant>, MinionError> {
        let mut grants = lock(&self.shared.grants);
        let mut kept = grants.clone();
        let Some(grant) = kept.iter_mut().find(|grant| grant.id == id) else {
            return Ok(None);
        };
        grant.token = accesses::new_token();
        let renewed = grant.clone();
        accesses::save(&self.data_dir, &kept)?;
        *grants = kept;
        self.clients.clear(id);
        Ok(Some(renewed))
    }

    /// Asks about each new client of the access `id` from now on, or not, kept for the next starts too; those let
    /// in stay. Tells whether the access is there.
    pub fn set_access_confirm(&self, id: &str, confirm: bool) -> Result<bool, MinionError> {
        let mut grants = lock(&self.shared.grants);
        let mut kept = grants.clone();
        let Some(grant) = kept.iter_mut().find(|grant| grant.id == id) else {
            return Ok(false);
        };
        grant.confirm = confirm;
        accesses::save(&self.data_dir, &kept)?;
        *grants = kept;
        Ok(true)
    }

    /// The pairing code waiting to be exchanged, if any.
    pub fn pairing(&self) -> Option<Pairing> {
        lock(&self.shared.pairing).clone().filter(Pairing::open)
    }

    /// A new pairing code, in place of the one before: exchanged once at [`PAIR_PATH`] within
    /// [`accesses::PAIRING_TIME`], for a temporary access.
    pub fn new_pairing(&self) -> Pairing {
        let pairing = Pairing::new();
        *lock(&self.shared.pairing) = Some(pairing.clone());
        self.shared
            .connections
            .note("minion: a pairing code was made, for a temporary access");
        pairing
    }

    /// Voids the pairing code waiting, if any. Tells whether there was one.
    pub fn cancel_pairing(&self) -> bool {
        lock(&self.shared.pairing)
            .take()
            .is_some_and(|pairing| pairing.open())
    }

    /// Gives the client of the connection `connection` Full trust, or takes it back, from `by`, such as `in the Web
    /// UI` (see [`Clients::set_trusted`]): returns its label, if it is connected.
    pub fn set_trusted(&self, connection: u64, trusted: bool, by: &str) -> Option<String> {
        self.clients.set_trusted(connection, trusted, by)
    }

    /// Whether each new client is asked about, whatever its access.
    pub fn confirm(&self) -> bool {
        self.shared.confirm.load(Ordering::Relaxed)
    }

    /// Asks about each new client from now on, whatever its access, or not; those let in stay.
    pub fn set_confirm(&self, confirm: bool) {
        self.shared.confirm.store(confirm, Ordering::Relaxed);
    }

    /// Whether each new client gets Full trust as it comes in.
    pub fn trust_new(&self) -> bool {
        self.clients.trust_new()
    }

    /// Gives each new client Full trust from now on, or not; the clients connected keep theirs.
    pub fn set_trust_new(&self, trust_new: bool) {
        self.clients.set_trust_new(trust_new);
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
        self.clients.clear_all();
        // Best effort: the next start empties it again.
        let _ = uploads::empty(&self.shared.uploads);
        ended
    }
}

/// Shared by the requests of one minion.
struct Shared {
    /// The accesses: a request with one's token is let in.
    grants: Mutex<Vec<Grant>>,
    /// Asks about each new client, whatever its access (see [`MinionOptions::confirm`]).
    confirm: std::sync::atomic::AtomicBool,
    busy_kelpy: Busy,
    clients: Arc<Clients>,
    /// When the last request came, in Unix seconds, and how many are under way: the idle close waits for both.
    last: AtomicI64,
    busy: AtomicUsize,
    /// The client of each MCP session, as it named itself when the session began: its later requests do not say.
    sessions: Mutex<HashMap<String, String>>,
    /// The pairing code waiting to be exchanged, if any.
    pairing: Mutex<Option<Pairing>>,
    /// Where pairings are noted.
    connections: Arc<Connections>,
    /// Where an access paired is told, for the interfaces to show it.
    agent: Arc<Agent>,
    /// Where uploads wait to be placed.
    uploads: PathBuf,
    /// The room every client's uploads hold.
    held: uploads::Budget,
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
    // What a previous start left, should it have ended without stopping: best effort, as no client knows of it.
    let uploads = uploads::folder(&options.data_dir);
    let _ = uploads::empty(&uploads);
    let (stop, tasks) = (CancellationToken::new(), TaskTracker::new());
    let clients = Arc::new(Clients::new(
        Arc::clone(&options.connections),
        options.allowed.clone(),
        tasks.clone(),
        stop.clone(),
        options.trust_new,
    ));
    let shared = Arc::new(Shared {
        grants: Mutex::new(accesses::load(&options.data_dir)?),
        confirm: std::sync::atomic::AtomicBool::new(options.confirm),
        busy_kelpy: Arc::clone(&options.busy),
        clients: Arc::clone(&clients),
        last: AtomicI64::new(unix_now()),
        busy: AtomicUsize::new(0),
        sessions: Mutex::default(),
        pairing: Mutex::default(),
        connections: Arc::clone(&options.connections),
        agent: Arc::clone(&options.agent),
        uploads,
        held: uploads::Budget::default(),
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
    let mut router = axum::Router::new()
        .route_service(MCP_PATH, mcp)
        .route(
            UPLOAD_PATH,
            axum::routing::put(upload).with_state(Arc::clone(&shared)),
        )
        .layer(middleware::from_fn_with_state(Arc::clone(&shared), admit))
        // Outside the token's check: a pairing code stands in for it.
        .route(
            PAIR_PATH,
            axum::routing::post(pair).with_state(Arc::clone(&shared)),
        );
    if let Some(pem) = certificate
        .as_ref()
        .and_then(|certificate| certificate.ca_pem.clone())
    {
        router = router.route(
            CA_PATH,
            axum::routing::get(move || {
                let pem = pem.clone();
                async move {
                    (
                        [(http::header::CONTENT_TYPE, "application/x-pem-file")],
                        pem,
                    )
                }
            }),
        );
    }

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
    {
        let (clients, stopping) = (Arc::clone(&clients), stop.clone());
        tasks.spawn(async move {
            loop {
                tokio::select! {
                    () = stopping.cancelled() => break,
                    () = tokio::time::sleep(PRUNE_EVERY) => clients.prune_uploads(),
                }
            }
        });
    }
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

/// What a client sends to exchange a pairing code.
#[derive(serde::Deserialize)]
struct PairRequest {
    code: String,
    /// What the client is, such as `Claude Code on the office PC`: the temporary access is named after it.
    #[serde(default)]
    name: String,
}

/// Exchanges a pairing code, once, for a temporary access: its token in the answer. A wrong code counts as a try;
/// past [`accesses::PAIRING_TRIES`] the code is voided. Every exchange, and every wrong code, is noted.
async fn pair(State(shared): State<Arc<Shared>>, request: Request) -> Response {
    shared.last.store(unix_now(), Ordering::Relaxed);
    let peer = request
        .extensions()
        .get::<Peer>()
        .map_or_else(|| "?".to_owned(), |Peer(peer)| peer.to_string());
    let Ok(body) = axum::body::to_bytes(request.into_body(), MAX_PAIR_BODY).await else {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            "The request is too large for the minion.",
        )
            .into_response();
    };
    let Ok(asked) = serde_json::from_slice::<PairRequest>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            "Send the pairing code as JSON: {\"code\": \"ABCD-EFGH\", \"name\": \"what you are\"}.",
        )
            .into_response();
    };
    let paired = {
        let mut pairing = lock(&shared.pairing);
        let Some(waiting) = pairing.as_mut().filter(|waiting| waiting.open()) else {
            *pairing = None;
            return (
                StatusCode::FORBIDDEN,
                "No pairing code is waiting, or it expired or was used: ask for a new one in Kelpy's console.",
            )
                .into_response();
        };
        if !waiting.matches(&asked.code) {
            waiting.tries += 1;
            let voided = !waiting.open();
            if voided {
                *pairing = None;
            }
            drop(pairing);
            shared.connections.note(&format!(
                "minion: a wrong pairing code from {peer}{}",
                if voided { "; the code is voided" } else { "" }
            ));
            return (StatusCode::FORBIDDEN, "Wrong pairing code.").into_response();
        }
        let mut grants = lock(&shared.grants);
        if grants.len() >= accesses::MAX_ACCESSES {
            return (
                StatusCode::CONFLICT,
                "The minion has as many accesses as it can: ask for one to be removed.",
            )
                .into_response();
        }
        *pairing = None;
        let paired = accesses::paired(&asked.name);
        grants.push(paired.clone());
        paired
    };
    shared.connections.note(&format!(
        "minion: the pairing code was exchanged from {peer} for the temporary access {}",
        paired.name
    ));
    shared
        .agent
        .events()
        .publish(kelpy_core::events::Event::MinionChanged);
    axum::Json(serde_json::json!({
        "token": paired.token,
        "access": paired.name,
        "until": "Minion mode stops, or the access is removed in Kelpy's console",
    }))
    .into_response()
}

/// Receives an upload of the client the request was let in for (see [`uploads::receive`]).
async fn upload(State(shared): State<Arc<Shared>>, request: Request) -> Response {
    let Some(client) = request.extensions().get::<Arc<Client>>().cloned() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let length = request
        .headers()
        .get(http::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok());
    uploads::receive(
        (&shared.uploads, &shared.held),
        &client,
        &shared.connections,
        length,
        request.into_body(),
    )
    .await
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
    let sent = sent.strip_prefix("Bearer ").unwrap_or_default().trim();
    // The access of the request, and the clients known for it, read together: an access renewed or removed from
    // here on refuses the request.
    let (via, generation) = {
        let grants = lock(&shared.grants);
        let Some(grant) = accesses::find(&grants, sent) else {
            return (
                StatusCode::FORBIDDEN,
                "Wrong or missing token: send the token of one of the minion's accesses as Authorization: Bearer \
                 <token>. The accesses are in Kelpy's console, where the minion was turned on.",
            )
                .into_response();
        };
        let via = Via {
            id: grant.id.clone(),
            shown: format!("the access {}", grant.name),
            trusted: !(grant.confirm || shared.confirm.load(Ordering::Relaxed)),
        };
        let generation = shared.clients.generation(&via.id);
        (via, generation)
    };
    let Some(Peer(peer)) = request.extensions().get::<Peer>().copied() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let user_agent = user_agent.unwrap_or_default();
    let ending = request.method() == http::Method::DELETE;
    let (mut request, agent, by_hand) = if request.uri().path() == UPLOAD_PATH {
        // An upload is streamed where it goes, never read here. It says nothing of the program: its User-Agent only
        // names a client it is the first request of.
        (request, clients::shown(&user_agent), None)
    } else {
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
                None => {
                    return (StatusCode::NOT_FOUND, "Not Found: Session not found").into_response();
                }
            },
            (None, None) => clients::shown(&user_agent),
        };
        let by_hand = clients::by_hand(&user_agent, &agent);
        let request = Request::from_parts(parts, axum::body::Body::from(body));
        (request, agent, Some(by_hand))
    };
    let client: Arc<Client> = match shared
        .clients
        .admit(peer.ip(), agent.clone(), by_hand, &via, generation)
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
                "The token of this access was renewed, or the access removed: send the new one, shown in Kelpy's console where the minion was turned on.",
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
