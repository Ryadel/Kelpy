//! The Copilot session: signing in with GitHub for the user's Copilot plan, and the token that pays for the answers.
//!
//! Two clients sign in ([`Client`]), both by a short code approved on any device: Kelpy's GitHub App, GitHub's
//! program for apps, or VS Code's Copilot extension. GitHub.com or a GitHub Enterprise tenant on `ghe.com`. The plan
//! names the Copilot API that answers; its models, their prices and the API each speaks come from that API.
//!
//! As for ChatGPT, the session lasts until Kelpy stops ([`Lifetime::Run`]), or across restarts when the user asks
//! ([`Lifetime::Kept`]): `data/copilot-session.toml`, owner-only, then holds what renews it, rewritten at each renewal
//! since refresh tokens rotate; a token that does not expire is kept itself. GitHub revokes a token only for the
//! app's secret, which Kelpy does not have: signing out forgets the token, and GitHub's settings revoke it.
//!
//! Network calls happen outside the state lock, and their results are committed only if the state is still the one
//! they started from: a sign-in completing after a sign-out is not committed, nor a renewal of a session ended
//! meanwhile. Every change the interfaces show is published as [`Event::ProviderChanged`].

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use kelpy_common::lock;
use kelpy_providers::copilot::{
    self, Client, DeviceCode, Endpoints, Model, Plan, Poll, SignInError, Tokens,
};
use kelpy_providers::{Provider, ProviderError, Settings};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::chatgpt::Lifetime;
use crate::events::{Event, Events};
use crate::home::Home;
use crate::private_file;

const SESSION_FILE: &str = "copilot-session.toml";
/// Access tokens are renewed this long before they expire, so that no request starts with one about to end.
const REFRESH_MARGIN: Duration = Duration::from_secs(5 * 60);
/// How long the plan's model list serves answers before it is read again: a model the organization disables
/// meanwhile is then refused by Copilot itself.
const MODELS_TIME: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, thiserror::Error)]
pub enum CopilotError {
    #[error("not signed in with GitHub Copilot")]
    NotSignedIn,
    #[error("the sign-in was cancelled by a sign-out or by another sign-in")]
    Abandoned,
    #[error("not a GitHub address: github.com, or a GitHub Enterprise tenant such as acme.ghe.com")]
    InvalidDomain,
    #[error("{0} is not among the models of this Copilot plan: choose another")]
    UnknownModel(String),
    #[error(transparent)]
    SignIn(#[from] SignInError),
    #[error("cannot save the Copilot sign-in: {0}")]
    Save(#[from] io::Error),
}

impl From<ProviderError> for CopilotError {
    fn from(error: ProviderError) -> Self {
        Self::SignIn(error.into())
    }
}

/// What the interfaces show about Copilot. Never contains a token.
#[derive(Debug, Clone, Serialize)]
pub struct CopilotStatus {
    /// The GitHub login signed in for this session.
    pub signed_in: Option<String>,
    /// `github.com`, or the GitHub Enterprise tenant.
    pub domain: Option<String>,
    /// Who signed in to GitHub.
    pub client: Option<Client>,
    /// The session stays signed in on this computer across restarts.
    pub kept: bool,
}

/// How a sign-out went on this computer. GitHub is not told: only GitHub's settings revoke the token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SignedOut {
    /// The session kept on this computer was removed; `true` when there was none.
    pub forgotten: bool,
}

pub struct Copilot {
    provider: Provider,
    /// Where GitHub is for every domain, in place of the domain's own: fakes in tests.
    fixed: std::sync::OnceLock<Endpoints>,
    session_path: PathBuf,
    state: Mutex<State>,
    /// Serializes renewals, so a rotating refresh token is used once. Signing out never waits for it.
    renewing: tokio::sync::Mutex<()>,
    events: Events,
}

#[derive(Default)]
struct State {
    /// The code sign-in under way, until its session is open: its number, and what ends it.
    pending: Option<(u64, CancellationToken)>,
    session: Option<Session>,
    /// Numbers the code sign-ins, so that each recognises itself as the one under way.
    codes: u64,
}

impl State {
    /// Puts `next` in place of the sign-in under way, whose wait ends.
    fn replace_pending(&mut self, next: Option<(u64, CancellationToken)>) {
        if let Some((_, stop)) = std::mem::replace(&mut self.pending, next) {
            stop.cancel();
        }
    }

    fn is_under_way(&self, number: u64) -> bool {
        matches!(&self.pending, Some((under_way, _)) if *under_way == number)
    }
}

struct Session {
    client: Client,
    domain: String,
    login: String,
    tokens: Tokens,
    /// When the access token expires; never for a token that does not.
    expires_at: Option<Instant>,
    lifetime: Lifetime,
    /// The Copilot API the plan names, once read.
    api: Option<String>,
    /// The plan's models, and when they were read.
    models: Option<(Vec<Model>, Instant)>,
}

/// A session kept on disk: what renews it, or the token itself when it does not expire.
#[derive(Serialize, Deserialize)]
struct Kept {
    domain: String,
    client: Client,
    login: String,
    refresh_token: Option<String>,
    /// Only for a token that does not expire, which nothing else renews.
    access_token: Option<String>,
}

/// A session handed over to the Kelpy restarted in this one's place: what renews it, its access token, and whether
/// it is also kept on disk.
#[derive(Serialize, Deserialize)]
pub struct SessionState {
    kept: Kept,
    access_token: String,
    /// Seconds the access token stays valid; none when it does not expire.
    valid_for: Option<u64>,
    kept_on_disk: bool,
}

impl Session {
    fn new(
        client: Client,
        domain: String,
        login: String,
        tokens: Tokens,
        lifetime: Lifetime,
    ) -> Self {
        let expires_at = tokens
            .expires_in
            .map(|seconds| Instant::now() + Duration::from_secs(seconds));
        Self {
            client,
            domain,
            login,
            tokens,
            expires_at,
            lifetime,
            api: None,
            models: None,
        }
    }

    /// A kept session after a restart: one that expires comes without an access token, so its first use renews it.
    fn restored(kept: Kept) -> Self {
        let expires = kept.access_token.is_none();
        let tokens = Tokens {
            access_token: kept.access_token.unwrap_or_default(),
            refresh_token: kept.refresh_token,
            expires_in: expires.then_some(0),
        };
        Self::new(kept.client, kept.domain, kept.login, tokens, Lifetime::Kept)
    }

    fn kept(&self) -> Kept {
        Kept {
            domain: self.domain.clone(),
            client: self.client,
            login: self.login.clone(),
            refresh_token: self.tokens.refresh_token.clone(),
            access_token: self
                .expires_at
                .is_none()
                .then(|| self.tokens.access_token.clone()),
        }
    }

    /// The token, unless it must be renewed first.
    fn fresh_token(&self) -> Option<&str> {
        let fresh = self.expires_at.is_none_or(|expires_at| {
            expires_at.saturating_duration_since(Instant::now()) >= REFRESH_MARGIN
        });
        (fresh && !self.tokens.access_token.is_empty()).then_some(&self.tokens.access_token)
    }
}

/// A code sign-in under way: the code to show, until [`Copilot::finish_code`] ends.
pub struct CodeSignIn {
    code: DeviceCode,
    number: u64,
    stop: CancellationToken,
    deadline: tokio::time::Instant,
    client: Client,
    domain: String,
    lifetime: Lifetime,
}

impl CodeSignIn {
    pub fn code(&self) -> &DeviceCode {
        &self.code
    }
}

/// What a request to the Copilot API needs, read under the lock.
struct Access {
    client: Client,
    domain: String,
    token: String,
    api: Option<String>,
}

impl Copilot {
    /// Reads the session kept in `home`, if any. Changes are published to `events`.
    pub fn new(home: &Home, provider: Provider, events: Events) -> Self {
        let session_path = home.data_dir().join(SESSION_FILE);
        // A missing or unreadable file only means signing in again.
        let session = fs::read_to_string(&session_path)
            .ok()
            .and_then(|text| toml::from_str::<Kept>(&text).ok())
            .map(Session::restored);
        Self {
            provider,
            fixed: std::sync::OnceLock::new(),
            session_path,
            state: Mutex::new(State {
                session,
                ..State::default()
            }),
            renewing: tokio::sync::Mutex::new(()),
            events,
        }
    }

    /// Sends every request to `endpoints`, whatever the domain: for fakes. Only the first call counts.
    pub fn use_endpoints(&self, endpoints: Endpoints) {
        let _ = self.fixed.set(endpoints);
    }

    fn endpoints(&self, domain: &str) -> Endpoints {
        self.fixed
            .get()
            .cloned()
            .unwrap_or_else(|| Endpoints::of(domain))
    }

    /// The session open, for the Kelpy restarted in this one's place. A sign-in under way is not handed over.
    pub(crate) fn handed_over(&self) -> Option<SessionState> {
        let state = lock(&self.state);
        let session = state.session.as_ref()?;
        Some(SessionState {
            kept: session.kept(),
            access_token: session.tokens.access_token.clone(),
            valid_for: session.expires_at.map(|expires_at| {
                expires_at
                    .saturating_duration_since(Instant::now())
                    .as_secs()
            }),
            kept_on_disk: session.lifetime == Lifetime::Kept,
        })
    }

    /// Takes over the session the Kelpy before this one had open, in place of one kept on disk.
    pub(crate) fn take_over(&self, handed: SessionState) {
        let mut session = Session::restored(handed.kept);
        session.tokens.access_token = handed.access_token;
        session.expires_at = handed
            .valid_for
            .map(|seconds| Instant::now() + Duration::from_secs(seconds));
        if !handed.kept_on_disk {
            session.lifetime = Lifetime::Run;
        }
        lock(&self.state).session = Some(session);
        self.events.publish(Event::ProviderChanged);
    }

    /// Whether a session is open: answers can use the plan.
    pub fn signed_in(&self) -> bool {
        lock(&self.state).session.is_some()
    }

    pub fn status(&self) -> CopilotStatus {
        let state = lock(&self.state);
        let session = state.session.as_ref();
        CopilotStatus {
            signed_in: session.map(|session| session.login.clone()),
            domain: session.map(|session| session.domain.clone()),
            client: session.map(|session| session.client),
            kept: session.is_some_and(|session| session.lifetime == Lifetime::Kept),
        }
    }

    /// Starts a sign-in of `client` on the GitHub of `domain` (see [`copilot::domain`]): GitHub issues a code for
    /// the user to approve. A newer sign-in replaces one still under way. `lifetime` is how long its session will
    /// last.
    pub async fn start_code(
        &self,
        client: Client,
        domain: &str,
        lifetime: Lifetime,
    ) -> Result<CodeSignIn, CopilotError> {
        let domain = copilot::domain(domain).ok_or(CopilotError::InvalidDomain)?;
        // Under way before GitHub is asked, so a sign-out or a newer sign-in meanwhile takes its place.
        let stop = CancellationToken::new();
        let number = {
            let mut state = lock(&self.state);
            state.codes += 1;
            let number = state.codes;
            state.replace_pending(Some((number, stop.clone())));
            number
        };
        let endpoints = self.endpoints(&domain);
        let issued = self.provider.copilot(&endpoints).device_code(client).await;
        let mut state = lock(&self.state);
        if !state.is_under_way(number) {
            return Err(CopilotError::Abandoned);
        }
        let code = issued.inspect_err(|_| state.pending = None)?;
        let deadline = tokio::time::Instant::now() + code.lifetime;
        Ok(CodeSignIn {
            code,
            number,
            stop,
            deadline,
            client,
            domain,
            lifetime,
        })
    }

    /// Waits until the code is approved, checks that the account has a Copilot plan, then starts the session.
    /// Ends at once if a sign-out or another sign-in takes its place first, and when the code expires. Returns the
    /// GitHub login.
    pub async fn finish_code(&self, sign_in: CodeSignIn) -> Result<String, CopilotError> {
        let endpoints = self.endpoints(&sign_in.domain);
        let github = self.provider.copilot(&endpoints);
        let approval = async {
            let mut interval = sign_in.code.interval;
            loop {
                match github.poll(sign_in.client, &sign_in.code).await? {
                    Poll::Approved(tokens) => return Ok::<_, SignInError>(tokens),
                    Poll::SlowDown => interval += copilot::SLOW_DOWN,
                    Poll::Waiting => {}
                }
                tokio::time::sleep(interval).await;
            }
        };
        let tokens = tokio::select! {
            () = sign_in.stop.cancelled() => return Err(CopilotError::Abandoned),
            approval = tokio::time::timeout_at(sign_in.deadline, approval) => {
                approval.map_err(|_| SignInError::Expired)??
            }
        };
        // Approved, the sign-in stays the one under way while the account is read: a sign-out or a newer sign-in
        // meanwhile takes its place, and its account must not replace theirs.
        let profile = async {
            let plan = github.plan(&tokens.access_token).await?;
            let login = github.login(&tokens.access_token).await?;
            Ok::<_, SignInError>((plan, login))
        };
        let profile = tokio::select! {
            () = sign_in.stop.cancelled() => return Err(CopilotError::Abandoned),
            profile = profile => profile,
        };
        let (plan, login) = match profile {
            Ok(profile) => profile,
            Err(error) => {
                let mut state = lock(&self.state);
                if state.is_under_way(sign_in.number) {
                    state.pending = None;
                }
                return Err(error.into());
            }
        };
        let mut session = Session::new(
            sign_in.client,
            sign_in.domain,
            login.clone(),
            tokens,
            sign_in.lifetime,
        );
        session.api = Some(plan.api);
        {
            let mut state = lock(&self.state);
            if !state.is_under_way(sign_in.number) {
                return Err(CopilotError::Abandoned);
            }
            state.pending = None;
            self.persist(&session)?;
            state.session = Some(session);
        }
        self.events.publish(Event::ProviderChanged);
        Ok(login)
    }

    /// Puts on disk what `session` needs there before it becomes the session: a kept session is written, any other
    /// removes the kept one. Called under the state lock, so what is on disk never outlives what is in memory.
    fn persist(&self, session: &Session) -> io::Result<()> {
        match session.lifetime {
            Lifetime::Kept => self.keep(session),
            Lifetime::Run => self.forget_kept(),
        }
    }

    /// Makes `settings` call its model with the session: the token, renewed first if about to expire, sent only to
    /// the Copilot API of the plan, with the API the model speaks and its client's headers.
    pub async fn authorize(&self, settings: &mut Settings) -> Result<(), CopilotError> {
        let access = self.access().await?;
        let model = self
            .listed()
            .await?
            .into_iter()
            .find(|model| model.id == settings.model)
            .ok_or_else(|| CopilotError::UnknownModel(settings.model.clone()))?;
        settings.base_url = Some(self.api(&access).await?);
        settings.api_key = Some(access.token);
        settings.headers = access.client.headers();
        settings.protocol = Some(model.protocol);
        settings.max_output = model.max_output;
        Ok(())
    }

    /// The account's plan: its Copilot API and this month's allowance, read now.
    pub async fn plan(&self) -> Result<Plan, CopilotError> {
        let access = self.access().await?;
        let endpoints = self.endpoints(&access.domain);
        let plan = self.provider.copilot(&endpoints).plan(&access.token).await;
        let plan = self.ended_if(&access.token, plan)?;
        self.with_session(&access.token, |session| {
            session.api = Some(plan.api.clone());
        });
        Ok(plan)
    }

    /// The models of the plan, read now.
    pub async fn models(&self) -> Result<Vec<Model>, CopilotError> {
        let access = self.access().await?;
        let api = self.api(&access).await?;
        let models = self
            .provider
            .copilot_models(&api, access.client, &access.token)
            .await?;
        self.with_session(&access.token, |session| {
            session.models = Some((models.clone(), Instant::now()));
        });
        Ok(models)
    }

    /// The plan's models, as read in the last minutes, else read now.
    async fn listed(&self) -> Result<Vec<Model>, CopilotError> {
        let cached = {
            let state = lock(&self.state);
            state
                .session
                .as_ref()
                .and_then(|session| session.models.as_ref())
                .filter(|(_, read)| read.elapsed() < MODELS_TIME)
                .map(|(models, _)| models.clone())
        };
        match cached {
            Some(models) => Ok(models),
            None => self.models().await,
        }
    }

    /// The Copilot API of the plan: as read before, else read now.
    async fn api(&self, access: &Access) -> Result<String, CopilotError> {
        match &access.api {
            Some(api) => Ok(api.clone()),
            None => Ok(self.plan().await?.api),
        }
    }

    /// Changes the session whose token is `token`, if it is still the session.
    fn with_session(&self, token: &str, change: impl FnOnce(&mut Session)) {
        let mut state = lock(&self.state);
        if let Some(session) = state
            .session
            .as_mut()
            .filter(|session| session.tokens.access_token == token)
        {
            change(session);
        }
    }

    /// A plan GitHub refused for an ended sign-in ends the session whose token is `token`, if it is still the
    /// session: a late refusal for an account signed out since leaves the newer one alone.
    fn ended_if<T>(&self, token: &str, result: Result<T, SignInError>) -> Result<T, CopilotError> {
        if let Err(SignInError::Ended) = &result {
            self.end_session(token);
        }
        Ok(result?)
    }

    /// Forgets the session whose token is `token`, here and on disk, after GitHub ended it; a newer one stays.
    fn end_session(&self, token: &str) {
        let mut state = lock(&self.state);
        if state
            .session
            .as_ref()
            .is_some_and(|session| session.tokens.access_token == token)
        {
            state.session = None;
            // Best effort: GitHub ended the session, so the token on disk no longer works.
            let _ = self.forget_kept();
            self.events.publish(Event::ProviderChanged);
        }
    }

    /// The session's token, renewed first if it is about to expire.
    async fn access(&self) -> Result<Access, CopilotError> {
        let _renewing = self.renewing.lock().await;
        let (client, domain, refresh_token) = {
            let state = lock(&self.state);
            let session = state.session.as_ref().ok_or(CopilotError::NotSignedIn)?;
            if let Some(token) = session.fresh_token() {
                return Ok(Access {
                    client: session.client,
                    domain: session.domain.clone(),
                    token: token.to_owned(),
                    api: session.api.clone(),
                });
            }
            let Some(refresh_token) = session.tokens.refresh_token.clone() else {
                let token = session.tokens.access_token.clone();
                drop(state);
                self.end_session(&token);
                return Err(SignInError::Ended.into());
            };
            (session.client, session.domain.clone(), refresh_token)
        };
        let endpoints = self.endpoints(&domain);
        let renewed = self
            .provider
            .copilot(&endpoints)
            .refresh(client, &refresh_token)
            .await;

        let mut state = lock(&self.state);
        // Only the session that was renewed may take the new tokens: meanwhile it may have ended, or a sign-in may
        // have replaced it.
        let Some(session) = state
            .session
            .as_mut()
            .filter(|session| session.tokens.refresh_token.as_deref() == Some(&refresh_token))
        else {
            return Err(CopilotError::Abandoned);
        };
        match renewed {
            Ok(tokens) => {
                session.expires_at = tokens
                    .expires_in
                    .map(|seconds| Instant::now() + Duration::from_secs(seconds));
                session.tokens = tokens;
                // The old refresh token no longer works: if the new one cannot be kept, the session stops being kept
                // (the interfaces show it) rather than leaving a dead token on disk.
                if session.lifetime == Lifetime::Kept && self.keep(session).is_err() {
                    session.lifetime = Lifetime::Run;
                    let _ = self.forget_kept();
                    self.events.publish(Event::ProviderChanged);
                }
                Ok(Access {
                    client: session.client,
                    domain: session.domain.clone(),
                    token: session.tokens.access_token.clone(),
                    api: session.api.clone(),
                })
            }
            Err(SignInError::Ended) => {
                state.session = None;
                let _ = self.forget_kept();
                self.events.publish(Event::ProviderChanged);
                Err(SignInError::Ended.into())
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Ends the session at once, a kept one too, and any sign-in under way. GitHub is not told: its settings revoke
    /// the token.
    pub fn sign_out(&self) -> SignedOut {
        self.leave(false)
    }

    /// Kelpy is stopping: a kept session stays, as its user asked; any other ends.
    pub fn close(&self) {
        self.leave(true);
    }

    fn leave(&self, spare_kept: bool) -> SignedOut {
        let mut state = lock(&self.state);
        state.replace_pending(None);
        let ended = state
            .session
            .take_if(|session| !(spare_kept && session.lifetime == Lifetime::Kept));
        let forgotten = spare_kept || self.forget_kept().is_ok();
        drop(state);
        if ended.is_some() {
            self.events.publish(Event::ProviderChanged);
        }
        SignedOut { forgotten }
    }

    /// Writes what renews `session` to disk, owner-only.
    fn keep(&self, session: &Session) -> io::Result<()> {
        let text = toml::to_string(&session.kept()).map_err(io::Error::other)?;
        private_file::write(&self.session_path, text.as_bytes())
    }

    /// Removes the kept session from disk, if there is one.
    fn forget_kept(&self) -> io::Result<()> {
        match fs::remove_file(&self.session_path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use kelpy_providers::Kind;
    use kelpy_test_support::FakeServer;
    use serde_json::json;

    const TOKEN: &str = "POST /login/oauth/access_token";
    const USER: &str = "GET /copilot_internal/user";

    /// A fake GitHub and Copilot API on one address: codes are issued and approved at once, with tokens valid for
    /// `expires_in` seconds when given.
    pub(crate) async fn fake_github(expires_in: Option<u64>) -> FakeServer {
        let server = FakeServer::start(vec![
            (
                "POST /login/device/code",
                "200 OK",
                json!({ "device_code": "dev-1", "user_code": "ABCD-1234", "verification_uri": "https://github.com/login/device", "expires_in": 900, "interval": 1 }).to_string(),
            ),
            ("GET /user", "200 OK", json!({ "login": "octo-admin" }).to_string()),
            (
                "GET /models",
                "200 OK",
                json!({ "data": [
                    { "id": "gpt-4.1", "name": "GPT-4.1", "model_picker_enabled": true,
                      "supported_endpoints": ["/chat/completions", "/responses"],
                      "capabilities": { "limits": { "max_output_tokens": 16384 } } },
                    { "id": "claude-haiku-4.5", "name": "Claude Haiku 4.5", "model_picker_enabled": true,
                      "supported_endpoints": ["/v1/messages"] },
                ]})
                .to_string(),
            ),
        ])
        .await;
        let user = json!({ "chat_enabled": true, "copilot_plan": "individual_pro", "endpoints": { "api": server.url } });
        server.respond(USER, "200 OK", user.to_string());
        let mut tokens = json!({ "access_token": "ghu_1" });
        if let Some(seconds) = expires_in {
            tokens["expires_in"] = json!(seconds);
            tokens["refresh_token"] = json!("ghr_1");
        }
        server.respond(TOKEN, "200 OK", tokens.to_string());
        server
    }

    pub(crate) fn copilot_for(home: &Home, server: &FakeServer) -> Copilot {
        let copilot = Copilot::new(home, Provider::new().unwrap(), Events::new());
        copilot.use_endpoints(Endpoints {
            site: server.url.clone(),
            api: server.url.clone(),
        });
        copilot
    }

    pub(crate) async fn sign_in(
        copilot: &Copilot,
        lifetime: Lifetime,
    ) -> Result<String, CopilotError> {
        let code = copilot
            .start_code(Client::Kelpy, "github.com", lifetime)
            .await?;
        copilot.finish_code(code).await
    }

    fn settings(model: &str) -> Settings {
        Settings {
            kind: Kind::Copilot,
            model: model.into(),
            base_url: None,
            api_key: None,
            headers: Vec::new(),
            protocol: None,
            max_output: None,
        }
    }

    async fn fixture(expires_in: Option<u64>) -> (tempfile::TempDir, Home, FakeServer, Copilot) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::init(dir.path()).unwrap();
        let server = fake_github(expires_in).await;
        let copilot = copilot_for(&home, &server);
        (dir, home, server, copilot)
    }

    #[tokio::test]
    async fn a_code_sign_in_opens_a_session_whose_answers_go_to_the_plans_api() {
        let (_dir, home, server, copilot) = fixture(Some(28800)).await;
        assert_eq!(
            sign_in(&copilot, Lifetime::Run).await.unwrap(),
            "octo-admin"
        );
        let status = copilot.status();
        assert_eq!(status.signed_in.as_deref(), Some("octo-admin"));
        assert_eq!(status.domain.as_deref(), Some("github.com"));
        assert_eq!(status.client, Some(Client::Kelpy));
        assert!(!status.kept);
        assert!(!home.data_dir().join(SESSION_FILE).exists());

        let mut answer = settings("claude-haiku-4.5");
        copilot.authorize(&mut answer).await.unwrap();
        assert_eq!(answer.base_url.as_deref(), Some(server.url.as_str()));
        assert_eq!(answer.api_key.as_deref(), Some("ghu_1"));
        assert_eq!(answer.protocol, Some(kelpy_providers::Protocol::Messages));
        assert!(
            answer
                .headers
                .iter()
                .any(|(name, _)| *name == "copilot-integration-id")
        );
        let mut gpt = settings("gpt-4.1");
        copilot.authorize(&mut gpt).await.unwrap();
        assert_eq!(gpt.protocol, Some(kelpy_providers::Protocol::Responses));
        assert_eq!(gpt.max_output, Some(16_384));
        // The list was read once, for both.
        let lists = server
            .requests()
            .iter()
            .filter(|r| r.starts_with("GET /models"))
            .count();
        assert_eq!(lists, 1);

        let unknown = copilot.authorize(&mut settings("gone")).await.unwrap_err();
        assert!(matches!(unknown, CopilotError::UnknownModel(_)));
    }

    #[tokio::test]
    async fn an_account_without_copilot_opens_no_session() {
        let (_dir, _home, server, copilot) = fixture(None).await;
        server.respond(USER, "200 OK", json!({ "chat_enabled": false }).to_string());
        let refused = sign_in(&copilot, Lifetime::Run).await.unwrap_err();
        assert!(matches!(
            refused,
            CopilotError::SignIn(SignInError::NoCopilot)
        ));
        assert!(!copilot.signed_in());
    }

    #[tokio::test]
    async fn tokens_are_renewed_before_they_expire_and_an_ended_renewal_signs_out() {
        let (_dir, _home, server, copilot) = fixture(Some(60)).await;
        sign_in(&copilot, Lifetime::Run).await.unwrap();
        server.respond(
            TOKEN,
            "200 OK",
            json!({ "access_token": "ghu_2", "refresh_token": "ghr_2", "expires_in": 28800 })
                .to_string(),
        );
        let mut answer = settings("gpt-4.1");
        copilot.authorize(&mut answer).await.unwrap();
        assert_eq!(answer.api_key.as_deref(), Some("ghu_2"));
        assert!(
            server
                .requests()
                .iter()
                .any(|r| r.contains("refresh_token=ghr_1"))
        );

        // Renewed again only near its end.
        copilot.authorize(&mut answer).await.unwrap();
        let renewals = server
            .requests()
            .iter()
            .filter(|r| r.contains("grant_type=refresh_token"))
            .count();
        assert_eq!(renewals, 1);

        lock(&copilot.state).session.as_mut().unwrap().expires_at = Some(Instant::now());
        server.respond(
            TOKEN,
            "200 OK",
            json!({ "error": "bad_refresh_token" }).to_string(),
        );
        let ended = copilot.authorize(&mut answer).await.unwrap_err();
        assert!(matches!(ended, CopilotError::SignIn(SignInError::Ended)));
        assert!(!copilot.signed_in());
    }

    #[tokio::test]
    async fn a_kept_session_survives_a_restart_until_a_sign_out() {
        let (_dir, home, server, copilot) = fixture(Some(28800)).await;
        sign_in(&copilot, Lifetime::Kept).await.unwrap();
        let file = fs::read_to_string(home.data_dir().join(SESSION_FILE)).unwrap();
        assert!(file.contains("ghr_1"), "{file}");
        assert!(
            !file.contains("ghu_1"),
            "an expiring token is renewed, not kept: {file}"
        );
        copilot.close();

        let restarted = copilot_for(&home, &server);
        assert_eq!(restarted.status().signed_in.as_deref(), Some("octo-admin"));
        assert!(restarted.status().kept);
        server.respond(
            TOKEN,
            "200 OK",
            json!({ "access_token": "ghu_3", "refresh_token": "ghr_3", "expires_in": 28800 })
                .to_string(),
        );
        let mut answer = settings("gpt-4.1");
        restarted.authorize(&mut answer).await.unwrap();
        assert_eq!(answer.api_key.as_deref(), Some("ghu_3"));
        let file = fs::read_to_string(home.data_dir().join(SESSION_FILE)).unwrap();
        assert!(file.contains("ghr_3"), "rewritten at each renewal: {file}");

        assert!(restarted.sign_out().forgotten);
        assert!(!home.data_dir().join(SESSION_FILE).exists());
        assert!(!copilot_for(&home, &server).signed_in());
    }

    #[tokio::test]
    async fn a_token_that_does_not_expire_is_kept_itself() {
        let (_dir, home, server, copilot) = fixture(None).await;
        sign_in(&copilot, Lifetime::Kept).await.unwrap();
        let restarted = copilot_for(&home, &server);
        let mut answer = settings("gpt-4.1");
        restarted.authorize(&mut answer).await.unwrap();
        assert_eq!(answer.api_key.as_deref(), Some("ghu_1"));
        assert!(
            !server
                .requests()
                .iter()
                .any(|r| r.contains("grant_type=refresh_token"))
        );
    }

    #[tokio::test]
    async fn a_restarted_kelpy_goes_on_with_the_session_handed_over() {
        let (_dir, home, server, before) = fixture(Some(28800)).await;
        sign_in(&before, Lifetime::Run).await.unwrap();
        let state = serde_json::to_string(&before.handed_over().unwrap()).unwrap();
        let after = copilot_for(&home, &server);
        assert!(!after.signed_in());
        after.take_over(serde_json::from_str(&state).unwrap());
        assert!(!after.status().kept);
        let mut answer = settings("gpt-4.1");
        after.authorize(&mut answer).await.unwrap();
        assert_eq!(answer.api_key.as_deref(), Some("ghu_1"));
    }

    #[tokio::test]
    async fn a_sign_out_or_a_newer_sign_in_ends_a_code_sign_in_under_way() {
        let (_dir, _home, server, copilot) = fixture(None).await;
        server.respond(
            TOKEN,
            "200 OK",
            json!({ "error": "authorization_pending" }).to_string(),
        );
        let first = copilot
            .start_code(Client::VsCode, "acme.ghe.com", Lifetime::Run)
            .await
            .unwrap();
        let second = copilot
            .start_code(Client::Kelpy, "github.com", Lifetime::Run)
            .await
            .unwrap();
        assert!(matches!(
            copilot.finish_code(first).await,
            Err(CopilotError::Abandoned)
        ));
        copilot.sign_out();
        assert!(matches!(
            copilot.finish_code(second).await,
            Err(CopilotError::Abandoned)
        ));
        assert!(matches!(
            copilot
                .start_code(Client::Kelpy, "evil.com", Lifetime::Run)
                .await,
            Err(CopilotError::InvalidDomain)
        ));
    }

    #[tokio::test]
    async fn an_approved_sign_in_still_reading_the_account_gives_way_to_a_newer_one() {
        let (_dir, _home, server, copilot) = fixture(None).await;
        let copilot = std::sync::Arc::new(copilot);
        // The first account is approved, then waits for its plan to be read.
        let gate = server.hold(USER);
        let first = copilot
            .start_code(Client::Kelpy, "github.com", Lifetime::Run)
            .await
            .unwrap();
        let finishing = tokio::spawn({
            let copilot = std::sync::Arc::clone(&copilot);
            async move { copilot.finish_code(first).await }
        });
        server.received("copilot_internal/user").await;

        // Meanwhile a sign-in with another account starts: the first must not open its session after it.
        server.respond(
            TOKEN,
            "200 OK",
            json!({ "access_token": "ghu_2" }).to_string(),
        );
        server.respond(
            "GET /user",
            "200 OK",
            json!({ "login": "octo-second" }).to_string(),
        );
        let second = copilot
            .start_code(Client::Kelpy, "github.com", Lifetime::Run)
            .await
            .unwrap();
        gate.open();
        assert!(matches!(
            finishing.await.unwrap(),
            Err(CopilotError::Abandoned)
        ));
        assert!(!copilot.signed_in());
        assert_eq!(copilot.finish_code(second).await.unwrap(), "octo-second");
        assert_eq!(
            lock(&copilot.state)
                .session
                .as_ref()
                .unwrap()
                .tokens
                .access_token,
            "ghu_2"
        );

        // A sign-out while an approved sign-in reads the account ends it too. (The plan's gate is open for good: this
        // time the login waits.)
        let gate = server.hold("GET /user");
        let requests = server.requests().len();
        let third = copilot
            .start_code(Client::Kelpy, "github.com", Lifetime::Run)
            .await
            .unwrap();
        let finishing = tokio::spawn({
            let copilot = std::sync::Arc::clone(&copilot);
            async move { copilot.finish_code(third).await }
        });
        let arrived = async {
            while server.requests()[requests..]
                .iter()
                .all(|request| !request.starts_with("GET /user "))
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), arrived)
            .await
            .unwrap();
        copilot.sign_out();
        assert!(matches!(
            finishing.await.unwrap(),
            Err(CopilotError::Abandoned)
        ));
        drop(gate);
        assert!(!copilot.signed_in());
    }

    #[tokio::test]
    async fn a_late_refusal_for_an_account_signed_out_since_leaves_the_newer_session() {
        let (_dir, _home, server, copilot) = fixture(None).await;
        let copilot = std::sync::Arc::new(copilot);
        sign_in(&copilot, Lifetime::Run).await.unwrap();
        // The first account's plan is read, and its answer is late.
        let gate = server.hold(USER);
        let requests = server.requests().len();
        let reading = tokio::spawn({
            let copilot = std::sync::Arc::clone(&copilot);
            async move { copilot.plan().await }
        });
        let arrived = async {
            while server.requests()[requests..]
                .iter()
                .all(|request| !request.starts_with(USER))
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), arrived)
            .await
            .unwrap();

        // Meanwhile another account signs in; then GitHub refuses the first one's token.
        lock(&copilot.state).session = Some(Session::new(
            Client::Kelpy,
            "github.com".to_owned(),
            "octo-second".to_owned(),
            Tokens {
                access_token: "ghu_2".to_owned(),
                refresh_token: None,
                expires_in: None,
            },
            Lifetime::Run,
        ));
        server.respond(USER, "401 Unauthorized", json!({}).to_string());
        gate.open();
        assert!(matches!(
            reading.await.unwrap(),
            Err(CopilotError::SignIn(SignInError::Ended))
        ));
        assert_eq!(copilot.status().signed_in.as_deref(), Some("octo-second"));

        // Refused for the session itself, it ends.
        assert!(copilot.plan().await.is_err());
        assert!(!copilot.signed_in());
    }

    #[tokio::test]
    async fn a_code_not_approved_in_time_expires() {
        let (_dir, _home, server, copilot) = fixture(None).await;
        server.respond(
            TOKEN,
            "200 OK",
            json!({ "error": "authorization_pending" }).to_string(),
        );
        let mut code = copilot
            .start_code(Client::Kelpy, "github.com", Lifetime::Run)
            .await
            .unwrap();
        code.deadline = tokio::time::Instant::now() + Duration::from_millis(100);
        let expired = tokio::time::timeout(Duration::from_secs(3), copilot.finish_code(code)).await;
        assert!(matches!(
            expired,
            Ok(Err(CopilotError::SignIn(SignInError::Expired)))
        ));
    }
}
