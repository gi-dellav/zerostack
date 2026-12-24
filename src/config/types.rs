use std::collections::HashMap;

use compact_str::CompactString;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuickModelConfig {
    pub provider: CompactString,
    pub model: CompactString,
    #[serde(default)]
    pub input_token_cost: f64,
    #[serde(default)]
    pub output_token_cost: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserve_tokens: Option<u64>,
    /// Per-model temperature override (0.0–2.0). Takes precedence over the
    /// global `temperature` setting but is overridden by `--temperature`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    /// Provider-specific JSON shallow-merged into the completion request body
    /// (e.g. OpenRouter `plugins` routing presets). Overrides the global
    /// `extra_body` for this model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_body: Option<serde_json::Value>,
    /// Per-model context window override. Takes precedence over the static
    /// model catalog but is overridden by the global `context_window` setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
}

/// Status-bar statusline layout. Up to 3 lines, each an ordered list of segments.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusLineConfig {
    #[serde(default)]
    pub lines: Vec<StatusLineLine>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StatusLineLine {
    #[serde(default)]
    pub segments: Vec<StatusLineSegment>,
}

/// Icon for a statusline item: `true` uses the item's built-in glyph, or a
/// string sets a custom one (a named icon like `branch`, or a literal glyph).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum IconSpec {
    Auto(bool),
    Custom(CompactString),
}

/// One statusline piece. `item` names the element (see `docs/CONFIG.md`).
/// `color`/`bg` are named colors or `#rrggbb`. `text` is the literal for the
/// `separator` item. `left`/`right` are powerline cap glyphs drawn before/after
/// the item. `icon` shows a glyph before the value.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StatusLineSegment {
    pub item: CompactString,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<CompactString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<CompactString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<CompactString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<CompactString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right: Option<CompactString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<IconSpec>,
    /// Force a numeric item (`tokens_input`, `tokens_output`, `cost`) to show
    /// even when its value is zero (normally hidden).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub always: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApiStyle {
    Responses,
    Completions,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomProviderConfig {
    pub provider_type: CompactString,
    pub base_url: String,
    pub api_key_env: Option<CompactString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub danger_accept_invalid_certs: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_style: Option<ApiStyle>,
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub headers: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<CompactString>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EditSystem {
    #[default]
    Similarity,
    Hashedit,
    Patch,
}

impl std::fmt::Display for EditSystem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EditSystem::Similarity => write!(f, "similarity"),
            EditSystem::Hashedit => write!(f, "hashedit"),
            EditSystem::Patch => write!(f, "patch"),
        }
    }
}

impl std::str::FromStr for EditSystem {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "similarity" => Ok(EditSystem::Similarity),
            "hashedit" => Ok(EditSystem::Hashedit),
            "patch" => Ok(EditSystem::Patch),
            _ => Err(format!(
                "unknown edit system '{}' (valid: similarity, hashedit, patch)",
                s
            )),
        }
    }
}

/// Reasoning level sent to the provider (`reasoning` config key,
/// `/reasoning <level>`). Unset (`None` at the use sites) sends nothing, so the
/// provider default applies; `Off` explicitly asks the model not to reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningLevel {
    Off,
    Minimal,
    Low,
    Medium,
    High,
    XHigh,
    Max,
}

impl ReasoningLevel {
    pub const NAMES: &'static str = "off, minimal, low, medium, high, xhigh, max";

    /// rig's provider-neutral reasoning option for this level.
    pub fn to_rig(self) -> rig::completion::Reasoning {
        use rig::completion::{Effort, Reasoning};
        match self {
            ReasoningLevel::Off => Reasoning::Off,
            ReasoningLevel::Minimal => Effort::Minimal.into(),
            ReasoningLevel::Low => Effort::Low.into(),
            ReasoningLevel::Medium => Effort::Medium.into(),
            ReasoningLevel::High => Effort::High.into(),
            ReasoningLevel::XHigh => Effort::XHigh.into(),
            ReasoningLevel::Max => Effort::Max.into(),
        }
    }

    /// Whether reasoning counts as on for the preamble and `show_reasoning`.
    /// Unset keeps the pre-level default (on); only an explicit `off` is off.
    pub fn is_active(level: Option<Self>) -> bool {
        level != Some(ReasoningLevel::Off)
    }

    /// Bare `/reasoning`: unset or off goes to medium, any level goes to off.
    pub fn toggled(level: Option<Self>) -> Self {
        match level {
            None | Some(ReasoningLevel::Off) => ReasoningLevel::Medium,
            Some(_) => ReasoningLevel::Off,
        }
    }

    /// The level `/reasoning [arg]` selects from `current`: the named level,
    /// or [`Self::toggled`] when no argument is given.
    pub fn from_arg(arg: Option<&str>, current: Option<Self>) -> Result<Self, String> {
        match arg {
            Some(word) => word.parse(),
            None => Ok(Self::toggled(current)),
        }
    }
}

impl std::fmt::Display for ReasoningLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ReasoningLevel::Off => "off",
            ReasoningLevel::Minimal => "minimal",
            ReasoningLevel::Low => "low",
            ReasoningLevel::Medium => "medium",
            ReasoningLevel::High => "high",
            ReasoningLevel::XHigh => "xhigh",
            ReasoningLevel::Max => "max",
        })
    }
}

impl std::str::FromStr for ReasoningLevel {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "off" => Ok(ReasoningLevel::Off),
            "minimal" => Ok(ReasoningLevel::Minimal),
            "low" => Ok(ReasoningLevel::Low),
            "medium" => Ok(ReasoningLevel::Medium),
            "high" => Ok(ReasoningLevel::High),
            "xhigh" => Ok(ReasoningLevel::XHigh),
            "max" => Ok(ReasoningLevel::Max),
            _ => Err(format!(
                "unknown reasoning level '{s}' (valid: {})",
                Self::NAMES
            )),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SchemeType {
    #[default]
    Full,
    Ansi,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorsConfig {
    pub chat_background: Option<CompactString>,
    pub input_background: Option<CompactString>,
    pub status_background: Option<CompactString>,
    /// Semantic role → color overrides, e.g. `{ "agent": "white",
    /// "error": "#ff5555", "tool": "yellow", "permission": "magenta" }`.
    /// Known roles: user, agent, reasoning, tool, tool_result, error,
    /// system, welcome, permission, plain.
    pub roles: Option<HashMap<String, String>>,
    #[serde(default)]
    pub scheme_type: SchemeType,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ChainConfig {
    #[serde(rename = "brainstorm-to-plan")]
    pub brainstorm_to_plan: bool,
    #[serde(rename = "plan-to-code")]
    pub plan_to_code: bool,
    #[serde(rename = "code-to-review")]
    pub code_to_review: bool,
}

impl Default for ChainConfig {
    /// Every transition is opt-in: the chain prompts are off until the user
    /// asks for them.
    fn default() -> Self {
        Self {
            brainstorm_to_plan: false,
            plan_to_code: false,
            code_to_review: false,
        }
    }
}

/// Configuration for LSP (Language Server Protocol) integration. When
/// enabled, language servers are spawned lazily for edited files and
/// diagnostics are fed back to the agent after edits.
#[cfg(feature = "lsp")]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LspConfig {
    pub enabled: bool,
    /// Per-server overrides or custom servers, keyed by name. An entry with
    /// the same name as a built-in default replaces it.
    pub servers: HashMap<String, LspServerConfig>,
}

#[cfg(feature = "lsp")]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LspServerConfig {
    /// Server binary, resolved via PATH. Empty when the entry only disables
    /// a built-in server.
    pub command: CompactString,
    pub args: Vec<CompactString>,
    /// File extensions this server handles, e.g. [".rs"].
    pub extensions: Vec<CompactString>,
    pub env: HashMap<String, String>,
    /// Server-specific `initializationOptions` sent during `initialize`.
    pub initialization: Option<serde_json::Value>,
    pub disabled: bool,
}

/// Configuration for the rtk (https://github.com/rtk-ai/rtk) output-filtering
/// proxy. When enabled, bash commands are passed through `rtk rewrite` before
/// execution so supported commands return compact output.
#[cfg(feature = "rtk")]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RtkConfig {
    pub enabled: bool,
    /// Path to the rtk binary. Defaults to `rtk` (resolved via PATH).
    pub path: Option<CompactString>,
}

#[cfg(feature = "advisor")]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AdvisorConfig {
    pub enabled: bool,
    pub model: Option<CompactString>,
    pub max_uses: Option<usize>,
    pub human_handoff: bool,
    pub advisor_kilobytes_limit: u32,
}

#[cfg(feature = "advisor")]
impl Default for AdvisorConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            model: Some(CompactString::new("deepseek-v4-pro")),
            max_uses: Some(3),
            human_handoff: true,
            advisor_kilobytes_limit: 256,
        }
    }
}
