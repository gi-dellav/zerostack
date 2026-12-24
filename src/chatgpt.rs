//! ChatGPT subscription provider, built on rig's own `providers::chatgpt`.
//!
//! rig owns the hard parts: the Codex CLI's sign-in against `auth.openai.com`
//! (browser or device code), the token store with refresh and revocation, and
//! the ChatGPT dialect of its OpenAI client, which rewrites requests the way
//! the Codex backend insists on. This module decides where the token store
//! lives, how sign-in is surfaced, which headers every request carries
//! (credential, caller identity, session), and which models to offer.

use std::sync::LazyLock;

use base64::Engine;
use reqwest::header::{AUTHORIZATION, HeaderValue, USER_AGENT};
use rig::catalog::Catalog;
use rig::client::chatgpt_models::account_models;
use rig::http_client::{
    self, Bytes, DynHttpClient, HttpClientExt, LazyBody, MultipartForm, Request, Response,
    StreamingResponse,
};
use rig::providers::auth::{AuthContext, AuthError, DeviceCodeHandler, FileTokenStore, TokenStore};
use rig::providers::chatgpt::{
    self as rig_chatgpt,
    auth::{AuthSource, Authenticator, SignInMethod, SignInPrompt, SignedOut},
};
use rig::providers::openai::{OpenAI, OpenAIConfig};
use rig::providers::registry::ProviderId;

use crate::provider::{self, HttpPurpose, ModelEntry};

/// Provider name as used in config, `--provider`, and `/provider`.
pub const PROVIDER_NAME: &str = rig_chatgpt::PROVIDER_NAME;
/// The app name OpenAI sees, the same on every install.
const APP_NAME: &str = "zerostack";
/// Where the user manages what the plan has left.
const USAGE_URL: &str = "https://chatgpt.com/settings/usage";
/// Namespaced JWT claim carrying `chatgpt_plan_type`.
const AUTH_CLAIM: &str = "https://api.openai.com/auth";
const ACCOUNT_HEADER: &str = "chatgpt-account-id";

// ── Token store ──────────────────────────────────────────────────────────────

/// Where rig keeps the sign-in, as `chatgpt/chatgpt.json` in the data directory.
fn store() -> FileTokenStore {
    FileTokenStore::new(crate::session::storage::data_dir().join("chatgpt"))
}

/// A JWT's payload, unverified (the backend verifies every request), or
/// `Null` when `token` is not a JWT.
pub fn jwt_claims(token: &str) -> serde_json::Value {
    let payload = token.split('.').nth(1).unwrap_or_default();
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// `email (plan)` of the sign-in in a token store `record`, if it names one.
pub fn account_label(record: &str) -> Option<String> {
    let record: serde_json::Value = serde_json::from_str(record).ok()?;
    let claims = jwt_claims(record["id_token"].as_str()?);
    let plan = claims[AUTH_CLAIM]["chatgpt_plan_type"].as_str();
    let plan = plan.unwrap_or("unknown plan");
    Some(format!("{} ({plan})", claims["email"].as_str()?))
}

// ── Client ───────────────────────────────────────────────────────────────────

fn http() -> anyhow::Result<DynHttpClient> {
    Ok(provider::rig_http(provider::build_http_client(
        PROVIDER_NAME,
        false,
        None,
        None,
        HttpPurpose::Completion,
    )?))
}

/// rig's sign-in over zerostack's token store. It never starts a sign-in by
/// itself: a request whose refresh token is spent fails and asks for
/// `--login` instead of printing a code mid-session.
fn authenticator() -> Authenticator {
    let handler = DeviceCodeHandler::new(|prompt| {
        println!(
            "Sign in with ChatGPT: open {} and enter code {} (do not share it). Waiting up to 15 minutes...",
            prompt.verification_uri, prompt.user_code
        );
    });
    Authenticator::new(AuthSource::OAuth, store(), handler, false).with_app_name(APP_NAME)
}

/// The transport of every ChatGPT request: puts zerostack's identity, the
/// conversation id and the credential on it, and explains a usage limit.
#[derive(Clone)]
pub(crate) struct SignedIn {
    pub(crate) auth: Authenticator,
    pub(crate) http: DynHttpClient,
}

impl SignedIn {
    /// The stored credential, refreshed when it has expired. Read from the
    /// store every time, so another process's `--logout` or `--login` counts.
    async fn credential(&self) -> http_client::Result<AuthContext> {
        self.auth.forget();
        let context = self.auth.auth_context(&self.http).await;
        context.map_err(credential_error)
    }

    async fn sign<T>(&self, mut request: Request<T>) -> http_client::Result<Request<T>> {
        let context = self.credential().await?;
        let value = |v: &str| HeaderValue::from_str(v).map_err(http_client::Error::permanent);
        let mut bearer = value(&format!("Bearer {}", context.api_key.expose()))?;
        bearer.set_sensitive(true);
        let headers = request.headers_mut();
        headers.insert(AUTHORIZATION, bearer);
        // rig's listing would send `CHATGPT_ACCOUNT_ID` here.
        headers.remove(ACCOUNT_HEADER);
        if let Some(account_id) = &context.account_id {
            headers.insert(ACCOUNT_HEADER, value(account_id)?);
        }
        headers.insert("originator", HeaderValue::from_static(APP_NAME));
        headers.insert(USER_AGENT, HeaderValue::from_static(provider::USER_AGENT));
        // The backend routes its prompt cache by this header; rig sends a
        // fresh id per request.
        headers.insert("session-id", value(&provider::conversation_id())?);
        Ok(request)
    }
}

impl HttpClientExt for SignedIn {
    fn send(
        &self,
        request: Request<Bytes>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody>>> + Send + 'static {
        let this = self.clone();
        async move { this.http.send(this.sign(request).await?).await }
    }

    fn send_multipart(
        &self,
        request: Request<MultipartForm>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody>>> + Send + 'static {
        let this = self.clone();
        async move { this.http.send_multipart(this.sign(request).await?).await }
    }

    async fn send_streaming(
        &self,
        request: Request<Bytes>,
    ) -> http_client::Result<StreamingResponse> {
        let mut reply = self.http.send_streaming(self.sign(request).await?).await;
        if let Err(http_client::Error::InvalidStatusCodeWithDetails { body, .. }) = &mut reply
            && body.contains("usage_limit_reached")
        {
            *body = format!("ChatGPT usage limit reached, see {USAGE_URL} ({body})");
        }
        reply
    }
}

/// A refresh that may work next time stays retryable, both for rig and for
/// `retry::is_retryable`; only a rejected or missing sign-in asks for a new one.
fn credential_error(error: AuthError) -> http_client::Error {
    let rejected = match &error {
        AuthError::Http(e) | AuthError::Reply { source: e, .. } if e.is_transient() => {
            return http_client::Error::transient(format!(
                "ChatGPT sign-in is temporarily unavailable: {error}"
            ));
        }
        // `refresh_token_reused` and the like, nested where rig does not look.
        AuthError::Reply { source, .. } => source
            .non_success_body()
            .is_some_and(|body| body.contains(r#""refresh_token_"#)),
        // rig: nothing stored, or the refresh token is spent.
        AuthError::Message(_) => true,
        _ => false,
    };
    http_client::Error::permanent(if rejected {
        "ChatGPT sign-in is missing or no longer valid; run `zerostack --login chatgpt`".into()
    } else {
        format!("ChatGPT credential unavailable: {error}")
    })
}

/// rig's ChatGPT client, with the transport its model listing needs.
#[derive(Clone)]
pub struct ChatGptClient {
    pub openai: OpenAI,
    signed_in: SignedIn,
}

impl ChatGptClient {
    pub(crate) fn new(http: DynHttpClient, auth: Authenticator) -> Self {
        let signed_in = SignedIn { auth, http };
        let mut config = OpenAIConfig::with_key(&rig_chatgpt::DIALECT, "");
        // zerostack's preamble is the whole system prompt, so rig's "You are
        // ChatGPT" default is dropped.
        config.instructions = None;
        Self {
            openai: config.connect(signed_in.clone()),
            signed_in,
        }
    }

    /// The models the signed-in account may use, in the backend's order.
    pub async fn list_models(&self) -> anyhow::Result<Vec<ModelEntry>> {
        // Resolved first, so a refresh is not cut off by the listing's 10 s
        // limit. Naming the endpoint keeps `CHATGPT_API_BASE` out of it.
        let mut context = self.signed_in.credential().await?;
        context.api_base = Some(self.openai.config().base_url.clone());
        let http = DynHttpClient::new(self.signed_in.clone());
        let ids = account_models(&context, &http).await?;
        let known = crate::models_catalog::catalog_entries("openai").unwrap_or(&[]);
        Ok(ids
            .into_iter()
            .map(|id| match known.iter().find(|m| m.id == id) {
                Some(entry) => unmetered(entry),
                None => unmetered(&ModelEntry {
                    display: id.clone(),
                    id,
                    ..Default::default()
                }),
            })
            .collect())
    }
}

/// The client for `--provider chatgpt`, on the stored sign-in.
pub fn build_client() -> anyhow::Result<ChatGptClient> {
    if !store().path(PROVIDER_NAME).exists() {
        anyhow::bail!("Not signed in to ChatGPT. Run `zerostack --login chatgpt` first.");
    }
    Ok(ChatGptClient::new(http()?, authenticator()))
}

// ── Sign-in and sign-out ─────────────────────────────────────────────────────

/// `--login <provider>` entry point: the browser when one can open here, else
/// (or with `device_code`) a code entered on any device.
pub async fn login_command(provider: &str, device_code: bool) -> anyhow::Result<()> {
    if provider != PROVIDER_NAME {
        anyhow::bail!("--login only supports 'chatgpt' (got '{provider}')");
    }
    authenticator()
        .sign_in(
            &http()?,
            SignInMethod::detect(device_code),
            |prompt| match prompt {
                SignInPrompt::Browser(page) => println!(
                    "Sign in with ChatGPT in your browser. If it did not open, visit:\n{}",
                    page.authorize_url
                ),
                SignInPrompt::BrowserUnavailable(why) => {
                    println!("Browser sign-in unavailable ({why}), using a device code.")
                }
            },
        )
        .await
        .map_err(|e| anyhow::anyhow!("ChatGPT sign-in failed: {e}"))?;

    // The sign-in succeeded: a record that cannot be read only loses the name.
    let record = store().load(PROVIDER_NAME).await;
    let account = record.ok().flatten().and_then(|r| account_label(&r));
    let account = account.map_or(String::new(), |a| format!(" as {a}"));
    println!("Signed in{account}. Requests use your ChatGPT plan; manage usage at {USAGE_URL}");
    println!(
        "Use it with `/provider chatgpt` or `zerostack --provider chatgpt --model {}`.",
        default_model()
    );
    Ok(())
}

/// `--logout <provider>` entry point: rig revokes the stored tokens and
/// deletes the record.
pub async fn logout_command(provider: &str) -> anyhow::Result<()> {
    if provider != PROVIDER_NAME {
        anyhow::bail!("--logout only supports 'chatgpt' (got '{provider}')");
    }
    match authenticator().sign_out(&http()?).await {
        Ok(SignedOut::NotSignedIn) => println!("No ChatGPT tokens stored."),
        Ok(SignedOut::Forgotten { revoked }) => {
            let path = store().path(PROVIDER_NAME);
            let how = revoked.map_or_else(|why| why, |()| "revoked".into());
            println!("Removed ChatGPT tokens from {} ({how}).", path.display())
        }
        Err(e) => anyhow::bail!("ChatGPT sign-out failed: {e}"),
    }
    Ok(())
}

// ── Models ───────────────────────────────────────────────────────────────────

/// Entries of the baked OpenAI catalog that rig lists for the ChatGPT
/// subscription: what startup and the picker offer without a network request.
static MODELS: LazyLock<Vec<ModelEntry>> = LazyLock::new(|| {
    let listed = |id| Catalog::builtin().get_exact(ProviderId::catalog(PROVIDER_NAME)?, id);
    crate::models_catalog::catalog_entries("openai")
        .unwrap_or(&[])
        .iter()
        .filter(|m| listed(&m.id).is_some())
        .map(unmetered)
        .collect()
});

/// `entry` at zero price: usage is metered by the plan, not per token.
fn unmetered(entry: &ModelEntry) -> ModelEntry {
    ModelEntry {
        input_price: Some(0.0),
        output_price: Some(0.0),
        ..entry.clone()
    }
}

pub fn catalog_models() -> &'static [ModelEntry] {
    MODELS.as_slice()
}

/// rig's default for a fresh sign-in (the plan's latest frontier model),
/// else the first subscription model the baked catalog carries.
pub fn default_model() -> String {
    let models = catalog_models();
    models
        .iter()
        .find(|m| m.id == rig_chatgpt::DEFAULT_MODEL)
        .or_else(|| models.first())
        .map_or(rig_chatgpt::DEFAULT_MODEL, |m| m.id.as_str())
        .to_string()
}
