//! A minion end to end: an MCP client over TLS, trusting the minion's CA, with and without its token, allowed on the
//! minion, listing and calling its tools, approved on the minion or by the client's user.

use std::sync::Arc;
use std::time::Duration;

use kelpy_core::agent::{Access, Agent, Approval, Modes};
use kelpy_core::home::Home;
use kelpy_core::providers::chatgpt::Endpoints;
use kelpy_core::storage::{ActionState, Store};
use kelpy_minion::{Minion, MinionOptions};
use rmcp::model::{
    CallToolRequestParams, ClientCapabilities, ClientConfig, ElicitRequestParams, ElicitResult,
    ElicitationAction, Implementation, ProtocolVersion,
};
use rmcp::service::RequestContext;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::{ClientHandler, ErrorData as McpError, RoleClient, ServiceExt};

/// How long a call keeps its request here: long enough for the tests that decide, cancel or disconnect while a call
/// waits, even on a slow runner.
const HOLD: Duration = Duration::from_secs(10);
/// How long it keeps it in the test that awaits a call with its ticket.
const SHORT_HOLD: Duration = Duration::from_secs(2);

fn agent(dir: &tempfile::TempDir) -> Arc<Agent> {
    let home = Home::init(dir.path()).unwrap();
    Arc::new(
        Agent::new(
            &home,
            Store::in_memory().unwrap(),
            None,
            Endpoints::default(),
        )
        .unwrap(),
    )
}

async fn minion(dir: &tempfile::TempDir, agent: &Arc<Agent>, idle: Option<Duration>) -> Minion {
    minion_allowing(dir, agent, idle, Vec::new()).await
}

async fn minion_allowing(
    dir: &tempfile::TempDir,
    agent: &Arc<Agent>,
    idle: Option<Duration>,
    allowed: Vec<kelpy_minion::Network>,
) -> Minion {
    minion_with(dir, agent, idle, allowed, false, Modes::default(), HOLD).await
}

async fn minion_with(
    dir: &tempfile::TempDir,
    agent: &Arc<Agent>,
    idle: Option<Duration>,
    allowed: Vec<kelpy_minion::Network>,
    local: bool,
    modes: Modes,
    hold: Duration,
) -> Minion {
    kelpy_minion::start(MinionOptions {
        trust_new: false,
        port: 0,
        allowed,
        data_dir: dir.path().join("data"),
        certificate: None,
        names: Vec::new(),
        local,
        modes,
        agent: Arc::clone(agent),
        connections: Arc::clone(agent.connections()),
        idle,
        busy: Arc::new(|| Box::new(())),
        hold,
        confirm: false,
    })
    .await
    .unwrap()
}

/// The token of the access *Default*, made at the first start: its clients are asked about, as before accesses had
/// names.
fn token(minion: &Minion) -> String {
    minion.accesses()[0].token.clone()
}

/// Gives the access *Default* a new token, and returns it.
fn renew(minion: &Minion) -> String {
    let id = minion.accesses()[0].id.clone();
    minion.renew_access(&id).unwrap().unwrap().token
}

/// An HTTPS client that trusts the minion's CA and nothing else.
fn client(minion: &Minion) -> reqwest::Client {
    client_builder(minion).build().unwrap()
}

fn client_builder(minion: &Minion) -> reqwest::ClientBuilder {
    let mut roots = rustls::RootCertStore::empty();
    for certificate in rustls::pki_types::CertificateDer::pem_slice_iter(
        minion.ca_pem.as_deref().unwrap().as_bytes(),
    ) {
        roots.add(certificate.unwrap()).unwrap();
    }
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(roots)
    .with_no_client_auth();
    reqwest::Client::builder()
        .use_preconfigured_tls(tls)
        .user_agent("minion-test/1.0")
}

/// Allows on the minion every client that asks, from now on.
fn allow_all(agent: &Arc<Agent>) -> tokio::task::JoinHandle<()> {
    let agent = Arc::clone(agent);
    tokio::spawn(async move {
        loop {
            for waiting in agent.connections().view().waiting {
                let _ = agent.connections().decide(waiting.id, true, "in the test");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
}

/// Approves on the minion every action that waits, from now on.
fn approve_all(agent: &Arc<Agent>) -> tokio::task::JoinHandle<()> {
    let agent = Arc::clone(agent);
    tokio::spawn(async move {
        loop {
            for session in agent.sessions().await.unwrap_or_default() {
                for message in agent.messages(session.id).await.unwrap_or_default() {
                    for action in message.actions {
                        if action.state == ActionState::Waiting {
                            let _ = agent.decide(session.id, action.id, true, None, false).await;
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
}

/// A client whose user answers every question with `decision`, noting what was asked.
#[derive(Clone)]
struct User {
    version: ProtocolVersion,
    decision: &'static str,
    asked: Arc<std::sync::Mutex<Vec<String>>>,
    /// How long the user takes to answer.
    thinking: Duration,
}

impl ClientHandler for User {
    async fn create_elicitation(
        &self,
        request: ElicitRequestParams,
        _context: RequestContext<RoleClient>,
    ) -> Result<ElicitResult, McpError> {
        if let ElicitRequestParams::FormElicitationParams { message, .. } = request {
            self.asked.lock().unwrap().push(message);
        }
        tokio::time::sleep(self.thinking).await;
        Ok(ElicitResult::new(ElicitationAction::Accept)
            .with_content(serde_json::json!({ "decision": self.decision })))
    }

    fn get_info(&self) -> ClientConfig {
        ClientConfig::new(
            ClientCapabilities::builder().enable_elicitation().build(),
            Implementation::new("minion-test", "1.0"),
        )
        .with_protocol_version(self.version.clone())
    }
}

/// `user`'s client on `transport`, started as clients of its protocol start: by discover from 2026-07-28, where
/// questions go back as results; by initialize before it.
async fn connect(
    user: User,
    transport: StreamableHttpClientTransport<reqwest::Client>,
) -> rmcp::service::RunningService<RoleClient, User> {
    if user.version >= ProtocolVersion::V_2026_07_28 {
        let lifecycle = rmcp::service::ClientLifecycleMode::Discover {
            preferred_versions: vec![user.version.clone()],
        };
        rmcp::service::ClientServiceExt::serve_with_lifecycle(user, transport, lifecycle)
            .await
            .unwrap()
    } else {
        user.serve(transport).await.unwrap()
    }
}

use rustls::pki_types::pem::PemObject;

/// What the minion told the client about itself as it connected.
fn told<H: ClientHandler>(service: &rmcp::service::RunningService<RoleClient, H>) -> String {
    service
        .peer_info()
        .and_then(|info| info.instructions.clone())
        .unwrap_or_default()
}

#[tokio::test]
async fn a_client_with_the_token_and_allowed_lists_and_calls_the_tools() {
    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    let minion = minion(&dir, &agent, None).await;
    let url = minion.url("localhost");
    let http = client(&minion);

    // Without the token: nothing, and nobody is asked. Not 401, which MCP clients take as a request to sign in with
    // OAuth.
    let refused = http
        .post(&url)
        .header("Content-Type", "application/json")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 403);
    assert!(
        refused
            .text()
            .await
            .unwrap()
            .starts_with("Wrong or missing token")
    );
    assert!(agent.connections().view().waiting.is_empty());

    // Named by what it says over MCP, not by its User-Agent, in every request of its session.
    let allowing = allow_all(&agent);
    let transport = StreamableHttpClientTransport::with_client(
        http,
        StreamableHttpClientTransportConfig::with_uri(url.as_str()).auth_header(token(&minion)),
    );
    let service = ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new("Test Client", "2.0"),
    )
    .serve(transport)
    .await
    .unwrap();
    let tools = service.list_all_tools().await.unwrap();
    let served = |name: &str| tools.iter().any(|tool| tool.name == name);
    assert!(served("list_directory") && served("write_file") && served("remember"));
    assert!(!served("propose_plan"));
    // Told this computer, how its calls are approved, how to work and Kelpy's memory, as it connected.
    let told = told(&service);
    assert!(told.starts_with("# Kelpy on "), "{told}");
    for part in [
        "Read-only and Ask",
        "edit_file",
        "read_memory",
        "The memory index",
    ] {
        assert!(told.contains(part), "{part}: {told}");
    }

    // The client cannot ask its user: the call waits for approval on the minion.
    let approving = approve_all(&agent);
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("seen.txt"), "x").unwrap();
    let arguments = serde_json::json!({ "reason": "Files", "path": folder.path() });
    let result = service
        .call_tool(
            CallToolRequestParams::new("list_directory")
                .with_arguments(arguments.as_object().unwrap().clone()),
        )
        .await
        .unwrap();
    assert_ne!(result.is_error, Some(true), "{result:?}");
    assert!(format!("{result:?}").contains("seen.txt"), "{result:?}");

    // On the minion: the client listed as connected, its call in a conversation of its own.
    let open = agent.connections().view().open;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].user, "Test Client/2.0");
    let sessions = agent.sessions().await.unwrap();
    let session = sessions
        .iter()
        .find(|session| session.title.starts_with("Minion: Test Client/2.0 at "))
        .unwrap();
    let messages = agent.messages(session.id).await.unwrap();
    let action = &messages[1].actions[0];
    assert_eq!(
        (action.tool.as_str(), action.state),
        ("list_directory", ActionState::Done)
    );

    approving.abort();

    // A tool not served.
    let refused = service
        .call_tool(CallToolRequestParams::new("propose_plan"))
        .await
        .unwrap();
    assert_eq!(refused.is_error, Some(true));

    // A browser page is refused by its Origin, token or not.
    let from_a_page = client(&minion)
        .post(&url)
        .bearer_auth(token(&minion))
        .header("Origin", "https://example.com")
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .body(r#"{"jsonrpc":"2.0","id":9,"method":"tools/list"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(from_a_page.status(), 403);

    allowing.abort();
    let _ = service.cancel().await;
    assert!(minion.stop(Duration::from_secs(5)).await);
    assert!(agent.connections().view().open.is_empty());
}

#[tokio::test]
async fn a_client_from_an_allowed_address_connects_without_asking_but_with_the_token() {
    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    let allowed = vec!["127.0.0.0/8".parse().unwrap()];
    let minion = minion_allowing(&dir, &agent, None, allowed).await;
    let (url, http) = (minion.url("127.0.0.1"), client(&minion));

    let without_token = http
        .post(&url)
        .header("Content-Type", "application/json")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(without_token.status(), 403);

    // Nobody allows it: it is let in by its address, listed and logged as such.
    let transport = StreamableHttpClientTransport::with_client(
        http,
        StreamableHttpClientTransportConfig::with_uri(url.as_str()).auth_header(token(&minion)),
    );
    let service = tokio::time::timeout(Duration::from_secs(10), ().serve(transport))
        .await
        .expect("not asked")
        .unwrap();
    assert!(!service.list_all_tools().await.unwrap().is_empty());
    let open = agent.connections().view().open;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].allowed_by.as_deref(), Some("--minion-allow"));
    let logged = std::fs::read_to_string(dir.path().join("logs").join("remote.log")).unwrap();
    assert!(logged.contains("allowed --minion-allow"), "{logged}");

    let _ = service.cancel().await;
    assert!(minion.stop(Duration::from_secs(5)).await);
}

#[tokio::test]
async fn a_disconnected_client_stays_out_until_the_token_is_renewed() {
    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    let allowed = vec!["127.0.0.0/8".parse().unwrap()];
    let minion = minion_allowing(&dir, &agent, None, allowed).await;
    let connect = |token: String| {
        StreamableHttpClientTransport::with_client(
            client(&minion),
            StreamableHttpClientTransportConfig::with_uri(minion.url("127.0.0.1").as_str())
                .auth_header(token),
        )
    };
    let service = ().serve(connect(token(&minion))).await.unwrap();
    assert!(!service.list_all_tools().await.unwrap().is_empty());
    let open = agent.connections().view().open;
    assert_eq!(open.len(), 1);

    // Disconnected: no longer listed, and refused though its address is let in without asking.
    assert!(minion.disconnect(open[0].id).is_some());
    assert!(minion.disconnect(open[0].id).is_none());
    assert!(agent.connections().view().open.is_empty());
    assert!(service.list_all_tools().await.is_err());
    let _ = service.cancel().await;
    assert!(().serve(connect(token(&minion))).await.is_err());

    // A new token lets it in again.
    let token = renew(&minion);
    let again = ().serve(connect(token)).await.unwrap();
    assert!(!again.list_all_tools().await.unwrap().is_empty());
    let _ = again.cancel().await;
    assert!(minion.stop(Duration::from_secs(5)).await);
}

#[tokio::test]
async fn a_disconnected_client_s_calls_stop_the_one_waiting_and_those_queued() {
    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    let allowed = vec!["127.0.0.0/8".parse().unwrap()];
    let minion = minion_allowing(&dir, &agent, None, allowed).await;
    let transport = StreamableHttpClientTransport::with_client(
        client(&minion),
        StreamableHttpClientTransportConfig::with_uri(minion.url("127.0.0.1").as_str())
            .auth_header(token(&minion)),
    );
    let service = ().serve(transport).await.unwrap();
    let folder = tempfile::tempdir().unwrap();
    let arguments = serde_json::json!({ "reason": "Files", "path": folder.path() });
    let params = CallToolRequestParams::new("list_directory")
        .with_arguments(arguments.as_object().unwrap().clone());

    // Nobody approves on the minion: the first call waits, the second queues behind it.
    let first = tokio::spawn({
        let peer = service.peer().clone();
        let params = params.clone();
        async move { peer.call_tool(params).await }
    });
    tokio::time::timeout(Duration::from_secs(20), async {
        while agent.waiting().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the first call waits on the minion");
    let second = tokio::spawn({
        let peer = service.peer().clone();
        async move { peer.call_tool(params).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Renamed on the minion: the conversation is still found.
    let session = agent.sessions().await.unwrap().into_iter().next().unwrap();
    agent
        .rename_session(session.id, "web servers")
        .await
        .unwrap();
    // The interfaces find it by its connection's session id, and know it as the client's by its attribute.
    let open = agent.connections().view().open;
    assert_eq!(open[0].session_id, Some(session.id));
    let renamed = agent.sessions().await.unwrap().into_iter().next().unwrap();
    assert_eq!(renamed.title, "web servers");
    assert!(
        renamed
            .minion
            .as_deref()
            .is_some_and(|client| client.ends_with(" at 127.0.0.1"))
    );
    assert!(minion.disconnect(open[0].id).is_some());
    for call in [first, second] {
        let result = tokio::time::timeout(Duration::from_secs(10), call)
            .await
            .expect("the call stops")
            .unwrap()
            .unwrap();
        assert_eq!(result.is_error, Some(true), "{result:?}");
    }
    // Neither carried out: the waiting one failed, the queued one never started.
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let messages = agent.messages(session.id).await.unwrap();
            let actions: Vec<_> = messages
                .iter()
                .flat_map(|message| &message.actions)
                .collect();
            if actions.len() == 1
                && actions[0].state == ActionState::Failed
                && agent.waiting().is_empty()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("nothing carried out");

    let _ = service.cancel().await;
    assert!(minion.stop(Duration::from_secs(5)).await);
}

#[tokio::test]
async fn new_clients_start_with_the_modes_chosen_for_them() {
    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    let trusted = Modes {
        access: Access::Full,
        approval: Approval::Auto,
        ..Modes::default()
    };
    let allowed = vec!["127.0.0.0/8".parse().unwrap()];
    let minion = minion_with(&dir, &agent, None, allowed, false, trusted, HOLD).await;
    let transport = StreamableHttpClientTransport::with_client(
        client(&minion),
        StreamableHttpClientTransportConfig::with_uri(minion.url("127.0.0.1").as_str())
            .auth_header(token(&minion)),
    );
    let service = ().serve(transport).await.unwrap();
    // Told what its conversation starts with.
    let told = told(&service);
    assert!(told.contains("a new one is Full and Auto"), "{told}");
    assert!(!told.contains("While it is Read-only"), "{told}");

    // Nobody answers anything on the minion, and the client cannot ask its user: a change runs all the same.
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("site.conf");
    let arguments =
        serde_json::json!({ "reason": "Configure", "path": file, "content": "listen 80;\n" });
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        service.call_tool(
            CallToolRequestParams::new("write_file")
                .with_arguments(arguments.as_object().unwrap().clone()),
        ),
    )
    .await
    .expect("nothing asked")
    .unwrap();
    assert_ne!(result.is_error, Some(true), "{result:?}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "listen 80;\n");
    let session = agent.sessions().await.unwrap().into_iter().next().unwrap();
    assert_eq!(
        (session.access, session.approval),
        (Access::Full, Approval::Auto)
    );

    let _ = service.cancel().await;
    assert!(minion.stop(Duration::from_secs(5)).await);
}

#[tokio::test]
async fn a_refused_client_stays_refused_and_a_quiet_minion_closes() {
    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    let minion = minion(&dir, &agent, Some(Duration::from_secs(2))).await;
    let (url, http) = (minion.url("127.0.0.1"), client(&minion));
    let refusing = {
        let agent = Arc::clone(&agent);
        tokio::spawn(async move {
            loop {
                for waiting in agent.connections().view().waiting {
                    let _ = agent.connections().decide(waiting.id, false, "in the test");
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
    };
    let send = || {
        http.post(&url)
            .bearer_auth(token(&minion))
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .body(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)
            .send()
    };
    assert_eq!(send().await.unwrap().status(), 403);
    // Not asked again.
    refusing.abort();
    assert_eq!(send().await.unwrap().status(), 403);
    assert!(agent.connections().view().waiting.is_empty());

    tokio::time::timeout(Duration::from_secs(10), minion.stopped().cancelled())
        .await
        .expect("the minion closes after a while without calls");
    assert!(send().await.is_err());
}

/// A call approved, or denied, by the client's user, asked by the minion: with protocol 2026-07-28 the question goes
/// back as the call's result and the client calls again with the answer; before it, the minion asks while the call
/// waits.
async fn asked_of_the_client(version: ProtocolVersion, decision: &'static str) {
    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    let minion = minion(&dir, &agent, None).await;
    let url = minion.url("localhost");
    let allowing = allow_all(&agent);
    let user = User {
        version,
        decision,
        asked: Arc::default(),
        thinking: Duration::ZERO,
    };
    let transport = StreamableHttpClientTransport::with_client(
        client(&minion),
        StreamableHttpClientTransportConfig::with_uri(url.as_str()).auth_header(token(&minion)),
    );
    let service = connect(user.clone(), transport).await;
    assert!(told(&service).contains("## Approvals"));

    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("seen.txt"), "x").unwrap();
    let arguments = serde_json::json!({ "reason": "Files", "path": folder.path() });
    let result = tokio::time::timeout(
        Duration::from_secs(20),
        service.call_tool(
            CallToolRequestParams::new("list_directory")
                .with_arguments(arguments.as_object().unwrap().clone()),
        ),
    )
    .await
    .expect("the client's answer decides")
    .unwrap();
    let asked = user.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(
        asked[0].contains("minion-test/1.0") && asked[0].contains("Why: Files"),
        "{}",
        asked[0]
    );
    let sessions = agent.sessions().await.unwrap();
    let session = sessions
        .iter()
        .find(|session| session.title.starts_with("Minion: "))
        .unwrap();
    let messages = agent.messages(session.id).await.unwrap();
    let state = messages[1].actions[0].state;
    // Only approve is an approval: an answer outside the form, such as one asking for Auto, denies.
    if decision != "approve" {
        assert_eq!(result.is_error, Some(true), "{result:?}");
        assert_eq!(state, ActionState::Denied);
    } else {
        assert_ne!(result.is_error, Some(true), "{result:?}");
        assert!(format!("{result:?}").contains("seen.txt"), "{result:?}");
        assert_eq!(state, ActionState::Done);
    }
    // The client decides on the call alone, never on its conversation's modes.
    let now = agent.sessions().await.unwrap();
    let now = now.iter().find(|found| found.id == session.id).unwrap();
    assert_eq!(now.approval, kelpy_core::storage::Approval::Ask);

    allowing.abort();
    let _ = service.cancel().await;
    assert!(minion.stop(Duration::from_secs(5)).await);
}

#[tokio::test]
async fn a_client_on_2026_07_28_is_asked_with_the_result_and_answers_by_calling_again() {
    asked_of_the_client(ProtocolVersion::V_2026_07_28, "approve").await;
    asked_of_the_client(ProtocolVersion::V_2026_07_28, "deny").await;
}

#[tokio::test]
async fn a_client_before_2026_07_28_is_asked_while_the_call_waits() {
    asked_of_the_client(ProtocolVersion::V_2025_11_25, "approve").await;
    asked_of_the_client(ProtocolVersion::V_2025_11_25, "approve_auto").await;
    asked_of_the_client(ProtocolVersion::V_2025_06_18, "deny").await;
}

#[tokio::test]
async fn a_call_the_client_gives_up_stops_on_the_minion() {
    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    let minion = minion(&dir, &agent, None).await;
    let url = minion.url("localhost");
    let allowing = allow_all(&agent);
    let transport = StreamableHttpClientTransport::with_client(
        client(&minion),
        StreamableHttpClientTransportConfig::with_uri(url.as_str()).auth_header(token(&minion)),
    );
    let service = ().serve(transport).await.unwrap();
    let folder = tempfile::tempdir().unwrap();
    let arguments = serde_json::json!({ "reason": "Files", "path": folder.path() });
    let params = CallToolRequestParams::new("list_directory")
        .with_arguments(arguments.as_object().unwrap().clone());

    // Nobody approves on the minion: the client gives the call up (as Esc does) once it waits.
    tokio::time::timeout(Duration::from_secs(20), async {
        let call = service.call_tool(params.clone());
        tokio::select! {
            called = call => panic!("decided without anyone: {called:?}"),
            () = async {
                while agent.waiting().is_empty() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            } => {}
        }
    })
    .await
    .expect("the call waits on the minion");

    // Stopped on the minion: not carried out, and nothing waits any more.
    let session = agent
        .sessions()
        .await
        .unwrap()
        .into_iter()
        .find(|session| session.title.starts_with("Minion: "))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let messages = agent.messages(session.id).await.unwrap();
            if messages[1].actions[0].state == ActionState::Failed && agent.waiting().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the call stops on the minion");

    // The client's conversation is free for its next call.
    let approving = approve_all(&agent);
    let result = tokio::time::timeout(Duration::from_secs(20), service.call_tool(params))
        .await
        .expect("the next call runs")
        .unwrap();
    assert_ne!(result.is_error, Some(true), "{result:?}");

    approving.abort();
    allowing.abort();
    let _ = service.cancel().await;
    assert!(minion.stop(Duration::from_secs(5)).await);
}

/// The text of a call's result.
fn text_of(result: &rmcp::model::CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|content| content.as_text().map(|text| text.text.clone()))
        .collect()
}

#[tokio::test]
async fn a_call_approved_after_the_hold_is_carried_out_and_its_result_awaited_with_its_ticket() {
    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    let minion = minion_with(
        &dir,
        &agent,
        None,
        Vec::new(),
        false,
        Modes::default(),
        SHORT_HOLD,
    )
    .await;
    let url = minion.url("localhost");
    let allowing = allow_all(&agent);
    // A client that cannot ask its user, as Claude Code in VS Code: its calls are approved on the minion alone.
    let transport = StreamableHttpClientTransport::with_client(
        client(&minion),
        StreamableHttpClientTransportConfig::with_uri(url.as_str()).auth_header(token(&minion)),
    );
    let service = ().serve(transport).await.unwrap();
    assert!(told(&service).contains("await_call"));
    let tools = service.list_all_tools().await.unwrap();
    assert!(tools.iter().any(|tool| tool.name == "await_call"));

    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("seen.txt"), "x").unwrap();
    let arguments = serde_json::json!({ "reason": "Files", "path": folder.path() });
    let params = CallToolRequestParams::new("list_directory")
        .with_arguments(arguments.as_object().unwrap().clone());

    // Nobody approves within the hold: the call answers that it is not finished, with a ticket, and still waits.
    let answered = tokio::time::timeout(SHORT_HOLD * 3, service.call_tool(params))
        .await
        .expect("answered within the hold")
        .unwrap();
    let text = text_of(&answered);
    assert_ne!(answered.is_error, Some(true), "{text}");
    assert!(
        text.starts_with("Not finished yet. It waits for approval"),
        "{text}"
    );
    let ticket = text.rsplit("ticket: ").next().unwrap().trim().to_owned();
    assert_eq!(
        agent.waiting().len(),
        1,
        "still waiting after the request answered"
    );

    // Awaited before anyone decides: not finished yet again, with a new ticket.
    let await_call = |ticket: &str| {
        CallToolRequestParams::new("await_call").with_arguments(
            serde_json::json!({ "ticket": ticket })
                .as_object()
                .unwrap()
                .clone(),
        )
    };
    let again = service.call_tool(await_call(&ticket)).await.unwrap();
    let text = text_of(&again);
    assert!(text.starts_with("Not finished yet."), "{text}");
    let ticket = text.rsplit("ticket: ").next().unwrap().trim().to_owned();

    // Approved on the minion long after the client's first request ended: carried out once, its result awaited.
    let approving = approve_all(&agent);
    let result = tokio::time::timeout(SHORT_HOLD * 3, service.call_tool(await_call(&ticket)))
        .await
        .expect("the result comes")
        .unwrap();
    assert_ne!(result.is_error, Some(true), "{result:?}");
    assert!(text_of(&result).contains("seen.txt"), "{result:?}");
    let session = agent
        .sessions()
        .await
        .unwrap()
        .into_iter()
        .find(|session| session.title.starts_with("Minion: "))
        .unwrap();
    let actions: Vec<_> = agent
        .messages(session.id)
        .await
        .unwrap()
        .into_iter()
        .flat_map(|message| message.actions)
        .collect();
    assert_eq!(actions.len(), 1, "carried out once: {actions:?}");
    assert_eq!(actions[0].state, ActionState::Done);

    // Given once: the same ticket again, or another client's, finds nothing.
    let given = service.call_tool(await_call(&ticket)).await.unwrap();
    assert_eq!(given.is_error, Some(true), "{given:?}");
    assert!(text_of(&given).contains("given already"), "{given:?}");
    let forged = service.call_tool(await_call("not-a-ticket")).await.unwrap();
    assert_eq!(forged.is_error, Some(true), "{forged:?}");

    approving.abort();
    allowing.abort();
    let _ = service.cancel().await;
    assert!(minion.stop(Duration::from_secs(5)).await);
}

/// The result of a call that may answer "Not finished yet": awaited with its tickets until it has one.
async fn awaited<H: ClientHandler>(
    service: &rmcp::service::RunningService<RoleClient, H>,
    mut result: rmcp::model::CallToolResult,
) -> rmcp::model::CallToolResult {
    for _ in 0..20 {
        let text = text_of(&result);
        if !text.starts_with("Not finished yet.") {
            return result;
        }
        let ticket = text.rsplit("ticket: ").next().unwrap().trim().to_owned();
        let params = CallToolRequestParams::new("await_call").with_arguments(
            serde_json::json!({ "ticket": ticket })
                .as_object()
                .unwrap()
                .clone(),
        );
        result = service.call_tool(params).await.unwrap();
    }
    panic!("never finished: {result:?}");
}

#[tokio::test]
async fn a_call_queued_past_the_hold_is_still_asked_about_when_it_waits() {
    // Before 2026-07-28 the minion asks the client once the call waits; from it, await_call gives the question.
    queued_past_the_hold(ProtocolVersion::V_2025_11_25).await;
    queued_past_the_hold(ProtocolVersion::V_2026_07_28).await;
}

async fn queued_past_the_hold(version: ProtocolVersion) {
    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    let minion = minion_with(
        &dir,
        &agent,
        None,
        Vec::new(),
        false,
        Modes::default(),
        SHORT_HOLD,
    )
    .await;
    let url = minion.url("localhost");
    let allowing = allow_all(&agent);
    // The user takes longer to answer than the hold: the second call stays queued behind the first past it.
    let user = User {
        version,
        decision: "approve",
        asked: Arc::default(),
        thinking: SHORT_HOLD + Duration::from_secs(1),
    };
    let transport = StreamableHttpClientTransport::with_client(
        client(&minion),
        StreamableHttpClientTransportConfig::with_uri(url.as_str()).auth_header(token(&minion)),
    );
    let service = Arc::new(connect(user.clone(), transport).await);
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("seen.txt"), "x").unwrap();
    let arguments = serde_json::json!({ "reason": "Files", "path": folder.path() });
    let params = CallToolRequestParams::new("list_directory")
        .with_arguments(arguments.as_object().unwrap().clone());

    let first = tokio::spawn({
        let (service, params) = (Arc::clone(&service), params.clone());
        async move { service.call_tool(params).await.unwrap() }
    });
    tokio::time::timeout(Duration::from_secs(20), async {
        while agent.waiting().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the first call waits");
    let second = service.call_tool(params).await.unwrap();
    let text = text_of(&second);
    assert!(
        text.starts_with("Not finished yet. It runs on")
            && text.contains("an earlier call of yours"),
        "{text}"
    );

    // Each is asked about once it waits, the second after its request answered, and both are carried out.
    let first = first.await.unwrap();
    for result in [
        awaited(&service, first).await,
        awaited(&service, second).await,
    ] {
        assert_ne!(result.is_error, Some(true), "{result:?}");
        assert!(text_of(&result).contains("seen.txt"), "{result:?}");
    }
    assert_eq!(user.asked.lock().unwrap().len(), 2);

    allowing.abort();
    let _ = Arc::try_unwrap(service).ok().unwrap().cancel().await;
    assert!(minion.stop(Duration::from_secs(5)).await);
}

#[tokio::test]
async fn the_token_stays_from_one_start_to_the_next_until_renewed() {
    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    let first = minion(&dir, &agent, None).await;
    let first_token = token(&first);
    assert_eq!(first_token.len(), 64);
    assert!(first.stop(Duration::from_secs(5)).await);
    let second = minion(&dir, &agent, None).await;
    assert_eq!(token(&second), first_token);

    // Renewed: the old one no longer lets anyone in, and the next start keeps the new one.
    let renewed = renew(&second);
    assert_ne!(renewed, first_token);
    let (url, http) = (second.url("127.0.0.1"), client(&second));
    let with_old = http
        .post(&url)
        .bearer_auth(&first_token)
        .header("Content-Type", "application/json")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(with_old.status(), 403);
    assert!(second.stop(Duration::from_secs(5)).await);
    let third = minion(&dir, &agent, None).await;
    assert_eq!(token(&third), renewed);
    assert!(third.stop(Duration::from_secs(5)).await);
}

#[tokio::test]
async fn a_token_renewed_ends_the_questions_asked_with_the_old_one() {
    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    let minion = minion(&dir, &agent, None).await;
    let (url, http) = (minion.url("127.0.0.1"), client(&minion));
    let send = |token: String| {
        let (http, url) = (http.clone(), url.clone());
        async move {
            http.post(&url)
                .bearer_auth(token)
                .header("Content-Type", "application/json")
                .header("Accept", "application/json, text/event-stream")
                .body(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)
                .send()
                .await
                .unwrap()
        }
    };
    let waiting = async || {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let view = agent.connections().view();
                if let Some(waiting) = view.waiting.first() {
                    return waiting.id;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the client is asked about")
    };

    // Asked about with the old token, then the token renewed: the question ends, and no decision lets it in.
    let asking = tokio::spawn(send(token(&minion)));
    let asked = waiting().await;
    renew(&minion);
    let refused = asking.await.unwrap();
    assert_eq!(refused.status(), 403);
    assert!(refused.text().await.unwrap().contains("renewed"));
    let view = agent.connections().view();
    assert!(view.waiting.is_empty() && view.open.is_empty(), "{view:?}");
    assert!(agent.connections().decide(asked, true, "test").is_err());

    // With the new token it is asked about again.
    let again = tokio::spawn(send(token(&minion)));
    assert_ne!(waiting().await, asked);
    again.abort();
    assert!(minion.stop(Duration::from_secs(5)).await);
}

#[tokio::test]
async fn a_client_reaches_the_minion_by_a_name_it_was_not_told() {
    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    let minion = minion(&dir, &agent, None).await;
    assert!(!minion.names.iter().any(|name| name == "minion.test"));
    // The name resolves to this computer, as through DNS: the certificate is signed for it when the client connects.
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], minion.port));
    let http = client_builder(&minion)
        .resolve("minion.test", address)
        .build()
        .unwrap();
    let answer = http
        .post(minion.url("minion.test"))
        .header("Content-Type", "application/json")
        .body("{}")
        .send()
        .await
        .expect("the certificate is valid for the name");
    assert_eq!(answer.status(), 403);
    assert!(minion.stop(Duration::from_secs(5)).await);
}

#[tokio::test]
async fn a_local_minion_serves_plain_http_on_this_computer_only() {
    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    let minion = minion_with(&dir, &agent, None, Vec::new(), true, Modes::default(), HOLD).await;
    assert!(minion.local && minion.ca_pem.is_none() && minion.fingerprint.is_empty());
    let url = minion.url("localhost");
    assert!(url.starts_with("http://localhost:"), "{url}");
    assert!(!dir.path().join("data").join("minion-ca.pem").exists());

    // Plain HTTP, the token still required, the client still allowed first.
    let http = reqwest::Client::builder()
        .user_agent("minion-test/1.0")
        .build()
        .unwrap();
    let refused = http
        .post(&url)
        .header("Content-Type", "application/json")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 403);
    let allowing = allow_all(&agent);
    let transport = StreamableHttpClientTransport::with_client(
        http,
        StreamableHttpClientTransportConfig::with_uri(url.as_str()).auth_header(token(&minion)),
    );
    let service = ().serve(transport).await.unwrap();
    assert!(!service.list_all_tools().await.unwrap().is_empty());
    assert_eq!(agent.connections().view().open.len(), 1);

    // Not reachable on this computer's other addresses.
    let elsewhere = std::net::UdpSocket::bind("0.0.0.0:0").and_then(|socket| {
        socket.connect("192.0.2.1:9")?;
        socket.local_addr()
    });
    if let Ok(elsewhere) = elsewhere
        && !elsewhere.ip().is_loopback()
        && !elsewhere.ip().is_unspecified()
    {
        let address = std::net::SocketAddr::new(elsewhere.ip(), minion.port);
        assert!(std::net::TcpStream::connect_timeout(&address, Duration::from_secs(2)).is_err());
    }
    allowing.abort();
    let _ = service.cancel().await;
    assert!(minion.stop(Duration::from_secs(5)).await);
}

/// What a client reads of a call over plain HTTP, as a simple client does: its whole body.
async fn posted(
    http: &reqwest::Client,
    minion: &Minion,
    session: Option<&str>,
    body: serde_json::Value,
) -> (Option<String>, String) {
    let mut request = http
        .post(minion.url("localhost"))
        .bearer_auth(token(minion))
        .header("Accept", "application/json, text/event-stream")
        .json(&body);
    if let Some(session) = session {
        request = request
            .header("Mcp-Session-Id", session)
            .header("MCP-Protocol-Version", "2025-06-18");
    }
    let response = request.send().await.unwrap();
    let session = response
        .headers()
        .get("Mcp-Session-Id")
        .map(|value| value.to_str().unwrap().to_owned());
    (session, response.text().await.unwrap())
}

#[tokio::test]
async fn a_note_with_any_characters_is_remembered_and_answered_in_full() {
    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    let minion = minion_with(&dir, &agent, None, Vec::new(), true, Modes::default(), HOLD).await;
    let (allowing, approving) = (allow_all(&agent), approve_all(&agent));
    let http = reqwest::Client::new();
    let (session, _) = posted(
        &http,
        &minion,
        None,
        serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": { "name": "simple", "version": "1.0" } } }),
    )
    .await;
    let session = session.expect("a session");
    posted(
        &http,
        &minion,
        Some(&session),
        serde_json::json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    )
    .await;
    // The note of a report of a stream cut after 28 bytes, which did not come from here.
    let note = "Cache nginx di next.myst.it (2026-12-11, sera): mappe $myst_next_skip_user ($uri|$cookie_myst_dev_u) \
                in /etc/nginx/conf.d/myst-cache-skip.conf; vista ricreata senza user_password, user_form_salt; \
                rollback: mysql <db> < /root/myst-users-view-before-<db>-20261211.sql.";
    let call = |id: u64, arguments: serde_json::Value| {
        serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": { "name": "remember", "arguments": arguments } })
    };
    // A wrong argument is refused, in full.
    let (_, refused) = posted(
        &http,
        &minion,
        Some(&session),
        call(
            2,
            serde_json::json!({ "page": "myst", "fact": note, "reason": "Note" }),
        ),
    )
    .await;
    assert!(
        refused.contains("`note` is required") && refused.ends_with("\n\n"),
        "{refused}"
    );
    let (_, remembered) = posted(
        &http,
        &minion,
        Some(&session),
        call(
            3,
            serde_json::json!({ "page": "myst", "note": note, "reason": "Note" }),
        ),
    )
    .await;
    assert!(
        remembered.contains("Remembered on memory/myst.md."),
        "{remembered}"
    );
    let page = Home::init(dir.path()).unwrap().memory_dir().join("myst.md");
    assert!(
        std::fs::read_to_string(page)
            .unwrap()
            .contains("<db> < /root/")
    );
    allowing.abort();
    approving.abort();
    assert!(minion.stop(Duration::from_secs(5)).await);
}

#[tokio::test]
async fn a_connection_cut_before_its_answer_is_noted_in_the_remote_log() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    let minion = minion_with(
        &dir,
        &agent,
        None,
        Vec::new(),
        true,
        Modes::default(),
        SHORT_HOLD,
    )
    .await;
    let allowing = allow_all(&agent);
    let http = reqwest::Client::new();
    let (session, _) = posted(
        &http,
        &minion,
        None,
        serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": { "name": "simple", "version": "1.0" } } }),
    )
    .await;
    let session = session.expect("a session");
    // A call that waits for approval, its connection cut once the answer has begun: by the client, or a tunnel.
    let folder = tempfile::tempdir().unwrap();
    let body = serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
        "name": "list_directory", "arguments": { "path": folder.path(), "reason": "Files" } } })
    .to_string();
    let mut socket = tokio::net::TcpStream::connect(("127.0.0.1", minion.port))
        .await
        .unwrap();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\n\
         Accept: application/json, text/event-stream\r\nMcp-Session-Id: {session}\r\n\
         MCP-Protocol-Version: 2025-06-18\r\nContent-Length: {}\r\n\r\n{body}",
        token(&minion),
        body.len()
    );
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut begun = [0; 512];
    let read = socket.read(&mut begun).await.unwrap();
    assert!(String::from_utf8_lossy(&begun[..read]).starts_with("HTTP/1.1 200"));
    drop(socket);

    let log = Home::init(dir.path())
        .unwrap()
        .logs_dir()
        .join("remote.log");
    let noted = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let logged = std::fs::read_to_string(&log).unwrap_or_default();
            if let Some(line) = logged
                .lines()
                .find(|line| line.contains("minion: the HTTP connection"))
            {
                return line.to_owned();
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the cut is noted");
    assert!(
        noted.contains("from 127.0.0.1:") && noted.contains("ended in error"),
        "{noted}"
    );
    assert!(!noted.contains(&token(&minion)));
    allowing.abort();
    assert!(minion.stop(Duration::from_secs(5)).await);
}

#[tokio::test]
async fn a_ticket_given_again_after_its_question_was_lost_asks_again() {
    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    let minion = minion_with(
        &dir,
        &agent,
        None,
        Vec::new(),
        false,
        Modes::default(),
        SHORT_HOLD,
    )
    .await;
    let url = minion.url("localhost");
    let allowing = allow_all(&agent);
    let user = User {
        version: ProtocolVersion::V_2026_07_28,
        decision: "approve",
        asked: Arc::default(),
        thinking: SHORT_HOLD + Duration::from_secs(1),
    };
    let transport = StreamableHttpClientTransport::with_client(
        client(&minion),
        StreamableHttpClientTransportConfig::with_uri(url.as_str()).auth_header(token(&minion)),
    );
    let service = Arc::new(connect(user.clone(), transport).await);
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("seen.txt"), "x").unwrap();
    let arguments = serde_json::json!({ "reason": "Files", "path": folder.path() });
    let params = CallToolRequestParams::new("list_directory")
        .with_arguments(arguments.as_object().unwrap().clone());
    // A first call waits for its answer; a second, queued behind it, gets a ticket.
    let first = tokio::spawn({
        let (service, params) = (Arc::clone(&service), params.clone());
        async move { service.call_tool(params).await.unwrap() }
    });
    tokio::time::timeout(Duration::from_secs(20), async {
        while agent.waiting().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the first call waits");
    let second = text_of(&service.call_tool(params).await.unwrap());
    let ticket = second.rsplit("ticket: ").next().unwrap().trim().to_owned();
    let await_call = || {
        let service = Arc::clone(&service);
        let params = CallToolRequestParams::new("await_call").with_arguments(
            serde_json::json!({ "ticket": ticket })
                .as_object()
                .unwrap()
                .clone(),
        );
        async move { service.call_tool(params).await.unwrap() }
    };
    // The ticket brings the second call's question back; the client gives it again, as when that answer was lost.
    let questioned = tokio::spawn(await_call());
    tokio::time::timeout(Duration::from_secs(30), async {
        while user.asked.lock().unwrap().len() < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the second call is asked about");
    let again = awaited(&*service, await_call().await).await;
    assert!(text_of(&again).contains("seen.txt"), "{again:?}");
    assert_eq!(user.asked.lock().unwrap().len(), 3);
    for result in [first.await.unwrap(), questioned.await.unwrap()] {
        assert_ne!(result.is_error, Some(true), "{result:?}");
    }

    allowing.abort();
    let _ = Arc::try_unwrap(service).ok().unwrap().cancel().await;
    assert!(minion.stop(Duration::from_secs(5)).await);
}

/// An MCP client of `minion` at 127.0.0.1, sending `token`.
fn with_token(minion: &Minion, token: String) -> StreamableHttpClientTransport<reqwest::Client> {
    StreamableHttpClientTransport::with_client(
        client(minion),
        StreamableHttpClientTransportConfig::with_uri(minion.url("127.0.0.1").as_str())
            .auth_header(token),
    )
}

#[tokio::test]
async fn an_access_lets_its_clients_in_and_its_removal_drops_them_alone() {
    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    let serving = minion(&dir, &agent, None).await;
    let office = serving.add_access(" Office PC ").unwrap();
    let laptop = serving.add_access("Laptop").unwrap();
    assert_eq!(office.name, "Office PC");
    assert!(!office.confirm && serving.add_access("  ").is_err());

    // Nobody allows them: the token is enough. The same program from the same address with two accesses, as two
    // clients behind one SSH tunnel: two clients.
    let first = tokio::time::timeout(
        Duration::from_secs(10),
        ().serve(with_token(&serving, office.token.clone())),
    )
    .await
    .expect("not asked")
    .unwrap();
    let second = ().serve(with_token(&serving, laptop.token.clone())).await.unwrap();
    assert!(!first.list_all_tools().await.unwrap().is_empty());
    assert!(!second.list_all_tools().await.unwrap().is_empty());
    let open = agent.connections().view().open;
    assert_eq!(open.len(), 2);
    assert!(
        open.iter()
            .any(|open| open.allowed_by.as_deref() == Some("the access Office PC")),
        "{open:?}"
    );

    // Removed: its client is dropped and its token refused; the other stays.
    assert!(serving.remove_access(&office.id).unwrap());
    assert!(!serving.remove_access(&office.id).unwrap());
    assert!(first.list_all_tools().await.is_err());
    assert!(!second.list_all_tools().await.unwrap().is_empty());
    assert_eq!(agent.connections().view().open.len(), 1);
    assert!(
        ().serve(with_token(&serving, office.token.clone()))
            .await
            .is_err()
    );
    let _ = first.cancel().await;
    let _ = second.cancel().await;
    assert!(serving.stop(Duration::from_secs(5)).await);

    // Kept for the next start: the access Default, as before, and the one left.
    let again = crate::minion(&dir, &agent, None).await;
    let names: Vec<String> = again
        .accesses()
        .into_iter()
        .map(|access| access.name)
        .collect();
    assert_eq!(names, ["Default token", "Laptop"]);
    assert!(again.stop(Duration::from_secs(5)).await);
}

#[tokio::test]
async fn one_access_from_one_address_is_one_client_whatever_it_says_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    let serving = minion(&dir, &agent, None).await;
    let office = serving.add_access("Office PC").unwrap();
    // Its MCP client.
    let mcp = ().serve(with_token(&serving, office.token.clone())).await.unwrap();
    assert!(!mcp.list_all_tools().await.unwrap().is_empty());
    // The same agent by hand, with curl and a name of its own: the same client, shown as calling by hand.
    let curl = client_builder(&serving)
        .user_agent("curl/8.5.0")
        .build()
        .unwrap();
    let response = curl
        .post(serving.url("localhost"))
        .bearer_auth(&office.token)
        .header("Accept", "application/json, text/event-stream")
        .json(
            &serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": { "name": "claude-code-curl", "version": "1.0" } } }),
        )
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success(), "{}", response.status());
    let open = agent.connections().view().open;
    assert_eq!(open.len(), 1, "{open:?}");
    assert_eq!(open[0].user, "claude-code-curl/1.0");
    assert_eq!(open[0].programs.len(), 2, "{open:?}");
    assert_eq!(open[0].programs[1], "claude-code-curl");
    assert!(open[0].by_hand);
    let logged = std::fs::read_to_string(dir.path().join("logs").join("remote.log")).unwrap();
    assert!(
        logged.contains("also says it is claude-code-curl/1.0") && logged.contains("calls by hand"),
        "{logged}"
    );
    let _ = mcp.cancel().await;
    assert!(serving.stop(Duration::from_secs(5)).await);
}

#[tokio::test]
async fn an_access_or_the_minion_that_confirms_asks_about_each_new_client() {
    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    let minion = minion(&dir, &agent, None).await;
    let office = minion.add_access("Office PC").unwrap();
    let asked = |token: String| {
        let transport = with_token(&minion, token);
        let agent = Arc::clone(&agent);
        async move {
            let connecting = tokio::spawn(async move { ().serve(transport).await });
            let waiting = loop {
                if let Some(waiting) = agent.connections().view().waiting.first().cloned() {
                    break waiting;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            };
            agent
                .connections()
                .decide(waiting.id, true, "in the test")
                .unwrap();
            let service = connecting.await.unwrap().unwrap();
            (waiting.key, service)
        }
    };

    // The access Default asks, as the shared token did.
    let (key, default) = tokio::time::timeout(Duration::from_secs(10), asked(token(&minion)))
        .await
        .expect("asked");
    assert_eq!(key, "MCP client with the access Default token");
    let _ = default.cancel().await;

    // So does an access asked to, and every access while the minion confirms.
    assert!(minion.set_access_confirm(&office.id, true).unwrap());
    let (key, service) = tokio::time::timeout(Duration::from_secs(10), asked(office.token.clone()))
        .await
        .expect("asked");
    assert_eq!(key, "MCP client with the access Office PC");
    let _ = service.cancel().await;
    assert!(minion.set_access_confirm(&office.id, false).unwrap());
    let laptop = minion.add_access("Laptop").unwrap();
    minion.set_confirm(true);
    let (key, service) = tokio::time::timeout(Duration::from_secs(10), asked(laptop.token.clone()))
        .await
        .expect("asked");
    assert_eq!(key, "MCP client with the access Laptop");
    let _ = service.cancel().await;
    assert!(minion.stop(Duration::from_secs(5)).await);
}

#[tokio::test]
async fn the_minion_serves_its_ca_to_anyone() {
    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    let minion = minion(&dir, &agent, None).await;
    let address = minion
        .url("127.0.0.1")
        .replace(kelpy_minion::MCP_PATH, kelpy_minion::CA_PATH);
    let served = client(&minion).get(&address).send().await.unwrap();
    assert_eq!(served.status(), 200);
    assert_eq!(served.text().await.unwrap(), minion.ca_pem.clone().unwrap());
    assert!(minion.stop(Duration::from_secs(5)).await);
}

/// Sends `code` to the minion's pairing address, naming the client `name`: the answer's status and JSON.
async fn pair(minion: &Minion, code: &str, name: &str) -> (u16, serde_json::Value) {
    let address = minion
        .url("127.0.0.1")
        .replace(kelpy_minion::MCP_PATH, kelpy_minion::PAIR_PATH);
    let answer = client(minion)
        .post(&address)
        .json(&serde_json::json!({ "code": code, "name": name }))
        .send()
        .await
        .unwrap();
    let status = answer.status().as_u16();
    let text = answer.text().await.unwrap();
    (
        status,
        serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text)),
    )
}

#[tokio::test]
async fn a_pairing_code_is_exchanged_once_for_a_temporary_access() {
    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    let minion = minion(&dir, &agent, None).await;
    // None waiting: refused, whatever is sent.
    assert_eq!(pair(&minion, "ABCD-EFGH", "x").await.0, 403);

    // Wrong codes: each refused; past the tries, the code is voided, and the right one too.
    let pairing = minion.new_pairing();
    for _ in 1..kelpy_minion::accesses::PAIRING_TRIES {
        assert_eq!(pair(&minion, "ZZZZ-ZZZZ", "x").await.0, 403);
        assert!(minion.pairing().is_some());
    }
    assert_eq!(pair(&minion, "ZZZZ-ZZZZ", "x").await.0, 403);
    assert!(minion.pairing().is_none());
    assert_eq!(pair(&minion, &pairing.code, "x").await.0, 403);

    // A new code, typed as a person may: exchanged once, for a temporary access named after the client.
    let pairing = minion.new_pairing();
    let typed = pairing.code.replace('-', " ").to_lowercase();
    let (status, paired) = pair(&minion, &typed, "Codex on the laptop").await;
    assert_eq!(status, 200, "{paired}");
    assert_eq!(paired["access"], "Codex on the laptop");
    let paired_token = paired["token"].as_str().unwrap().to_owned();
    assert!(minion.pairing().is_none());
    assert_eq!(pair(&minion, &pairing.code, "again").await.0, 403);
    let access = minion
        .accesses()
        .into_iter()
        .find(|access| access.token == paired_token)
        .unwrap();
    assert!(access.temporary && !access.confirm);

    // Its client gets in without being asked about, as with any access that does not confirm.
    let service = tokio::time::timeout(
        Duration::from_secs(10),
        ().serve(with_token(&minion, paired_token)),
    )
    .await
    .expect("not asked")
    .unwrap();
    assert!(!service.list_all_tools().await.unwrap().is_empty());
    let logged = std::fs::read_to_string(dir.path().join("logs").join("remote.log")).unwrap();
    assert!(
        logged.contains("a wrong pairing code from 127.0.0.1"),
        "{logged}"
    );
    assert!(logged.contains("the code is voided"), "{logged}");
    assert!(logged.contains("exchanged from 127.0.0.1:"), "{logged}");
    assert!(!logged.contains(&pairing.code), "{logged}");
    let _ = service.cancel().await;
    assert!(minion.stop(Duration::from_secs(5)).await);

    // Gone when the minion stops.
    let again = crate::minion(&dir, &agent, None).await;
    assert!(again.accesses().iter().all(|access| !access.temporary));
    assert_eq!(again.accesses().len(), 1);
    assert!(again.stop(Duration::from_secs(5)).await);
}

/// Approves the first action waiting on the minion.
async fn approve_one(agent: &Arc<Agent>) {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            for session in agent.waiting() {
                for message in agent.messages(session).await.unwrap() {
                    for action in message.actions {
                        if action.state == ActionState::Waiting
                            && agent
                                .decide(session, action.id, true, None, false)
                                .await
                                .is_ok()
                        {
                            return;
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("an action waits");
}

/// Waits until `check` holds.
async fn until(what: &str, check: impl AsyncFn() -> bool) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while !check().await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"));
}

#[tokio::test]
async fn full_trust_lets_one_client_s_calls_through_and_its_end_brings_back_the_modes_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    // Read-only and Ask, as new clients start unless chosen otherwise.
    let minion = minion(&dir, &agent, None).await;
    let office = minion.add_access("Office PC").unwrap();
    let laptop = minion.add_access("Laptop").unwrap();
    // The same program from the same address, as two clients behind one SSH tunnel: told apart by their access.
    let trusted = ().serve(with_token(&minion, office.token.clone())).await.unwrap();
    let other = ().serve(with_token(&minion, laptop.token.clone())).await.unwrap();
    let open = agent.connections().view().open;
    let connection = |access: &str| {
        open.iter()
            .find(|open| open.allowed_by.as_deref() == Some(access))
            .unwrap()
            .id
    };
    let (office_connection, laptop_connection) = (
        connection("the access Office PC"),
        connection("the access Laptop"),
    );
    assert!(
        minion
            .set_trusted(office_connection, true, "in the test")
            .is_some()
    );
    assert!(minion.set_trusted(999, true, "in the test").is_none());
    let shown = agent.connections().view().open;
    assert!(
        shown
            .iter()
            .all(|open| open.trusted == (open.id == office_connection)),
        "{shown:?}"
    );

    let folder = tempfile::tempdir().unwrap();
    let write = |name: &str| {
        let arguments = serde_json::json!({
            "reason": "Test",
            "path": folder.path().join(name),
            "content": "x",
        });
        CallToolRequestParams::new("write_file")
            .with_arguments(arguments.as_object().unwrap().clone())
    };
    // Trusted: the change runs without asking, despite Read-only, and is recorded so.
    let result = trusted.peer().call_tool(write("a.txt")).await.unwrap();
    assert_ne!(result.is_error, Some(true), "{result:?}");
    assert!(folder.path().join("a.txt").exists());
    // The other client, from the same address with the same program: its conversation's modes.
    let result = other.peer().call_tool(write("b.txt")).await.unwrap();
    assert_eq!(result.is_error, Some(true), "{result:?}");
    assert!(!folder.path().join("b.txt").exists());
    let office_session = agent
        .connections()
        .view()
        .open
        .into_iter()
        .find(|open| open.id == office_connection)
        .and_then(|open| open.session_id)
        .unwrap();
    let actions = |session: i64| {
        let agent = Arc::clone(&agent);
        async move {
            agent
                .messages(session)
                .await
                .unwrap()
                .into_iter()
                .flat_map(|message| message.actions)
                .collect::<Vec<_>>()
        }
    };
    let first = actions(office_session).await;
    assert_eq!(first[0].always, Some(kelpy_core::agent::Always::Trusted));
    let modes = agent
        .sessions()
        .await
        .unwrap()
        .into_iter()
        .find(|session| session.id == office_session)
        .unwrap();
    assert_eq!(
        (modes.access, modes.approval),
        (Access::ReadOnly, Approval::Ask),
        "the modes never change"
    );

    // A call queued while it is off, decided once it is on: let through.
    assert!(
        minion
            .set_trusted(office_connection, false, "in the test")
            .is_some()
    );
    let listing = serde_json::json!({ "reason": "Files", "path": folder.path() });
    let list = CallToolRequestParams::new("list_directory")
        .with_arguments(listing.as_object().unwrap().clone());
    let waiting = tokio::spawn({
        let peer = trusted.peer().clone();
        let list = list.clone();
        async move { peer.call_tool(list).await }
    });
    until("the listing waits", async || !agent.waiting().is_empty()).await;
    let queued = tokio::spawn({
        let peer = trusted.peer().clone();
        let write = write("c.txt");
        async move { peer.call_tool(write).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    minion.set_trusted(office_connection, true, "in the test");
    approve_one(&agent).await;
    until("the queued change runs", async || {
        folder.path().join("c.txt").exists()
    })
    .await;
    let _ = waiting.await;
    let _ = queued.await;

    // A call queued while it is on, decided once it is off: the conversation's modes, at once.
    minion.set_trusted(office_connection, false, "in the test");
    let waiting = tokio::spawn({
        let peer = trusted.peer().clone();
        let list = list.clone();
        async move { peer.call_tool(list).await }
    });
    until("the listing waits", async || !agent.waiting().is_empty()).await;
    minion.set_trusted(office_connection, true, "in the test");
    let queued = tokio::spawn({
        let peer = trusted.peer().clone();
        let write = write("d.txt");
        async move { peer.call_tool(write).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    minion.set_trusted(office_connection, false, "in the test");
    approve_one(&agent).await;
    until("the queued change is denied", async || {
        actions(office_session)
            .await
            .iter()
            .any(|action| action.state == ActionState::Denied)
    })
    .await;
    assert!(!folder.path().join("d.txt").exists());
    let _ = waiting.await;
    let _ = queued.await;

    // On and off, logged; disconnected, gone with the client.
    let logged = std::fs::read_to_string(dir.path().join("logs").join("remote.log")).unwrap();
    assert!(logged.contains("Full trust on in the test"), "{logged}");
    assert!(logged.contains("Full trust off in the test"), "{logged}");
    minion.set_trusted(office_connection, true, "in the test");
    assert!(minion.disconnect(office_connection).is_some());
    assert!(
        minion
            .set_trusted(office_connection, true, "in the test")
            .is_none()
    );
    assert!(
        agent
            .connections()
            .view()
            .open
            .iter()
            .all(|open| open.id == laptop_connection && !open.trusted)
    );
    let _ = trusted.cancel().await;
    let _ = other.cancel().await;
    assert!(minion.stop(Duration::from_secs(5)).await);
}

#[tokio::test]
async fn full_trust_for_every_new_client_is_given_as_each_comes_in() {
    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    let serving = minion(&dir, &agent, None).await;
    let office = serving.add_access("Office PC").unwrap();
    let laptop = serving.add_access("Laptop").unwrap();
    assert!(!serving.trust_new());
    serving.set_trust_new(true);
    let first = ().serve(with_token(&serving, office.token.clone())).await.unwrap();
    assert!(!first.list_all_tools().await.unwrap().is_empty());
    let open = agent.connections().view().open;
    assert!(open.len() == 1 && open[0].trusted, "{open:?}");
    // Off: the next new client comes in without it; the one connected keeps it.
    serving.set_trust_new(false);
    let second = ().serve(with_token(&serving, laptop.token.clone())).await.unwrap();
    assert!(!second.list_all_tools().await.unwrap().is_empty());
    let open = agent.connections().view().open;
    assert_eq!(
        open.iter().map(|open| open.trusted).collect::<Vec<_>>(),
        [true, false],
        "{open:?}"
    );
    let logged = std::fs::read_to_string(dir.path().join("logs").join("remote.log")).unwrap();
    assert!(
        logged.contains("Full trust on by default, as for every new client"),
        "{logged}"
    );
    let _ = first.cancel().await;
    let _ = second.cancel().await;
    assert!(serving.stop(Duration::from_secs(5)).await);
}

#[tokio::test]
async fn a_file_of_any_kind_uploaded_over_http_is_placed_by_upload_file_for_its_client_alone() {
    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    let full = Modes {
        access: Access::Full,
        approval: Approval::Ask,
        ..Modes::default()
    };
    let minion = minion_with(&dir, &agent, None, Vec::new(), false, full, HOLD).await;
    let office = minion.add_access("Office PC").unwrap();
    let laptop = minion.add_access("Laptop").unwrap();
    let mcp = ().serve(with_token(&minion, office.token.clone())).await.unwrap();
    let tools = mcp.list_all_tools().await.unwrap();
    let described = tools
        .iter()
        .find(|tool| tool.name == "upload_file")
        .and_then(|tool| tool.description.clone())
        .unwrap();
    assert!(
        described.contains("curl --fail -T") && described.contains("/upload"),
        "{described}"
    );
    assert!(told(&mcp).contains("## Uploading files"));

    // Over HTTP, as curl sends it from the same address, with the same token.
    let address = minion
        .url("127.0.0.1")
        .replace("/mcp", kelpy_minion::UPLOAD_PATH);
    let curl = client_builder(&minion)
        .user_agent("curl/8.5.0")
        .build()
        .unwrap();
    let bytes: Vec<u8> = (0..=255u8).rev().cycle().take(300_000).collect();
    assert!(std::str::from_utf8(&bytes).is_err());
    // Refused before its body is read: a small one, so that the answer comes before the client is done sending.
    let refused = curl.put(&address).body(vec![0u8]).send().await.unwrap();
    assert_eq!(refused.status(), 403);
    let sent = curl
        .put(&address)
        .bearer_auth(&office.token)
        .body(bytes.clone())
        .send()
        .await
        .unwrap();
    assert!(sent.status().is_success(), "{}", sent.status());
    let sent: serde_json::Value = sent.json().await.unwrap();
    let id = sent["upload"].as_str().unwrap().to_owned();
    assert_eq!(sent["size"], bytes.len());
    let sha256 = sent["sha256"].as_str().unwrap().to_owned();
    assert_eq!(sha256.len(), 64);
    assert!(sent["expires_at"].as_i64().unwrap() > kelpy_common::unix_now());
    // The same client, which an upload neither shows as calling by hand nor as another program.
    let open = agent.connections().view().open;
    assert_eq!(open.len(), 1, "{open:?}");
    assert!(!open[0].by_hand && open[0].programs.len() == 1, "{open:?}");

    let folder = tempfile::tempdir().unwrap();
    let place = |upload: &str, name: &str| {
        let arguments = serde_json::json!({
            "reason": "To put the build in place",
            "upload": upload,
            "path": folder.path().join(name),
            "staged": "/etc/passwd",
        });
        CallToolRequestParams::new("upload_file")
            .with_arguments(arguments.as_object().unwrap().clone())
    };
    // Another access's client cannot place it, even from the same address.
    let other = ().serve(with_token(&minion, laptop.token.clone())).await.unwrap();
    let stolen = other
        .peer()
        .call_tool(place(&id, "stolen.bin"))
        .await
        .unwrap();
    assert_eq!(stolen.is_error, Some(true));
    assert!(
        text_of(&stolen).contains("Upload the file again"),
        "{stolen:?}"
    );
    assert!(!folder.path().join("stolen.bin").exists());

    // Its own client places it, approved on the minion, as any change.
    let approving = approve_all(&agent);
    let placed = mcp.peer().call_tool(place(&id, "build.bin")).await.unwrap();
    assert_ne!(placed.is_error, Some(true), "{placed:?}");
    assert!(text_of(&placed).contains(&sha256), "{placed:?}");
    assert_eq!(
        std::fs::read(folder.path().join("build.bin")).unwrap(),
        bytes
    );
    let session = agent
        .connections()
        .view()
        .open
        .into_iter()
        .find(|open| open.allowed_by.as_deref() == Some("the access Office PC"))
        .and_then(|open| open.session_id)
        .unwrap();
    let actions: Vec<_> = agent
        .messages(session)
        .await
        .unwrap()
        .into_iter()
        .flat_map(|message| message.actions)
        .collect();
    let action = actions
        .iter()
        .find(|action| action.tool == "upload_file")
        .unwrap();
    assert_eq!(action.state, ActionState::Done);
    assert!(action.summary.starts_with("Upload "), "{}", action.summary);
    // Its card: no diff, its size and SHA-256.
    let change = action.change.as_ref().unwrap();
    assert!(change.diff.is_empty());
    assert!(
        change.notes.iter().any(|note| note.contains(&sha256)),
        "{:?}",
        change.notes
    );

    // Uploaded over a binary file, which is backed up; Restore puts that file back byte for byte.
    let newer: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
    let sent: serde_json::Value = curl
        .put(&address)
        .bearer_auth(&office.token)
        .body(newer.clone())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let over = sent["upload"].as_str().unwrap();
    let replaced = mcp
        .peer()
        .call_tool(place(over, "build.bin"))
        .await
        .unwrap();
    assert_ne!(replaced.is_error, Some(true), "{replaced:?}");
    assert_eq!(
        std::fs::read(folder.path().join("build.bin")).unwrap(),
        newer
    );
    let replacing = agent
        .messages(session)
        .await
        .unwrap()
        .into_iter()
        .flat_map(|message| message.actions)
        .rfind(|action| action.tool == "upload_file")
        .unwrap();
    assert!(replacing.change.as_ref().unwrap().backup.is_some());
    let kelpy_core::agent::Operated::Preview { fingerprint, .. } =
        agent.restore(session, replacing.id, None).await.unwrap()
    else {
        panic!("not a preview");
    };
    let kelpy_core::agent::Operated::Done { action: restored } = agent
        .restore(session, replacing.id, Some(fingerprint))
        .await
        .unwrap()
    else {
        panic!("not done");
    };
    assert_eq!(restored.state, ActionState::Done, "{:?}", restored.error);
    assert_eq!(
        std::fs::read(folder.path().join("build.bin")).unwrap(),
        bytes
    );
    // The version it replaced was backed up too, and the backup put back is kept.
    assert!(restored.change.as_ref().unwrap().backup.is_some());
    assert!(
        std::path::Path::new(replacing.change.as_ref().unwrap().backup.as_ref().unwrap()).exists()
    );

    // A text file an upload replaced with a binary one is put back byte for byte too: the file there is not text.
    std::fs::write(folder.path().join("notes.txt"), "first line\n").unwrap();
    let sent: serde_json::Value = curl
        .put(&address)
        .bearer_auth(&office.token)
        .body(newer.clone())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let over = sent["upload"].as_str().unwrap();
    let replaced = mcp
        .peer()
        .call_tool(place(over, "notes.txt"))
        .await
        .unwrap();
    assert_ne!(replaced.is_error, Some(true), "{replaced:?}");
    let replacing = agent
        .messages(session)
        .await
        .unwrap()
        .into_iter()
        .flat_map(|message| message.actions)
        .rfind(|action| action.tool == "upload_file")
        .unwrap();
    let kelpy_core::agent::Operated::Preview { fingerprint, .. } =
        agent.restore(session, replacing.id, None).await.unwrap()
    else {
        panic!("not a preview");
    };
    let kelpy_core::agent::Operated::Done { action: restored } = agent
        .restore(session, replacing.id, Some(fingerprint))
        .await
        .unwrap()
    else {
        panic!("not done");
    };
    assert_eq!(restored.state, ActionState::Done, "{:?}", restored.error);
    assert_eq!(
        std::fs::read_to_string(folder.path().join("notes.txt")).unwrap(),
        "first line\n"
    );

    // A binary file an upload replaced with text, put back, then that Restore undone: the backup is text, the file
    // there binary, and it is put back byte for byte whichever action made the backup.
    let restore = |action: i64| {
        let agent = Arc::clone(&agent);
        async move {
            let kelpy_core::agent::Operated::Preview { fingerprint, .. } =
                agent.restore(session, action, None).await.unwrap()
            else {
                panic!("not a preview");
            };
            let kelpy_core::agent::Operated::Done { action } = agent
                .restore(session, action, Some(fingerprint))
                .await
                .unwrap()
            else {
                panic!("not done");
            };
            assert_eq!(action.state, ActionState::Done, "{:?}", action.error);
            action
        }
    };
    let sent: serde_json::Value = curl
        .put(&address)
        .bearer_auth(&office.token)
        .body("plain text\n")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let over = sent["upload"].as_str().unwrap();
    let replaced = mcp
        .peer()
        .call_tool(place(over, "build.bin"))
        .await
        .unwrap();
    assert_ne!(replaced.is_error, Some(true), "{replaced:?}");
    let replacing = agent
        .messages(session)
        .await
        .unwrap()
        .into_iter()
        .flat_map(|message| message.actions)
        .rfind(|action| action.tool == "upload_file")
        .unwrap();
    let put_back = restore(replacing.id).await;
    assert_eq!(
        std::fs::read(folder.path().join("build.bin")).unwrap(),
        bytes
    );
    restore(put_back.id).await;
    assert_eq!(
        std::fs::read_to_string(folder.path().join("build.bin")).unwrap(),
        "plain text\n"
    );

    // Used once.
    let again = mcp.peer().call_tool(place(&id, "again.bin")).await.unwrap();
    assert_eq!(again.is_error, Some(true));
    assert!(!folder.path().join("again.bin").exists());
    approving.abort();

    // At most 16 waiting for one client.
    for _ in 0..16 {
        let sent = curl
            .put(&address)
            .bearer_auth(&office.token)
            .body(vec![0u8])
            .send()
            .await
            .unwrap();
        assert!(sent.status().is_success(), "{}", sent.status());
    }
    let full = curl
        .put(&address)
        .bearer_auth(&office.token)
        .body(vec![0u8])
        .send()
        .await
        .unwrap();
    assert_eq!(full.status(), 429);
    let logged = std::fs::read_to_string(dir.path().join("logs").join("remote.log")).unwrap();
    assert!(
        logged.contains(&format!("uploaded {} bytes, SHA-256 {sha256}", bytes.len())),
        "{logged}"
    );

    // Gone when the minion stops.
    let staging = dir.path().join("data").join("minion-uploads");
    assert_eq!(std::fs::read_dir(&staging).unwrap().count(), 16);
    let _ = mcp.cancel().await;
    let _ = other.cancel().await;
    assert!(minion.stop(Duration::from_secs(5)).await);
    assert!(!staging.exists());
}

#[tokio::test]
async fn an_upload_under_way_stops_when_its_client_is_revoked() {
    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    let minion = minion_with(
        &dir,
        &agent,
        None,
        Vec::new(),
        false,
        Modes::default(),
        HOLD,
    )
    .await;
    let office = minion.add_access("Office PC").unwrap();
    let address = minion
        .url("127.0.0.1")
        .replace("/mcp", kelpy_minion::UPLOAD_PATH);
    let curl = client_builder(&minion)
        .user_agent("curl/8.5.0")
        .build()
        .unwrap();
    // A body that never ends on its own: its first piece, then nothing until the client is revoked.
    let (more, pieces) = tokio::sync::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(4);
    more.send(Ok(vec![7u8; 64 << 10])).await.unwrap();
    let body = futures_util::stream::unfold(pieces, |mut pieces| async move {
        pieces.recv().await.map(|piece| (piece, pieces))
    });
    let sending = tokio::spawn(
        curl.put(&address)
            .bearer_auth(&office.token)
            .body(reqwest::Body::wrap_stream(body))
            .send(),
    );
    let staging = dir.path().join("data").join("minion-uploads");
    let receiving = || std::fs::read_dir(&staging).map_or(0, Iterator::count);
    let started = tokio::time::Instant::now();
    while receiving() == 0 {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "never received"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    minion.renew_access(&office.id).unwrap().unwrap();
    // Answered at once, or cut while the client still sends: either way, nothing is kept.
    let answered = tokio::time::timeout(Duration::from_secs(10), sending)
        .await
        .expect("the upload went on after its client was revoked")
        .unwrap();
    if let Ok(answer) = answered {
        assert_eq!(answer.status(), 403);
    }
    let started = tokio::time::Instant::now();
    while receiving() != 0 {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the upload was kept"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    drop(more);
    let logged = std::fs::read_to_string(dir.path().join("logs").join("remote.log")).unwrap();
    assert!(
        logged
            .contains("was refused: the client was disconnected, or its access renewed or removed"),
        "{logged}"
    );
    assert!(minion.stop(Duration::from_secs(5)).await);
}
