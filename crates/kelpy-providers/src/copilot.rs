//! GitHub Copilot: signing in with GitHub's device flow, and the plan's models, prices and credits.
//!
//! Two clients sign in ([`Client`]): Kelpy's own GitHub App, *Kelpy AI*, which is GitHub's program for apps acting
//! for a user, and VS Code's Copilot extension, as other tools do. Either way GitHub issues a user token, which Kelpy
//! sends as it is, as Bearer: to GitHub's API for the plan, and to the Copilot API the plan names for the models and
//! the answers. The older exchange for a Copilot token is not used: GitHub refuses it to other clients. Each model
//! names the APIs it answers on; Kelpy speaks one of them ([`Model::protocol`]). These functions speak the protocol;
//! keeping the session is up to the caller.

use std::time::Duration;

use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{ChatMessage, ChatRequest, Protocol, Provider, ProviderError, body, network_error};

/// GitHub's Copilot API for any plan: the address until the plan names its own, which then takes its place.
pub const DEFAULT_API: &str = "https://api.githubcopilot.com";
/// Kelpy's GitHub App, *Kelpy AI*: device flow on, no permission, no secret.
const KELPY_CLIENT: &str = "Iv23lixZV3y1y8rSLjGy";
/// VS Code's Copilot extension.
const VS_CODE_CLIENT: &str = "Iv1.b507a08c87ecfe98";
/// Asked by VS Code's client; Kelpy's app has no scopes and ignores it.
const SCOPE: &str = "read:user";
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
/// How long a code can be approved when GitHub does not say.
const DEFAULT_CODE_LIFETIME: Duration = Duration::from_secs(15 * 60);
/// The wait between two questions to GitHub when it does not set one.
const DEFAULT_INTERVAL: Duration = Duration::from_secs(5);
/// What GitHub adds to the wait when asked too often.
pub const SLOW_DOWN: Duration = Duration::from_secs(5);
/// The version of VS Code and of its Copilot extension that requests signed in as VS Code name.
const VS_CODE_VERSION: &str = "vscode/1.107.0";
const VS_CODE_PLUGIN_VERSION: &str = "copilot-chat/0.35.0";
/// How long the plan or the model list may take: small requests that a panel waits for.
const LIST_TIME: Duration = Duration::from_secs(15);
/// Token prices are per this many tokens unless the list says otherwise.
const MILLION: f64 = 1_000_000.0;

/// Who signs in to GitHub for Kelpy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Client {
    /// Kelpy's own GitHub App: GitHub's program for apps. Kelpy shows by its own name, and an organization's owners
    /// allow or suspend it.
    Kelpy,
    /// VS Code's Copilot extension: no registration, but not GitHub's program for apps, and it may stop working.
    VsCode,
}

impl Client {
    fn id(self) -> &'static str {
        match self {
            Self::Kelpy => KELPY_CLIENT,
            Self::VsCode => VS_CODE_CLIENT,
        }
    }

    /// The headers every request to the Copilot API carries for this client, besides the token.
    pub fn headers(self) -> Vec<(&'static str, String)> {
        match self {
            Self::Kelpy => vec![
                ("copilot-integration-id", "copilot-developer-cli".to_owned()),
                (
                    "editor-version",
                    concat!("Kelpy/", env!("CARGO_PKG_VERSION")).to_owned(),
                ),
            ],
            Self::VsCode => vec![
                ("copilot-integration-id", "vscode-chat".to_owned()),
                ("editor-version", VS_CODE_VERSION.to_owned()),
                ("editor-plugin-version", VS_CODE_PLUGIN_VERSION.to_owned()),
            ],
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SignInError {
    #[error("the sign-in with GitHub was cancelled")]
    Denied,
    #[error("the code was not approved in time: start the sign-in again")]
    Expired,
    #[error("the GitHub sign-in has ended: sign in again")]
    Ended,
    #[error("sign-in with a code is not enabled for this GitHub app")]
    NoDeviceFlow,
    #[error(
        "this GitHub account has no Copilot plan that Kelpy can use: start one, Copilot Free included, at https://github.com/features/copilot"
    )]
    NoCopilot,
    #[error("GitHub named a Copilot address Kelpy does not trust: {0}")]
    UntrustedApi(String),
    #[error("GitHub refused the request: {0}")]
    Refused(String),
    #[error(transparent)]
    Provider(#[from] ProviderError),
}

/// Where GitHub is: GitHub.com, or a GitHub Enterprise tenant on `ghe.com`, or fakes in tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    /// The site the code is approved on, such as `https://github.com`.
    pub site: String,
    /// GitHub's API, such as `https://api.github.com`.
    pub api: String,
}

impl Endpoints {
    /// The endpoints of `domain`, `github.com` or a tenant such as `acme.ghe.com` (see [`domain`]).
    pub fn of(domain: &str) -> Self {
        Self {
            site: format!("https://{domain}"),
            api: format!("https://api.{domain}"),
        }
    }
}

/// The GitHub domain a user typed: `github.com`, or a GitHub Enterprise tenant such as `acme.ghe.com` (also given as
/// `acme`, or as an address). `None` for anything else.
pub fn domain(typed: &str) -> Option<String> {
    let typed = typed.trim().to_ascii_lowercase();
    let host = typed
        .strip_prefix("https://")
        .unwrap_or(&typed)
        .trim_end_matches('/');
    if host.is_empty() || host == "github.com" || host == "www.github.com" {
        return Some("github.com".to_owned());
    }
    let tenant = host.strip_suffix(".ghe.com").unwrap_or(host);
    let valid = !tenant.is_empty()
        && tenant.len() <= 63
        && !tenant.starts_with('-')
        && !tenant.ends_with('-')
        && tenant
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    valid.then(|| format!("{tenant}.ghe.com"))
}

/// A code for the user to approve.
pub struct DeviceCode {
    /// The page where the code is entered.
    pub verification_uri: String,
    pub user_code: String,
    /// How often GitHub may be asked whether the code was approved.
    pub interval: Duration,
    /// How long the code can be approved.
    pub lifetime: Duration,
    device_code: String,
}

/// The tokens of a session. Not `Debug`, so they cannot end up in a log.
pub struct Tokens {
    pub access_token: String,
    /// Renews the access token; none when it does not expire.
    pub refresh_token: Option<String>,
    /// Seconds the access token stays valid; none when it does not expire.
    pub expires_in: Option<u64>,
}

/// What a question about a code brings back.
pub enum Poll {
    /// Not approved yet.
    Waiting,
    /// Not approved yet, and GitHub asks to wait longer between questions.
    SlowDown,
    Approved(Tokens),
}

/// The Copilot plan of the account, as GitHub tells it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Plan {
    /// Such as `free`, `individual`, `individual_pro`, `business`, `enterprise`.
    pub plan: Option<String>,
    /// The Copilot API that answers for this plan.
    pub api: String,
    /// This month's allowance for the models that cost, when GitHub tells it.
    pub allowance: Option<Allowance>,
    /// When the allowance starts again, as a date such as `2027-01-01`.
    pub resets: Option<String>,
}

/// What the plan allows each month for the models that cost.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Allowance {
    /// `credits`, billed by tokens at each model's price; or `requests`, by each model's multiplier.
    pub unit: &'static str,
    pub entitlement: f64,
    pub used: f64,
    pub unlimited: bool,
    /// More can be used past the entitlement, paid apart.
    pub overage: bool,
}

/// A model of the plan.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Model {
    pub id: String,
    pub name: String,
    pub vendor: Option<String>,
    /// Its price in credits per million tokens; none when the list does not say. All zero for an included model.
    pub prices: Option<Prices>,
    /// On a plan billed in premium requests, how many each request uses: 0 for an included model, 1, 10.
    pub multiplier: Option<f64>,
    /// Its context window, in tokens, when the list says.
    pub window: Option<u64>,
    /// The longest answer it writes, in tokens, when the list says.
    pub max_output: Option<u64>,
    pub vision: bool,
    pub tools: bool,
    /// The API Kelpy speaks with it, among those it answers on.
    #[serde(skip)]
    pub protocol: Protocol,
}

/// A model's price, in credits per million tokens.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Prices {
    pub input: f64,
    pub output: f64,
    pub cache_read: Option<f64>,
}

impl Prices {
    pub fn included(&self) -> bool {
        self.input == 0.0 && self.output == 0.0
    }
}

/// GitHub's requests, with Kelpy's HTTP client.
pub struct Copilot<'a> {
    client: &'a reqwest::Client,
    endpoints: &'a Endpoints,
}

impl Provider {
    pub fn copilot<'a>(&'a self, endpoints: &'a Endpoints) -> Copilot<'a> {
        Copilot {
            client: &self.client,
            endpoints,
        }
    }
}

impl Copilot<'_> {
    /// Asks GitHub for a code for `client` to approve.
    pub async fn device_code(&self, client: Client) -> Result<DeviceCode, SignInError> {
        #[derive(Deserialize)]
        struct Issued {
            device_code: String,
            user_code: String,
            verification_uri: String,
            expires_in: Option<u64>,
            interval: Option<u64>,
        }

        let answer = self
            .form(
                "login/device/code",
                &[("client_id", client.id()), ("scope", SCOPE)],
            )
            .await?;
        if let Some(error) = answer["error"].as_str() {
            return Err(match error {
                "device_flow_disabled" => SignInError::NoDeviceFlow,
                other => SignInError::Refused(other.to_owned()),
            });
        }
        let issued: Issued = serde_json::from_value(answer)
            .map_err(|error| ProviderError::Protocol(format!("invalid device code: {error}")))?;
        Ok(DeviceCode {
            verification_uri: issued.verification_uri,
            user_code: issued.user_code,
            interval: issued
                .interval
                .filter(|seconds| *seconds > 0)
                .map_or(DEFAULT_INTERVAL, Duration::from_secs),
            lifetime: issued
                .expires_in
                .filter(|seconds| *seconds > 0)
                .map_or(DEFAULT_CODE_LIFETIME, Duration::from_secs),
            device_code: issued.device_code,
        })
    }

    /// Asks once whether `code`, issued for `client`, was approved.
    pub async fn poll(&self, client: Client, code: &DeviceCode) -> Result<Poll, SignInError> {
        let answer = self
            .form(
                "login/oauth/access_token",
                &[
                    ("client_id", client.id()),
                    ("device_code", &code.device_code),
                    ("grant_type", DEVICE_GRANT),
                ],
            )
            .await?;
        Ok(match answer["error"].as_str() {
            None => Poll::Approved(tokens(answer)?),
            Some("authorization_pending") => Poll::Waiting,
            Some("slow_down") => Poll::SlowDown,
            Some("expired_token") => return Err(SignInError::Expired),
            Some("access_denied") => return Err(SignInError::Denied),
            Some(other) => return Err(SignInError::Refused(other.to_owned())),
        })
    }

    /// New tokens for a session of `client` whose access token expires. Any refusal ends the session.
    pub async fn refresh(
        &self,
        client: Client,
        refresh_token: &str,
    ) -> Result<Tokens, SignInError> {
        let answer = self
            .form(
                "login/oauth/access_token",
                &[
                    ("client_id", client.id()),
                    ("grant_type", "refresh_token"),
                    ("refresh_token", refresh_token),
                ],
            )
            .await
            .map_err(|error| match error {
                SignInError::Provider(ProviderError::Api {
                    status: Some(400..500),
                    ..
                }) => SignInError::Ended,
                other => other,
            })?;
        if answer["error"].is_string() {
            return Err(SignInError::Ended);
        }
        let mut renewed = tokens(answer)?;
        // GitHub sends a new refresh token each time; should it not, the old one stays in use.
        if renewed.refresh_token.is_none() {
            renewed.refresh_token = Some(refresh_token.to_owned());
        }
        Ok(renewed)
    }

    /// The login of the account the token belongs to.
    pub async fn login(&self, token: &str) -> Result<String, SignInError> {
        let user = self
            .get(&format!("{}/user", self.endpoints.api), token)
            .await?;
        user["login"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| ProviderError::Protocol("GitHub's user has no login".into()).into())
    }

    /// The account's Copilot plan. An account without one, or whose plan does not allow chat, is refused, and so is
    /// a Copilot address that is not GitHub's.
    pub async fn plan(&self, token: &str) -> Result<Plan, SignInError> {
        let url = format!("{}/copilot_internal/user", self.endpoints.api);
        let user = match self.get(&url, token).await {
            Err(SignInError::Provider(ProviderError::Api {
                status: Some(401), ..
            })) => return Err(SignInError::Ended),
            Err(SignInError::Provider(ProviderError::Api {
                status: Some(403 | 404),
                ..
            })) => return Err(SignInError::NoCopilot),
            other => other?,
        };
        if user["chat_enabled"] == false {
            return Err(SignInError::NoCopilot);
        }
        let api = user["endpoints"]["api"]
            .as_str()
            .ok_or(SignInError::NoCopilot)?
            .trim_end_matches('/')
            .to_owned();
        if !trusted(&api, self.endpoints) {
            return Err(SignInError::UntrustedApi(api));
        }
        Ok(Plan {
            plan: user["copilot_plan"].as_str().map(str::to_owned),
            api,
            allowance: allowance(&user),
            resets: user["quota_reset_date"].as_str().map(str::to_owned),
        })
    }

    async fn form(&self, path: &str, form: &[(&str, &str)]) -> Result<Value, SignInError> {
        let request = self
            .client
            .post(format!("{}/{path}", self.endpoints.site))
            .header("accept", "application/json")
            .form(form);
        read_json(request).await
    }

    async fn get(&self, url: &str, token: &str) -> Result<Value, SignInError> {
        let request = self
            .client
            .get(url)
            .bearer_auth(token)
            .header("accept", "application/json")
            .timeout(LIST_TIME);
        read_json(request).await
    }
}

impl Provider {
    /// The models the plan offers at the Copilot API `api`, in Copilot's order: those offered for choice, and not
    /// disabled by the organization.
    pub async fn copilot_models(
        &self,
        api: &str,
        client: Client,
        token: &str,
    ) -> Result<Vec<Model>, ProviderError> {
        self.copilot_list(api, token, &client.headers()).await
    }

    /// The model `settings` name, from its plan's list.
    pub(crate) async fn copilot_model(
        &self,
        settings: &crate::Settings,
    ) -> Result<Option<Model>, ProviderError> {
        let token = settings
            .api_key
            .as_deref()
            .ok_or(ProviderError::MissingKey { variable: None })?;
        let models = self
            .copilot_list(settings.base_url()?, token, &settings.headers)
            .await?;
        Ok(models.into_iter().find(|model| model.id == settings.model))
    }

    async fn copilot_list(
        &self,
        api: &str,
        token: &str,
        headers: &[(&'static str, String)],
    ) -> Result<Vec<Model>, ProviderError> {
        let request = headers.iter().fold(
            self.client
                .get(format!("{}/models", api.trim_end_matches('/')))
                .bearer_auth(token)
                .timeout(LIST_TIME),
            |request, (name, value)| request.header(*name, value),
        );
        let response = request.send().await.map_err(network_error)?;
        if !response.status().is_success() {
            return Err(refusal(crate::api_error(response).await));
        }
        let body = body::read(response, body::MAX_BODY).await?;
        let list: Value = serde_json::from_slice(&body)
            .map_err(|error| ProviderError::Protocol(format!("not a list of models: {error}")))?;
        Ok(models_in(&list))
    }
}

/// Adds what the Copilot API asks of an answer's request: whether the user asked it or Kelpy goes on after a tool,
/// and whether it shows images.
pub(crate) fn request_headers(
    request: reqwest::RequestBuilder,
    chat: &ChatRequest<'_>,
) -> reqwest::RequestBuilder {
    let initiator = match chat.messages.last() {
        Some(ChatMessage::Tool(_)) => "agent",
        _ => "user",
    };
    let request = request.header("x-initiator", initiator);
    if chat.messages.iter().any(ChatMessage::has_images) {
        request.header("copilot-vision-request", "true")
    } else {
        request
    }
}

/// A refusal of the Copilot API in the user's terms, where its status says more than its message.
pub(crate) fn refusal(error: ProviderError) -> ProviderError {
    let ProviderError::Api {
        status: Some(status),
        message,
    } = &error
    else {
        return error;
    };
    let told = match status {
        401 => "the GitHub sign-in has ended: sign in again",
        402 => {
            "this month's Copilot credits are used up: choose an included model, or allow more in GitHub's Copilot \
             settings"
        }
        403 if message.to_lowercase().contains("polic") => {
            "the organization's Copilot policy does not allow this model"
        }
        466 => {
            "GitHub's Copilot no longer accepts this client: sign in again, with Kelpy's GitHub app"
        }
        _ => return error,
    };
    ProviderError::Api {
        status: Some(*status),
        message: told.to_owned(),
    }
}

/// Whether `api` is a Copilot address of GitHub: `*.githubcopilot.com`, a tenant's `copilot-api.*.ghe.com`, or, for
/// fakes, the host of GitHub's API itself.
fn trusted(api: &str, endpoints: &Endpoints) -> bool {
    let Ok(url) = Url::parse(api) else {
        return false;
    };
    let host = url.host_str().unwrap_or_default();
    let same_as_api = Url::parse(&endpoints.api)
        .is_ok_and(|github| github.host_str() == Some(host) && github.port() == url.port());
    same_as_api
        || (url.scheme() == "https"
            && url.port().is_none()
            && (host.ends_with(".githubcopilot.com")
                || (host.starts_with("copilot-api.") && host.ends_with(".ghe.com"))))
}

/// The tokens of a token answer.
fn tokens(answer: Value) -> Result<Tokens, SignInError> {
    let text = |name: &str| answer[name].as_str().filter(|text| !text.is_empty());
    let access_token = text("access_token")
        .ok_or_else(|| ProviderError::Protocol("no access token".into()))?
        .to_owned();
    Ok(Tokens {
        access_token,
        refresh_token: text("refresh_token").map(str::to_owned),
        expires_in: answer["expires_in"].as_u64().filter(|seconds| *seconds > 0),
    })
}

/// The month's allowance for the models that cost: `quota_snapshots.premium_interactions`, counted in credits when the
/// plan is billed by tokens.
fn allowance(user: &Value) -> Option<Allowance> {
    let quota = &user["quota_snapshots"]["premium_interactions"];
    let entitlement = quota["entitlement"].as_f64()?;
    let unlimited = quota["unlimited"] == true;
    let used = quota["credits_used"].as_f64().or_else(|| {
        quota["remaining"]
            .as_f64()
            .map(|remaining| (entitlement - remaining).max(0.0))
    })?;
    Some(Allowance {
        unit: if user["token_based_billing"] == true {
            "credits"
        } else {
            "requests"
        },
        entitlement,
        used,
        unlimited,
        overage: quota["overage_permitted"] == true,
    })
}

/// The models of a Copilot model list offered for choice.
fn models_in(list: &Value) -> Vec<Model> {
    list["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|model| model["model_picker_enabled"] == true)
        .filter(|model| model["policy"]["state"] != "disabled")
        .filter(|model| {
            let kind = &model["capabilities"]["type"];
            kind.is_null() || kind == "chat"
        })
        .filter_map(|model| {
            let id = model["id"].as_str()?.to_owned();
            let capabilities = &model["capabilities"];
            let limits = &capabilities["limits"];
            let supports = &capabilities["supports"];
            Some(Model {
                name: model["name"].as_str().unwrap_or(&id).to_owned(),
                vendor: model["vendor"].as_str().map(str::to_owned),
                prices: prices(&model["billing"]),
                multiplier: model["billing"]["multiplier"].as_f64(),
                window: limits["max_context_window_tokens"]
                    .as_u64()
                    .or_else(|| limits["max_prompt_tokens"].as_u64()),
                max_output: limits["max_output_tokens"].as_u64(),
                vision: supports["vision"] == true,
                tools: supports["tool_calls"] == true,
                protocol: protocol(&model["supported_endpoints"])?,
                id,
            })
        })
        .collect()
}

/// The API Kelpy speaks with a model: the Responses API where it answers there, as OpenAI's recent models only do;
/// else Chat Completions, the one every tool of Copilot has used; else Anthropic's Messages. A model that names
/// none answers Chat Completions, as Copilot's older entries do.
fn protocol(endpoints: &Value) -> Option<Protocol> {
    let Some(endpoints) = endpoints.as_array() else {
        return Some(Protocol::ChatCompletions);
    };
    let has = |path: &str| endpoints.iter().any(|endpoint| endpoint == path);
    if has("/responses") {
        Some(Protocol::Responses)
    } else if has("/chat/completions") {
        Some(Protocol::ChatCompletions)
    } else if has("/v1/messages") {
        Some(Protocol::Messages)
    } else {
        None
    }
}

/// A model's price in credits per million tokens, from `billing.token_prices.default`.
fn prices(billing: &Value) -> Option<Prices> {
    let prices = &billing["token_prices"]["default"];
    let per = prices["batch_size"]
        .as_f64()
        .filter(|size| *size > 0.0)
        .unwrap_or(MILLION);
    let price = |name: &str| prices[name].as_f64().map(|price| price * MILLION / per);
    Some(Prices {
        input: price("input_price")?,
        output: price("output_price")?,
        cache_read: price("cache_read_price"),
    })
}

/// Sends `request` and reads its JSON answer; an error answer becomes its message.
async fn read_json(request: reqwest::RequestBuilder) -> Result<Value, SignInError> {
    let response = request.send().await.map_err(network_error)?;
    if !response.status().is_success() {
        return Err(crate::api_error(response).await.into());
    }
    let body = body::read(response, body::MAX_BODY).await?;
    serde_json::from_slice(&body).map_err(|error| ProviderError::Protocol(error.to_string()).into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Kind, Settings};
    use kelpy_test_support::FakeServer;
    use serde_json::json;

    fn endpoints(server: &FakeServer) -> Endpoints {
        Endpoints {
            site: server.url.clone(),
            api: server.url.clone(),
        }
    }

    #[test]
    fn domains_are_github_or_a_tenant_of_ghe() {
        assert_eq!(domain("").as_deref(), Some("github.com"));
        assert_eq!(domain("https://github.com/").as_deref(), Some("github.com"));
        assert_eq!(domain("acme").as_deref(), Some("acme.ghe.com"));
        assert_eq!(domain(" ACME.ghe.com ").as_deref(), Some("acme.ghe.com"));
        assert_eq!(
            domain("https://acme.ghe.com").as_deref(),
            Some("acme.ghe.com")
        );
        for wrong in [
            "evil.com",
            "acme.ghe.com.evil.com",
            "-acme",
            "a b",
            "acme.ghe.com/x",
        ] {
            assert_eq!(domain(wrong), None, "{wrong}");
        }
        let tenant = Endpoints::of("acme.ghe.com");
        assert_eq!(tenant.site, "https://acme.ghe.com");
        assert_eq!(tenant.api, "https://api.acme.ghe.com");
    }

    #[test]
    fn only_githubs_copilot_addresses_are_trusted() {
        let github = Endpoints::of("github.com");
        for api in [
            "https://api.individual.githubcopilot.com",
            "https://api.business.githubcopilot.com",
            "https://copilot-api.acme.ghe.com",
        ] {
            assert!(trusted(api, &github), "{api}");
        }
        for api in [
            "http://api.githubcopilot.com",
            "https://githubcopilot.com.evil.com",
            "https://api.githubcopilot.com:8443",
            "https://evil.ghe.com",
            "https://example.com",
            "not an address",
        ] {
            assert!(!trusted(api, &github), "{api}");
        }
    }

    #[tokio::test]
    async fn a_code_is_approved_and_the_plan_read_with_the_token() {
        let server = FakeServer::start(vec![
            (
                "POST /login/device/code",
                "200 OK",
                json!({ "device_code": "dev-1", "user_code": "ABCD-1234", "verification_uri": "https://github.com/login/device", "expires_in": 899, "interval": 5 }).to_string(),
            ),
            (
                "POST /login/oauth/access_token",
                "200 OK",
                json!({ "access_token": "ghu_1", "refresh_token": "ghr_1", "expires_in": 28800, "token_type": "bearer", "scope": "" }).to_string(),
            ),
            (
                "GET /user",
                "200 OK",
                json!({ "login": "octo-admin" }).to_string(),
            ),
        ])
        .await;
        server.respond_once(
            "POST /login/oauth/access_token",
            "200 OK",
            json!({ "error": "authorization_pending" }).to_string(),
        );
        server.respond_once(
            "POST /login/oauth/access_token",
            "200 OK",
            json!({ "error": "slow_down", "interval": 10 }).to_string(),
        );
        let endpoints = endpoints(&server);
        let provider = Provider::new().unwrap();
        let copilot = provider.copilot(&endpoints);
        let code = copilot.device_code(Client::Kelpy).await.unwrap();
        assert_eq!(code.user_code, "ABCD-1234");
        assert_eq!(code.interval, Duration::from_secs(5));
        assert_eq!(code.lifetime, Duration::from_secs(899));
        assert!(matches!(
            copilot.poll(Client::Kelpy, &code).await,
            Ok(Poll::Waiting)
        ));
        assert!(matches!(
            copilot.poll(Client::Kelpy, &code).await,
            Ok(Poll::SlowDown)
        ));
        let Ok(Poll::Approved(tokens)) = copilot.poll(Client::Kelpy, &code).await else {
            panic!("not approved");
        };
        assert_eq!(tokens.access_token, "ghu_1");
        assert_eq!(tokens.refresh_token.as_deref(), Some("ghr_1"));
        assert_eq!(tokens.expires_in, Some(28800));
        let requests = server.requests();
        assert!(requests[0].contains(&format!("client_id={KELPY_CLIENT}")));
        assert!(
            requests[0]
                .to_lowercase()
                .contains("accept: application/json")
        );
        assert!(requests[1].contains("device_code=dev-1"));
        assert!(
            requests[1]
                .contains("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code")
        );

        assert_eq!(copilot.login("ghu_1").await.unwrap(), "octo-admin");
        assert!(
            server.requests()[4]
                .to_lowercase()
                .contains("authorization: bearer ghu_1")
        );
    }

    #[tokio::test]
    async fn codes_refused_expired_or_disabled_say_why() {
        let server = FakeServer::start(vec![(
            "POST /login/device/code",
            "200 OK",
            json!({ "error": "device_flow_disabled" }).to_string(),
        )])
        .await;
        let endpoints = endpoints(&server);
        let provider = Provider::new().unwrap();
        let copilot = provider.copilot(&endpoints);
        assert!(matches!(
            copilot.device_code(Client::VsCode).await,
            Err(SignInError::NoDeviceFlow)
        ));
        let code = DeviceCode {
            verification_uri: String::new(),
            user_code: String::new(),
            interval: DEFAULT_INTERVAL,
            lifetime: DEFAULT_CODE_LIFETIME,
            device_code: "d".into(),
        };
        for (error, expected) in [
            ("expired_token", "not approved in time"),
            ("access_denied", "cancelled"),
        ] {
            server.respond_once(
                "POST /login/oauth/access_token",
                "200 OK",
                json!({ "error": error }).to_string(),
            );
            let Err(refused) = copilot.poll(Client::VsCode, &code).await else {
                panic!("{error} accepted");
            };
            assert!(refused.to_string().contains(expected), "{refused}");
        }
    }

    #[tokio::test]
    async fn a_refused_renewal_ends_the_session() {
        let server = FakeServer::start(vec![(
            "POST /login/oauth/access_token",
            "200 OK",
            json!({ "access_token": "ghu_2", "expires_in": 28800 }).to_string(),
        )])
        .await;
        let endpoints = endpoints(&server);
        let provider = Provider::new().unwrap();
        let copilot = provider.copilot(&endpoints);
        let renewed = copilot.refresh(Client::Kelpy, "ghr_1").await.unwrap();
        assert_eq!(renewed.access_token, "ghu_2");
        assert_eq!(renewed.refresh_token.as_deref(), Some("ghr_1"));
        assert!(server.requests()[0].contains("grant_type=refresh_token"));

        server.respond_once(
            "POST /login/oauth/access_token",
            "200 OK",
            json!({ "error": "bad_refresh_token" }).to_string(),
        );
        assert!(matches!(
            copilot.refresh(Client::Kelpy, "ghr_1").await,
            Err(SignInError::Ended)
        ));
    }

    #[tokio::test]
    async fn the_plan_gives_its_api_and_the_months_credits() {
        let user = json!({
            "copilot_plan": "individual_pro", "chat_enabled": true, "token_based_billing": true,
            "quota_reset_date": "2027-01-01",
            "endpoints": { "api": "https://api.individual.githubcopilot.com/" },
            "quota_snapshots": { "premium_interactions": {
                "entitlement": 20000, "credits_used": 16985.5, "remaining": 3014.5, "unlimited": false,
                "overage_permitted": false, "percent_remaining": 15.07 } },
        });
        let server = FakeServer::start(vec![(
            "GET /copilot_internal/user",
            "200 OK",
            user.to_string(),
        )])
        .await;
        let endpoints = endpoints(&server);
        let provider = Provider::new().unwrap();
        let plan = provider.copilot(&endpoints).plan("ghu_1").await.unwrap();
        assert_eq!(plan.plan.as_deref(), Some("individual_pro"));
        assert_eq!(plan.api, "https://api.individual.githubcopilot.com");
        assert_eq!(plan.resets.as_deref(), Some("2027-01-01"));
        assert_eq!(
            plan.allowance,
            Some(Allowance {
                unit: "credits",
                entitlement: 20000.0,
                used: 16985.5,
                unlimited: false,
                overage: false,
            })
        );

        let mut no_chat = user.clone();
        no_chat["chat_enabled"] = json!(false);
        server.respond_once("GET /copilot_internal/user", "200 OK", no_chat.to_string());
        assert!(matches!(
            provider.copilot(&endpoints).plan("ghu_1").await,
            Err(SignInError::NoCopilot)
        ));
        let mut elsewhere = user;
        elsewhere["endpoints"]["api"] = json!("https://copilot.example.com");
        server.respond_once(
            "GET /copilot_internal/user",
            "200 OK",
            elsewhere.to_string(),
        );
        assert!(matches!(
            provider.copilot(&endpoints).plan("ghu_1").await,
            Err(SignInError::UntrustedApi(_))
        ));
        server.respond_once("GET /copilot_internal/user", "404 Not Found", "{}".into());
        assert!(matches!(
            provider.copilot(&endpoints).plan("ghu_1").await,
            Err(SignInError::NoCopilot)
        ));
    }

    fn model_list() -> Value {
        json!({ "data": [
            { "id": "gpt-4.1", "name": "GPT-4.1", "vendor": "Azure OpenAI", "model_picker_enabled": true,
              "capabilities": { "type": "chat", "limits": { "max_context_window_tokens": 128000, "max_output_tokens": 16384 },
                                "supports": { "tool_calls": true, "vision": true } },
              "supported_endpoints": ["/chat/completions", "/responses"],
              "billing": { "is_premium": null, "multiplier": null,
                           "token_prices": { "default": { "input_price": 0, "output_price": 0, "batch_size": 1000000 } } } },
            { "id": "claude-haiku-4.5", "name": "Claude Haiku 4.5", "vendor": "Anthropic", "model_picker_enabled": true,
              "policy": { "state": "enabled" },
              "capabilities": { "type": "chat", "limits": { "max_prompt_tokens": 200000 }, "supports": { "tool_calls": true } },
              "supported_endpoints": ["/v1/messages", "/chat/completions"],
              "billing": { "token_prices": { "default": { "input_price": 0.1, "output_price": 0.5, "cache_read_price": 0.01, "batch_size": 1000 } } } },
            { "id": "claude-only-messages", "model_picker_enabled": true, "supported_endpoints": ["/v1/messages"] },
            { "id": "gpt-old", "model_picker_enabled": true, "billing": { "is_premium": true, "multiplier": 10 } },
            { "id": "hidden", "model_picker_enabled": false },
            { "id": "disabled", "model_picker_enabled": true, "policy": { "state": "disabled" } },
            { "id": "embeddings", "model_picker_enabled": true, "capabilities": { "type": "embeddings" } },
            { "id": "unknown-api", "model_picker_enabled": true, "supported_endpoints": ["/v2/other"] },
        ]})
    }

    #[test]
    fn models_offered_come_with_their_price_and_api() {
        let models = models_in(&model_list());
        let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "gpt-4.1",
                "claude-haiku-4.5",
                "claude-only-messages",
                "gpt-old"
            ]
        );
        assert_eq!(models[0].protocol, Protocol::Responses);
        assert!(models[0].prices.unwrap().included());
        assert_eq!(
            (models[0].window, models[0].max_output),
            (Some(128_000), Some(16_384))
        );
        assert!(models[0].vision && models[0].tools);
        let haiku = &models[1];
        assert_eq!(haiku.protocol, Protocol::ChatCompletions);
        assert_eq!(
            haiku.prices,
            Some(Prices {
                input: 100.0,
                output: 500.0,
                cache_read: Some(10.0)
            })
        );
        assert_eq!(haiku.window, Some(200_000));
        assert!(!haiku.vision);
        assert_eq!(models[2].protocol, Protocol::Messages);
        assert_eq!(models[3].protocol, Protocol::ChatCompletions);
        assert_eq!(models[3].prices, None);
        assert_eq!(models[3].multiplier, Some(10.0));
        assert_eq!(models[0].multiplier, None);
    }

    #[tokio::test]
    async fn answers_go_to_the_copilot_api_with_the_token_and_the_clients_headers() {
        let server = FakeServer::start(vec![
            ("GET /models", "200 OK", model_list().to_string()),
            (
                "POST /chat/completions",
                "200 OK",
                "data: {\"choices\":[{\"delta\":{\"content\":\"Ok\"},\"finish_reason\":\"stop\"}]}\n\n\
                 data: [DONE]\n\n"
                    .to_owned(),
            ),
        ])
        .await;
        let provider = Provider::new().unwrap();
        let models = provider
            .copilot_models(&server.url, Client::Kelpy, "ghu_1")
            .await
            .unwrap();
        assert_eq!(models.len(), 4);
        let listed = server.requests()[0].to_lowercase();
        assert!(listed.contains("authorization: bearer ghu_1"), "{listed}");
        assert!(
            listed.contains("copilot-integration-id: copilot-developer-cli"),
            "{listed}"
        );

        let settings = Settings {
            kind: Kind::Copilot,
            model: "claude-haiku-4.5".into(),
            base_url: Some(server.url.clone()),
            api_key: Some("ghu_1".into()),
            headers: Client::Kelpy.headers(),
            protocol: Some(Protocol::ChatCompletions),
            max_output: None,
        };
        let messages = vec![
            ChatMessage::user("Disks?"),
            ChatMessage::Assistant {
                text: String::new(),
                calls: vec![crate::ToolCall {
                    id: "call_1".into(),
                    name: "disk_usage".into(),
                    arguments: "{}".into(),
                }],
                replay: Vec::new(),
            },
            ChatMessage::Tool(crate::ToolResult {
                call_id: "call_1".into(),
                output: "C: 40% used".into(),
                is_error: false,
            }),
        ];
        let chat = ChatRequest {
            system: "",
            messages: &messages,
            tools: &[],
        };
        let outcome = provider.stream(&settings, &chat, |_| {}).await.unwrap();
        assert_eq!(outcome.stop, crate::StopReason::Complete);
        let sent = server.requests()[1].to_lowercase();
        assert!(sent.starts_with("post /chat/completions"), "{sent}");
        assert!(sent.contains("authorization: bearer ghu_1"), "{sent}");
        assert!(sent.contains("x-initiator: agent"), "{sent}");
        assert!(
            sent.contains("copilot-integration-id: copilot-developer-cli"),
            "{sent}"
        );
        assert!(!sent.contains("copilot-vision-request"), "{sent}");

        assert_eq!(
            provider.context_window(&settings).await.unwrap(),
            Some(200_000)
        );
        assert_eq!(provider.sees_images(&settings).await.unwrap(), Some(false));
    }

    #[tokio::test]
    async fn claude_on_messages_is_asked_with_the_token_as_bearer() {
        let server = FakeServer::start(vec![(
            "POST /v1/messages",
            "200 OK",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n".to_owned(),
        )])
        .await;
        let settings = Settings {
            kind: Kind::Copilot,
            model: "claude-only-messages".into(),
            base_url: Some(server.url.clone()),
            api_key: Some("ghu_1".into()),
            headers: Client::VsCode.headers(),
            protocol: Some(Protocol::Messages),
            max_output: Some(32_000),
        };
        let messages = vec![ChatMessage::user("Hello")];
        let chat = ChatRequest {
            system: "",
            messages: &messages,
            tools: &[],
        };
        Provider::new()
            .unwrap()
            .stream(&settings, &chat, |_| {})
            .await
            .unwrap();
        let sent = server.requests()[0].to_lowercase();
        assert!(sent.contains("authorization: bearer ghu_1"), "{sent}");
        assert!(!sent.contains("x-api-key"), "{sent}");
        assert!(sent.contains("x-initiator: user"), "{sent}");
        assert!(
            sent.contains("copilot-integration-id: vscode-chat"),
            "{sent}"
        );
        assert!(sent.contains("\"max_tokens\":32000"), "{sent}");
    }

    #[test]
    fn refusals_are_told_in_the_users_terms() {
        let api = |status, message: &str| ProviderError::Api {
            status: Some(status),
            message: message.to_owned(),
        };
        assert!(
            refusal(api(402, "quota_exceeded"))
                .to_string()
                .contains("credits are used up")
        );
        assert!(
            refusal(api(466, "client not supported"))
                .to_string()
                .contains("Kelpy's GitHub app")
        );
        assert!(
            refusal(api(403, "blocked by policy"))
                .to_string()
                .contains("policy")
        );
        assert_eq!(
            refusal(api(500, "oops")).to_string(),
            "the provider answered 500: oops"
        );
    }
}
