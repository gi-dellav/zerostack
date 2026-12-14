use crate::config::Config;
use crate::config::types::ReasoningLevel;

const ALL: [(&str, ReasoningLevel); 7] = [
    ("off", ReasoningLevel::Off),
    ("minimal", ReasoningLevel::Minimal),
    ("low", ReasoningLevel::Low),
    ("medium", ReasoningLevel::Medium),
    ("high", ReasoningLevel::High),
    ("xhigh", ReasoningLevel::XHigh),
    ("max", ReasoningLevel::Max),
];

#[test]
fn levels_parse_and_display_round_trip() {
    for (word, level) in ALL {
        assert_eq!(word.parse::<ReasoningLevel>(), Ok(level));
        assert_eq!(word.to_uppercase().parse::<ReasoningLevel>(), Ok(level));
        assert_eq!(level.to_string(), word);
    }
    let err = "extreme".parse::<ReasoningLevel>().unwrap_err();
    assert!(err.contains("extreme") && err.contains("xhigh"), "{err}");
}

#[test]
fn levels_map_to_rig_reasoning() {
    use rig::completion::{Effort, Reasoning};
    assert_eq!(ReasoningLevel::Off.to_rig(), Reasoning::Off);
    assert_eq!(
        ReasoningLevel::XHigh.to_rig(),
        Reasoning::Effort(Effort::XHigh)
    );
    for (word, level) in ALL.into_iter().skip(1) {
        let Reasoning::Effort(effort) = level.to_rig() else {
            panic!("{word} should map to an effort level");
        };
        assert_eq!(effort.as_str(), word);
    }
}

#[test]
fn bare_toggle_transitions() {
    use ReasoningLevel::*;
    assert_eq!(ReasoningLevel::toggled(None), Medium);
    assert_eq!(ReasoningLevel::toggled(Some(Off)), Medium);
    for (_, level) in ALL.into_iter().skip(1) {
        assert_eq!(ReasoningLevel::toggled(Some(level)), Off);
    }
    assert_eq!(ReasoningLevel::from_arg(None, Some(High)), Ok(Off));
    assert_eq!(ReasoningLevel::from_arg(Some("max"), None), Ok(Max));
    assert_eq!(ReasoningLevel::from_arg(Some("off"), Some(Low)), Ok(Off));
    assert!(ReasoningLevel::from_arg(Some("bogus"), Some(Low)).is_err());
}

#[test]
fn unset_counts_as_active_only_off_is_inactive() {
    assert!(ReasoningLevel::is_active(None));
    assert!(!ReasoningLevel::is_active(Some(ReasoningLevel::Off)));
    assert!(ReasoningLevel::is_active(Some(ReasoningLevel::Minimal)));
}

#[test]
fn config_key_parses_from_yaml_and_toml() {
    let cfg: Config = serde_yaml_ng::from_str("reasoning: high\n").unwrap();
    assert_eq!(cfg.resolve_reasoning(), Some(ReasoningLevel::High));
    let cfg: Config = toml::from_str("reasoning = \"off\"\n").unwrap();
    assert_eq!(cfg.resolve_reasoning(), Some(ReasoningLevel::Off));
    let cfg: Config = serde_yaml_ng::from_str("model: m\n").unwrap();
    assert_eq!(cfg.resolve_reasoning(), None);
    assert!(serde_yaml_ng::from_str::<Config>("reasoning: extreme\n").is_err());
    // Round-trips through serialization (project-local overrides re-serialize).
    let cfg: Config = serde_yaml_ng::from_str("reasoning: xhigh\n").unwrap();
    let json = serde_json::to_value(&cfg).unwrap();
    assert_eq!(json["reasoning"], "xhigh");
}

/// Build the main agent for a custom OpenAI-compatible Chat Completions
/// provider pointed at a local listener, send one prompt, and return the JSON
/// body that reached the wire.
async fn capture_chat_body(
    reasoning: Option<ReasoningLevel>,
    extra_body: Option<serde_json::Value>,
) -> serde_json::Value {
    use crate::agent::builder::AgentBuild;
    use crate::provider::{AnyAgent, OpenAiAgent, build_agent, create_client};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut config: Config = toml::from_str(&format!(
        r#"
provider = "mock"
model = "mock-model"

[custom_providers.mock]
provider_type = "openai"
base_url = "http://{addr}/v1"
api_style = "completions"
"#
    ))
    .unwrap();
    config.extra_body = extra_body;
    let cli = crate::cli::Cli {
        provider: Some("mock".into()),
        no_tools: true,
        ..Default::default()
    };

    let server = super::provider_tests::spawn_request_capture(listener);

    let client = create_client(
        "mock",
        Some("test-key"),
        &config.custom_providers_map(),
        None,
    )
    .unwrap();
    let context = crate::context::load_with_prompts_dirs(true, &[]);
    let model_id = cli.resolve_model(&config);
    let agent = build_agent(
        client.completion_model(model_id.to_string()),
        AgentBuild {
            cli: &cli,
            cfg: &config,
            context: &context,
            permission: None,
            ask_tx: None,
            sandbox: crate::sandbox::Sandbox::new(false, "bwrap"),
            reasoning_enabled: ReasoningLevel::is_active(reasoning),
            reasoning,
            temperature: None,
            extra_body: crate::config::resolve_extra_body(&config, &model_id),
            #[cfg(feature = "mcp")]
            mcp_manager: None,
        },
    )
    .await;
    let AnyAgent::OpenAI(OpenAiAgent::Completions(agent)) = agent else {
        panic!("expected an OpenAI Chat Completions agent");
    };
    let error = agent.prompt("hello").await.unwrap_err();
    server
        .await
        .unwrap_or_else(|failure| panic!("capture failed: {failure}; SDK error: {error}"))
        .1
}

#[tokio::test]
async fn reasoning_level_reaches_chat_completions_body() {
    let body = capture_chat_body(None, None).await;
    assert!(body.get("reasoning_effort").is_none(), "{body}");

    let body = capture_chat_body(Some(ReasoningLevel::High), None).await;
    assert_eq!(body["reasoning_effort"], "high", "{body}");

    let body = capture_chat_body(Some(ReasoningLevel::Off), None).await;
    assert_eq!(body["reasoning_effort"], "none", "{body}");
}

#[tokio::test]
async fn extra_body_reasoning_effort_wins_over_level() {
    let extra = serde_json::json!({"reasoning_effort": "low"});
    let body = capture_chat_body(Some(ReasoningLevel::High), Some(extra.clone())).await;
    assert_eq!(body["reasoning_effort"], "low", "{body}");
    let body = capture_chat_body(None, Some(extra)).await;
    assert_eq!(body["reasoning_effort"], "low", "{body}");
}
