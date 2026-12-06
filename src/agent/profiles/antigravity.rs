//! Google Antigravity CLI (`agy`). Use `agy acp` for structured prompts or
//! [`Terminal::spawn`](crate::Terminal::spawn) for a user-operated PTY.

use std::path::Path;

use super::user_input::{ArgRules, NextWord, Syntax, check_env};
use crate::agent::{
    AgentProfile, Dialog, LaunchPlan, Permissions, RpcLaunch, RpcLaunchOptions, RpcOverrides,
    RpcProtocol, ShellKind, SignInCommand, TrustPolicy,
    compatibility::{Compatibility, Evidence, EvidenceKind, Support},
};

/// The Antigravity CLI's stable-v1 ACP stdio subcommand.
pub const ANTIGRAVITY_RPC_FLAGS: &[&str] = &["acp"];

const UNATTENDED_ARGS: &[&str] = &["--dangerously-skip-permissions"];

/// Set for every launch and probe, whatever the permissions. Google's troubleshooting page
/// documents it, and the 1.5.20 program contains the name. No test has shown that it stops
/// an update.
const NO_UPDATE_ENV: &[(&str, &str)] = &[("AGY_CLI_DISABLE_AUTO_UPDATE", "true")];

fn no_update_defaults() -> impl Iterator<Item = (String, String)> {
    let defaults = NO_UPDATE_ENV.iter();
    defaults.map(|(name, value)| (name.to_string(), value.to_string()))
}

/// From `agy --help` and `agy acp --help`, 1.5.20.
const REFUSED_OPTIONS: &[&str] = &[
    "--dangerously-skip-permissions",
    "--sandbox",
    "--mode",
    "--agent",
    "--settings",
    "--remote-control",
    "--model",
    "--effort",
    "--continue",
    "-c",
    "--conversation",
    "--resume",
    "-r",
    "--project",
    "--new-project",
    "--remote-agent",
    "--print",
    "-p",
    "--prompt",
    "--input-format",
    "--output-format",
    "--gemini-dir",
    "--gemini_dir",
    "--app-data-dir",
    "--app_data_dir",
    "--cli_dir_name",
    "--cloud_code_endpoint",
    "--use_stubby_auth",
    "--login",
    "--worker",
    "--ide-mcp-port",
    "--ide_mcp_port",
    "--stdio",
];

/// Found in the 1.5.20 program. It isn't known whether Antigravity reads the folder
/// variable. By their names, the gateway ones may choose the model. Launches set the update
/// one themselves.
const MANAGED_ENV: &[&str] = &[
    "AGY_CLI_DISABLE_AUTO_UPDATE",
    "ANTIGRAVITY_APP_DATA_DIR",
    "AGY_LLM_GATEWAY_MODELS",
    "AGY_LLM_GATEWAY_TIER_FLASH",
    "AGY_LLM_GATEWAY_TIER_FLASH_LITE",
    "AGY_LLM_GATEWAY_TIER_PRO",
];

/// Go's `flag` package always takes the next word as the value of these.
const VALUE_OPTIONS: &[&str] = &[
    "--add-dir",
    "--log-file",
    "--cli_log_file",
    "--json-schema",
    "--print-timeout",
    "--prompt-interactive",
    "-i",
    "--override_user_agent_name",
];

const ARG_RULES: ArgRules = ArgRules {
    agent: "antigravity",
    syntax: Syntax::Go,
    refused: REFUSED_OPTIONS,
    refused_anywhere: &[],
    value_options: &[VALUE_OPTIONS],
    next_word: NextWord::Any,
    subcommands: &[
        "acp",
        "agent",
        "agents",
        "changelog",
        "conversations",
        "help",
        "install",
        "mcp",
        "mic-serve",
        "models",
        "plugin",
        "plugins",
        "remote-control",
        "update",
    ],
    refused_operand: None,
    config: None,
};

const LOCAL_CHECK: Evidence = Evidence {
    operation: "ACP initialize, prompt, exact-session restore, cancel and permission posture with a local model peer",
    kind: EvidenceKind::LiveCheck,
    cli_version: Some("1.5.17"),
    platform: Some("macos-aarch64"),
    source: "docs/antigravity-validation.md",
};

/// Built-in profile `antigravity`, discovered through the `agy` launcher.
///
/// Use the `acp` feature's `AcpClient` for structured prompts. For a raw PTY,
/// pass a command plan to [`Terminal::spawn`](crate::Terminal::spawn). The profile
/// supplies no startup steering or composer recognition and cannot be used with
/// [`AgentTerminal::spawn`](crate::agent::AgentTerminal::spawn).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AntigravityProfile;

impl AgentProfile for AntigravityProfile {
    fn id(&self) -> &str {
        "antigravity"
    }

    fn launchers(&self) -> &'static [&'static str] {
        &["agy"]
    }

    fn supports_managed_pty(&self) -> bool {
        false
    }

    fn compatibility(&self) -> Compatibility {
        Compatibility {
            revision: Some(env!("CARGO_PKG_VERSION")),
            pty: Support::Unsupported,
            rpc_launch: Support::Supported,
            login_check: Support::Unsupported,
            evidence: &[
                LOCAL_CHECK,
                Evidence {
                    operation: "raw PTY launch to interactive onboarding",
                    ..LOCAL_CHECK
                },
                Evidence {
                    operation: "installed CLI version through agy --version; sign-in unknown",
                    ..LOCAL_CHECK
                },
                Evidence {
                    operation: "ACP model, effort and mode changes accepted and reported, without a prompt",
                    cli_version: Some("1.5.20"),
                    ..LOCAL_CHECK
                },
                Evidence {
                    operation: "ACP initialize advertises session/resume and session/load, without a prompt",
                    cli_version: Some("1.5.20"),
                    source: "docs/agent-launch-validation.md",
                    ..LOCAL_CHECK
                },
            ],
        }
    }

    fn dialog(&self, _text: &str) -> Option<Dialog> {
        None
    }

    fn input_ready(&self, _screen: &str) -> bool {
        false
    }

    fn pending_input(&self, _screen: &str, _sent: &str) -> Option<bool> {
        None
    }

    fn display_name(&self) -> &str {
        "Antigravity"
    }

    fn homepage(&self) -> Option<&str> {
        Some("https://antigravity.google/product/antigravity-cli")
    }

    fn api_key_env(&self) -> &'static [&'static str] {
        &[
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY",
            "JETSKI_OAUTH_TOKEN",
            "AGY_LLM_GATEWAY_API_KEY",
            "AGY_LLM_GATEWAY_CLIENT_CERT",
            "AGY_LLM_GATEWAY_CLIENT_KEY",
        ]
    }

    fn routing_env(&self) -> &'static [&'static str] {
        &[
            "GOOGLE_GEMINI_BASE_URL",
            "GOOGLE_GENAI_USE_VERTEXAI",
            "GOOGLE_GENAI_USE_ENTERPRISE",
            "CLOUD_CODE_URL",
            "JETSKI_SERVICE_ENDPOINT_URL",
            "AGY_CDE_SEAMLESS_AUTH",
            "AGY_CDE_ENTERPRISE_AUTH",
            "AGY_ADC_AUTH",
            "AGY_ACP_ENABLE_GATEWAY_AUTH",
            "AGY_LLM_GATEWAY_URL",
            "AGY_LLM_GATEWAY_HEADERS",
            "AGY_LLM_GATEWAY_PROXY_URL",
            "AGY_LLM_GATEWAY_WIRE_PROTOCOL",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "GOOGLE_CLOUD_PROJECT",
            "GOOGLE_CLOUD_LOCATION",
            "GOOGLE_CLOUD_QUOTA_PROJECT",
        ]
    }

    /// Switches from the system keyring to a file. Its effect hasn't been tested.
    fn login_storage_env(&self) -> &'static [&'static str] {
        &["AGY_CLI_FORCE_FILE_TOKEN_STORAGE"]
    }

    // Chosen only by name, like `MANAGED_ENV`: the gateway ones may choose the models,
    // and the folder, if Antigravity reads it, may hold settings that do.
    fn model_list_env(&self) -> &'static [&'static str] {
        &[
            "AGY_LLM_GATEWAY_MODELS",
            "AGY_LLM_GATEWAY_TIER_FLASH",
            "AGY_LLM_GATEWAY_TIER_FLASH_LITE",
            "AGY_LLM_GATEWAY_TIER_PRO",
            "ANTIGRAVITY_APP_DATA_DIR",
        ]
    }

    fn no_update_env(&self) -> &'static [(&'static str, &'static str)] {
        NO_UPDATE_ENV
    }

    fn sign_in_command(&self) -> Option<SignInCommand> {
        Some(SignInCommand::Fixed(&["acp", "--login"]))
    }

    fn options_end(&self, args: &[String]) -> usize {
        ARG_RULES.options_end(args)
    }

    fn check_user_args(&self, args: &[String]) -> crate::Result<()> {
        ARG_RULES.check(args)
    }

    fn check_user_env(&self, name: &str) -> crate::Result<()> {
        check_env(self.id(), name, self.config_dir_env(), MANAGED_ENV)
    }

    /// Builds the raw PTY command. Unattended launches skip CLI permission prompts.
    /// Every launch turns off automatic updates with an environment default, which the
    /// host can override. Startup trust policy adds no arguments.
    fn launch(
        &self,
        perms: &Permissions,
        _trust: &TrustPolicy,
        _cwd: &Path,
        _shell: ShellKind,
    ) -> LaunchPlan {
        let mut plan = LaunchPlan::new("agy").with_permissions(perms, UNATTENDED_ARGS, &[]);
        plan.env_defaults.extend(no_update_defaults());
        plan
    }

    fn rpc_overrides(&self) -> RpcOverrides {
        RpcOverrides {
            launcher: true,
            model: false,
            extra_args: true,
        }
    }

    /// `agy acp` speaks ACP stable v1.
    fn rpc_protocol(&self) -> Option<RpcProtocol> {
        Some(RpcProtocol::Acp)
    }

    /// Builds `agy acp` with the selected permission policy. Like [`launch`](Self::launch),
    /// it turns off automatic updates. Launch-time `resume` and `probe` options add no
    /// arguments. After initialization, use `session_resume` or `session_load` on the ACP
    /// client with the exact native session ID. To choose a model or mode, use
    /// `session_set_config_option` or `session_set_mode` once there's a session.
    fn rpc_launch_with_options(&self, options: &RpcLaunchOptions) -> crate::Result<RpcLaunch> {
        let mut launch = RpcLaunch::new("agy", ANTIGRAVITY_RPC_FLAGS).with_permissions(
            &options.permissions,
            UNATTENDED_ARGS,
            &[],
        );
        launch.env_defaults.extend(no_update_defaults());
        launch.with_options(self, options, None, super::no_acp_model)
    }
}
