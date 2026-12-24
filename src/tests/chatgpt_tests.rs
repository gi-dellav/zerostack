use std::collections::HashMap;
use std::sync::Arc;

use base64::Engine;

use crate::auth::{AuthResolver, ProviderKind};
use crate::chatgpt;
use crate::config::CustomProviderConfig;
use crate::provider::{AnyClient, create_client, resolve_provider_config};
use crate::retry::is_retryable;
use rig::http_client::{DynHttpClient, HttpClientExt};
use rig::providers::auth::{DeviceCodeHandler, MemoryTokenStore, TokenStore};
use rig::providers::chatgpt::auth::{AuthSource, Authenticator};
use rig::test_utils::{MockHttpResponse, SequencedHttpClient};

fn b64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Unsigned JWT with the given payload; the signature segment is junk.
fn fake_jwt(payload: serde_json::Value) -> String {
    format!(
        "{}.{}.sig",
        b64url(br#"{"alg":"RS256","typ":"JWT"}"#),
        b64url(payload.to_string().as_bytes())
    )
}

fn id_token() -> String {
    fake_jwt(serde_json::json!({
        "email": "me@example.com",
        "https://api.openai.com/auth": { "chatgpt_plan_type": "plus" }
    }))
}

/// A client over scripted replies, signed in with a token that never expires.
fn scripted_client(
    replies: impl IntoIterator<Item = MockHttpResponse>,
) -> (chatgpt::ChatGptClient, SequencedHttpClient) {
    let http = SequencedHttpClient::new(replies);
    let auth = Authenticator::new(
        AuthSource::AccessToken {
            access_token: "fresh-token".into(),
            account_id: Some("acct_fresh".into()),
        },
        MemoryTokenStore::default(),
        DeviceCodeHandler::default(),
        false,
    );
    let client = chatgpt::ChatGptClient::new(DynHttpClient::new(http.clone()), auth);
    (client, http)
}

/// The first item's error of a streamed completion through `client`.
async fn stream_error(client: &chatgpt::ChatGptClient) -> impl std::error::Error + 'static + use<> {
    use futures::StreamExt;
    let agent =
        rig::agent::AgentBuilder::new(client.openai.completion(chatgpt::default_model()).erase())
            .build();
    let mut stream = agent.prompt("hi").stream();
    loop {
        match stream.next().await {
            Some(Err(e)) => return e,
            Some(Ok(_)) => {}
            None => panic!("the stream should fail"),
        }
    }
}

// ── Sign-in ─────────────────────────────────────────────────────────────────

#[test]
fn account_label_names_the_signed_in_account() {
    let record = serde_json::json!({ "id_token": id_token() }).to_string();
    let label = chatgpt::account_label(&record);
    assert_eq!(label.as_deref(), Some("me@example.com (plus)"));
    // Anything else falls back to a line without a name.
    for unusable in ["", "{}", r#"{"id_token":"not-a-jwt"}"#] {
        assert_eq!(chatgpt::account_label(unusable), None);
    }
}

#[test]
fn device_code_flag_needs_login() {
    use clap::Parser;
    let parse = |args: &str| crate::cli::Cli::try_parse_from(args.split(' '));
    let cli = parse("zerostack --login chatgpt --device-code").unwrap();
    assert_eq!(cli.login.as_deref(), Some("chatgpt"));
    assert!(cli.device_code);
    assert!(!parse("zerostack --login chatgpt").unwrap().device_code);
    assert!(parse("zerostack --device-code").is_err());
}

// ── Provider wiring ─────────────────────────────────────────────────────────

#[test]
fn provider_kind_parses_chatgpt_and_resolver_needs_no_key() {
    assert_eq!(
        ProviderKind::from_name("chatgpt"),
        Some(ProviderKind::ChatGpt)
    );
    assert_eq!(
        ProviderKind::from_name("ChatGPT"),
        Some(ProviderKind::ChatGpt)
    );
    let key = AuthResolver::new(ProviderKind::ChatGpt)
        .with_config_keys(None)
        .resolve_with_env(|_| Err(std::env::VarError::NotPresent))
        .unwrap();
    assert_eq!(key, "");
}

#[test]
fn api_key_flag_is_refused_for_chatgpt() {
    let result = create_client("chatgpt", Some("sk-other"), &HashMap::new(), None);
    let error = result.err().unwrap().to_string();
    assert!(error.contains("--api-key") && error.contains("--login"));
}

fn custom_provider(name: &str, provider_type: &str) -> HashMap<String, CustomProviderConfig> {
    let config = CustomProviderConfig {
        provider_type: provider_type.into(),
        base_url: "https://example.test".into(),
        api_key_env: None,
        danger_accept_invalid_certs: None,
        api_style: None,
        headers: HashMap::new(),
        timeout_secs: None,
        model: None,
    };
    HashMap::from([(name.to_string(), config)])
}

/// A gateway someone already named `chatgpt` stays theirs.
#[test]
fn custom_provider_named_chatgpt_never_gets_a_built_in_key() {
    let custom = custom_provider("chatgpt", "openai");
    let client = create_client("chatgpt", Some("key"), &custom, None).unwrap();
    assert!(matches!(client, AnyClient::OpenAI(_)));

    let resolver =
        AuthResolver::new(ProviderKind::OpenAI).with_custom_provider_name(Some("chatgpt"));
    let env = |name: &str| Ok(format!("{name} leaked"));
    assert_eq!(resolver.resolve_with_env(env).unwrap(), "");
    let keys = HashMap::from([
        ("openai".to_string(), "leaked".to_string()),
        ("chatgpt".to_string(), "own".to_string()),
    ]);
    let resolver = resolver.with_config_keys(Some(&keys));
    assert_eq!(resolver.resolve_with_env(env).unwrap(), "own");

    let cfg = crate::config::Config {
        custom_providers: Some(custom),
        ..Default::default()
    };
    assert!(crate::provider::default_model_for_provider("chatgpt", &cfg).is_none());
}

#[test]
fn custom_provider_cannot_use_chatgpt_type() {
    let custom = custom_provider("my-chatgpt", "chatgpt");
    let err = resolve_provider_config("my-chatgpt", &custom)
        .err()
        .unwrap();
    assert!(err.to_string().contains("chatgpt"));
}

#[test]
fn completion_model_speaks_the_responses_route() {
    let (client, _) = scripted_client([]);
    let client = AnyClient::ChatGpt(client);
    assert_eq!(client.provider_name(), "chatgpt");
    // The only route the Codex backend serves.
    assert!(matches!(
        client.completion_model(chatgpt::default_model()),
        crate::provider::AnyModel::OpenAI(crate::provider::OpenAiModel::Responses(_))
    ));
}

// ── Catalog view ────────────────────────────────────────────────────────────

#[test]
fn catalog_models_are_rigs_subscription_list_with_zero_pricing() {
    let rig_ids: Vec<&str> = rig::catalog::Catalog::builtin()
        .iter()
        .filter(|s| s.provider.vendor() == "chatgpt")
        .map(|s| s.id.as_str())
        .collect();
    let openai = crate::models_catalog::catalog_entries("openai").unwrap();
    let expected = openai.iter().map(|m| m.id.as_str());
    let expected: Vec<&str> = expected.filter(|id| rig_ids.contains(id)).collect();
    let models = chatgpt::catalog_models();
    let got: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(got, expected);
    assert!(!models.is_empty());
    assert!(
        models
            .iter()
            .all(|m| m.input_price == Some(0.0) && m.output_price == Some(0.0))
    );
}

#[test]
fn catalog_entries_alias_chatgpt_to_filtered_view() {
    let via_catalog = crate::models_catalog::catalog_entries("chatgpt").unwrap();
    assert_eq!(via_catalog.len(), chatgpt::catalog_models().len());
    let m = chatgpt::default_model();
    assert!(via_catalog.iter().any(|e| e.id == m), "{m}");
    // Context window flows through for the statusline / auto-compaction.
    assert_eq!(
        crate::config::Config::catalog_context_window("chatgpt", &m),
        crate::config::Config::catalog_context_window("openai", &m)
    );
    assert_eq!(
        crate::config::Config::catalog_input_output_cost("chatgpt", &m),
        Some((0.0, 0.0))
    );
}

#[test]
fn default_model_for_provider_knows_chatgpt() {
    let cfg = crate::config::Config::default();
    let (m, costs) = crate::provider::default_model_for_provider("chatgpt", &cfg).unwrap();
    assert_eq!(m, chatgpt::default_model());
    assert_eq!(costs, Some((0.0, 0.0)));
}

// ── Requests ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn completions_carry_identity_credential_and_a_stable_session() {
    let denied = || MockHttpResponse::error(reqwest::StatusCode::BAD_REQUEST, "no");
    let (client, http) = scripted_client([denied(), denied()]);
    stream_error(&client).await;
    stream_error(&client).await;

    let sent = http.requests();
    assert_eq!(sent.len(), 2);
    let headers = &sent[0].headers;
    assert_eq!(headers["authorization"], "Bearer fresh-token");
    assert_eq!(headers["chatgpt-account-id"], "acct_fresh");
    assert_eq!(headers["originator"], "zerostack");
    assert_eq!(headers.get_all("user-agent").iter().count(), 1);
    let agent = headers["user-agent"].to_str().unwrap();
    let ours = concat!("zerostack/", env!("CARGO_PKG_VERSION"));
    assert!(agent.starts_with(ours), "{agent}");
    // One session id across requests: the backend's prompt cache routes by it.
    assert_eq!(headers["session-id"], sent[1].headers["session-id"]);
    assert_eq!(
        headers["session-id"],
        crate::provider::conversation_id().as_str()
    );
}

#[tokio::test]
async fn list_models_returns_the_accounts_models_unmetered() {
    let known = chatgpt::default_model();
    let body = serde_json::json!({
        "models": [{ "slug": "account-only-model" }, { "slug": known }]
    });
    let (client, http) = scripted_client([MockHttpResponse::success(body.to_string())]);
    let models = AnyClient::ChatGpt(client).list_models().await.unwrap();

    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["account-only-model", known.as_str()]);
    assert!(models.iter().all(|m| m.input_price == Some(0.0)));
    // A model the catalog knows keeps its catalog facts.
    let baked = chatgpt::catalog_models();
    let baked = baked.iter().find(|m| m.id == known).unwrap();
    assert_eq!(models[1].context_length, baked.context_length);

    let sent = &http.requests()[0];
    let base = rig::providers::chatgpt::DIALECT.base_url;
    assert!(sent.uri.starts_with(&format!("{base}/models")));
    assert_eq!(sent.headers["authorization"], "Bearer fresh-token");
    assert_eq!(sent.headers["originator"], "zerostack");
}

// ── Errors ──────────────────────────────────────────────────────────────────

/// The error of a completion whose expired sign-in got `refresh_reply`, and
/// whether the stored sign-in survived it.
async fn refresh_error(
    status: u16,
    refresh_reply: &str,
) -> (impl std::error::Error + 'static, bool) {
    let status = reqwest::StatusCode::from_u16(status).unwrap();
    let http = SequencedHttpClient::new([MockHttpResponse::error(status, refresh_reply)]);
    let (client, store) = stored_client(&http, 1).await;
    let before = store.load("chatgpt").await.unwrap();
    let error = stream_error(&client).await;
    let kept = store.load("chatgpt").await.unwrap() == before;
    (error, kept)
}

/// A client on a stored sign-in whose access token expires at `exp`.
async fn stored_client(
    http: &SequencedHttpClient,
    exp: i64,
) -> (chatgpt::ChatGptClient, Arc<MemoryTokenStore>) {
    let store = Arc::new(MemoryTokenStore::default());
    save_sign_in(&store, "first", exp).await;
    let auth = Authenticator::new(
        AuthSource::OAuth,
        store.clone(),
        DeviceCodeHandler::default(),
        false,
    );
    let client = chatgpt::ChatGptClient::new(DynHttpClient::new(http.clone()), auth);
    (client, store)
}

async fn save_sign_in(store: &MemoryTokenStore, account: &str, exp: i64) {
    let record = serde_json::json!({
        "access_token": format!("token-{account}"),
        "refresh_token": "rt",
        "expires_at": exp,
        "account_id": account,
    });
    store.save("chatgpt", &record.to_string()).await.unwrap();
}

#[tokio::test]
async fn transient_refresh_failure_is_retryable_and_keeps_the_sign_in() {
    // 408 is transient without any of the words `is_retryable` looks for.
    for status in [408, 429, 503] {
        let (error, kept) = refresh_error(status, "later").await;
        assert!(is_retryable(&error), "{error}");
        assert!(!error.to_string().contains("--login"), "{error}");
        assert!(kept);
    }
}

#[tokio::test]
async fn only_a_rejected_credential_asks_for_a_new_sign_in() {
    let login = "--login chatgpt";
    for (status, reply, shown) in [
        (400, r#"{"error":"invalid_grant"}"#, login),
        (401, r#"{"error":{"code":"refresh_token_reused"}}"#, login),
        (400, r#"{"error":"invalid_request"}"#, "invalid_request"),
        (403, "region blocked", "region blocked"),
    ] {
        let (error, _) = refresh_error(status, reply).await;
        assert!(!is_retryable(&error), "{error}");
        let text = error.to_string();
        assert!(text.contains(shown), "{text}");
        assert_eq!(text.contains(login), shown == login, "{text}");
    }
}

#[tokio::test]
async fn a_running_client_follows_the_stored_sign_in() {
    let denied = || MockHttpResponse::error(reqwest::StatusCode::BAD_REQUEST, "no");
    let http = SequencedHttpClient::new([denied(), denied()]);
    let (client, store) = stored_client(&http, 4_000_000_000).await;
    stream_error(&client).await;
    // Another process signs in to another account, then out.
    save_sign_in(&store, "second", 4_000_000_000).await;
    stream_error(&client).await;
    store.delete("chatgpt").await.unwrap();
    let error = stream_error(&client).await.to_string();

    let sent = http.requests();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].headers["authorization"], "Bearer token-first");
    assert_eq!(sent[1].headers["authorization"], "Bearer token-second");
    assert_eq!(sent[1].headers["chatgpt-account-id"], "second");
    assert!(error.contains("--login chatgpt"), "{error}");
}

#[tokio::test]
async fn account_header_is_only_ever_the_signed_in_one() {
    let http = SequencedHttpClient::new([MockHttpResponse::success("{}")]);
    let auth = Authenticator::new(
        AuthSource::AccessToken {
            access_token: "token".into(),
            account_id: None,
        },
        MemoryTokenStore::default(),
        DeviceCodeHandler::default(),
        false,
    );
    let signed_in = chatgpt::SignedIn {
        auth,
        http: DynHttpClient::new(http.clone()),
    };
    let request = rig::http_client::Request::post("https://example.test")
        .header("ChatGPT-Account-Id", "from-the-environment")
        .body(rig::http_client::Bytes::new())
        .unwrap();
    let _ = signed_in.send(request).await.unwrap();
    assert!(
        !http.requests()[0]
            .headers
            .contains_key("chatgpt-account-id")
    );
}

#[tokio::test]
async fn usage_limit_error_points_to_the_usage_page() {
    let body = r#"{"error":{"type":"usage_limit_reached"}}"#;
    let status = reqwest::StatusCode::TOO_MANY_REQUESTS;
    let (client, _) = scripted_client([MockHttpResponse::error(status, body)]);
    let shown = stream_error(&client).await.to_string();
    assert!(
        shown.contains("https://chatgpt.com/settings/usage"),
        "{shown}"
    );
}
