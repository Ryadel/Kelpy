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
    })
    .await
    .unwrap()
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
        StreamableHttpClientTransportConfig::with_uri(url.as_str()).auth_header(minion.token()),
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
        .bearer_auth(minion.token())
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
        StreamableHttpClientTransportConfig::with_uri(url.as_str()).auth_header(minion.token()),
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
    let service = ().serve(connect(minion.token())).await.unwrap();
    assert!(!service.list_all_tools().await.unwrap().is_empty());
    let open = agent.connections().view().open;
    assert_eq!(open.len(), 1);

    // Disconnected: no longer listed, and refused though its address is let in without asking.
    assert!(minion.disconnect(open[0].id).is_some());
    assert!(minion.disconnect(open[0].id).is_none());
    assert!(agent.connections().view().open.is_empty());
    assert!(service.list_all_tools().await.is_err());
    let _ = service.cancel().await;
    assert!(().serve(connect(minion.token())).await.is_err());

    // A new token lets it in again.
    let token = minion.renew_token().unwrap();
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
            .auth_header(minion.token()),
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
            .auth_header(minion.token()),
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
            .bearer_auth(minion.token())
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
    };
    let transport = StreamableHttpClientTransport::with_client(
        client(&minion),
        StreamableHttpClientTransportConfig::with_uri(url.as_str()).auth_header(minion.token()),
    );
    let service = user.clone().serve(transport).await.unwrap();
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
        StreamableHttpClientTransportConfig::with_uri(url.as_str()).auth_header(minion.token()),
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
        StreamableHttpClientTransportConfig::with_uri(url.as_str()).auth_header(minion.token()),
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

#[tokio::test]
async fn the_token_stays_from_one_start_to_the_next_until_renewed() {
    let dir = tempfile::tempdir().unwrap();
    let agent = agent(&dir);
    let first = minion(&dir, &agent, None).await;
    let token = first.token();
    assert_eq!(token.len(), 64);
    assert!(first.stop(Duration::from_secs(5)).await);
    let second = minion(&dir, &agent, None).await;
    assert_eq!(second.token(), token);

    // Renewed: the old one no longer lets anyone in, and the next start keeps the new one.
    let renewed = second.renew_token().unwrap();
    assert_ne!(renewed, token);
    let (url, http) = (second.url("127.0.0.1"), client(&second));
    let with_old = http
        .post(&url)
        .bearer_auth(&token)
        .header("Content-Type", "application/json")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(with_old.status(), 403);
    assert!(second.stop(Duration::from_secs(5)).await);
    let third = minion(&dir, &agent, None).await;
    assert_eq!(third.token(), renewed);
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
    let asking = tokio::spawn(send(minion.token()));
    let asked = waiting().await;
    minion.renew_token().unwrap();
    let refused = asking.await.unwrap();
    assert_eq!(refused.status(), 403);
    assert!(refused.text().await.unwrap().contains("renewed"));
    let view = agent.connections().view();
    assert!(view.waiting.is_empty() && view.open.is_empty(), "{view:?}");
    assert!(agent.connections().decide(asked, true, "test").is_err());

    // With the new token it is asked about again.
    let again = tokio::spawn(send(minion.token()));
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
        StreamableHttpClientTransportConfig::with_uri(url.as_str()).auth_header(minion.token()),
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
