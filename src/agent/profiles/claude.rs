//! claude (Claude Code): the folder-trust dialog, the bypass-permissions warning, the ready
//! composer, its slash-menu row in the pending-input check, and how to start it.
//!
//! | | claude |
//! |---|---|
//! | `launchers()` | `claude` |
//! | `launch()` | `claude`; unattended: `--permission-mode bypassPermissions` only when the profile accepts the bypass warning ([`BYPASS_WARNING_VERIFIED`] for the built-in); no pre-trust flag |
//! | `question_dialog()` | `AskUserQuestion` choices, tabs and answer review (2.1.296) |
//! | `reset_command()` | `/clear` |
//! | `login_check()` | `claude auth status`; signed out: `"loggedIn": false` on stdout |
//! | `rpc_launch()` | `claude` + [`CLAUDE_RPC_FLAGS`] + unattended permission flags, `--continue` to resume; explicit policy through `rpc_launch_with_options()` |
//! | `signals()` | no Braille title spinner; OSC 9;4 not measured; sync frames only under a VS Code identity |

use std::path::Path;
use std::sync::{Arc, OnceLock};

use regex::Regex;

use super::user_input::{ArgRules, NextWord, Syntax, check_env, with_aws_keys, with_aws_routing};
use crate::KnownTerminal;
use crate::agent::detect::{
    dialog_at_bottom, from_last, has_all, has_any, pending_input_where, steer_two,
};
use crate::agent::{
    AgentProfile, Dialog, DialogKind, LaunchPlan, LoginCheck, ModelChoice, Permissions, RpcLaunch,
    RpcLaunchOptions, RpcOverrides, RpcProtocol, SeparationEvidence, ShellKind, SignInCommand,
    SignInMarker, SignInMethod, SignalHints, TrustPolicy, Unlock,
};
use crate::screen::{cached, normalize};

/// Whether the built-in claude profile accepts the bypass-permissions warning (steers it to
/// "Yes, I accept") and so launches with `--permission-mode bypassPermissions` under
/// [`Permissions::Unattended`]. Markers and keys verified: claude 2.1.293.
///
/// Accepting is persisted by claude: it writes `"skipDangerousModePermissionPrompt": true`
/// into the user's own `~/.claude/settings.json` (its config dir's `settings.json`), and
/// later launches skip the warning. A host that must not cause that write uses
/// [`ClaudeProfile::accepting_bypass_warning`]`(false)`: no flag, and a warning shown anyway
/// (claude's own settings default to bypass mode) is recognised with no key — left to the
/// user.
pub const BYPASS_WARNING_VERIFIED: bool = true;

/// The unattended flag. With it claude opens its bypass warning with "No, exit" selected:
/// a gate that cannot recognise and steer that screen would let the next programmatic Enter
/// quit claude, so the flag goes only with a profile that accepts the warning.
const BYPASS_ARGS: &[&str] = &["--permission-mode", "bypassPermissions"];

// Claude Code 2.1.327 --help. These options consume at least one operand, even
// if the operand begins with a dash. Further variadic operands stop at an option.
const VALUE_OPTIONS: &[&str] = &[
    "--add-dir",
    "--agent",
    "--agents",
    "--allowedTools",
    "--allowed-tools",
    "--append-system-prompt",
    "--append-system-prompt-file",
    "--autocompact",
    "--betas",
    "--debug-file",
    "--disallowedTools",
    "--disallowed-tools",
    "--environment",
    "--fallback-model",
    "--file",
    "--input-format",
    "--json-schema",
    "--max-budget-usd",
    "--mcp-config",
    "--name",
    "-n",
    "--output-format",
    "--permission-mode",
    "--permission-prompts",
    "--plugin-dir",
    "--plugin-url",
    "--remote-control-session-name-prefix",
    "--session-id",
    "--setting-sources",
    "--settings",
    "--system-prompt",
    "--system-prompt-file",
    "--system-prompt-snapshot",
    "--tools",
];

/// [`AgentProfile::default_config_dir`], which the transcript code uses too.
pub(in crate::agent) const DEFAULT_CONFIG_DIR: &str = ".claude";

// Sources for the lists below are in docs/permissions-and-probes.md ("Profile facts").
const API_KEY_ENV: &[&str] = with_aws_keys![
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
    "CLAUDE_CODE_OAUTH_SCOPES",
    "ANTHROPIC_AWS_API_KEY",
    "ANTHROPIC_FOUNDRY_API_KEY",
    "ANTHROPIC_FOUNDRY_AUTH_TOKEN",
    "ANTHROPIC_IDENTITY_TOKEN",
    "ANTHROPIC_IDENTITY_TOKEN_FILE",
    "CLAUDE_CODE_CLIENT_CERT",
    "CLAUDE_CODE_CLIENT_KEY",
    "CLAUDE_CODE_CLIENT_KEY_PASSPHRASE",
    "AZURE_CLIENT_SECRET",
    "CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR",
    "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
    "CLAUDE_CODE_GATEWAY_TOKEN",
    "CLAUDE_CODE_GATEWAY_TOKEN_FILE_DESCRIPTOR",
    "CLAUDE_CODE_HOST_CREDS_FILE",
    "CLAUDE_CODE_HOST_AUTH_ENV_VAR",
    "CLAUDE_CODE_SESSION_ACCESS_TOKEN",
    "CLAUDE_CODE_SESSIONS_OAUTH_TOKEN",
    "CLAUDE_SESSION_INGRESS_TOKEN_FILE",
    "CLAUDE_CODE_WEBSOCKET_AUTH_FILE_DESCRIPTOR",
    "AZURE_CLIENT_CERTIFICATE_PATH",
    "AZURE_CLIENT_CERTIFICATE_PASSWORD",
    "AZURE_PASSWORD",
    "AZURE_FEDERATED_TOKEN_FILE",
    "IDENTITY_HEADER",
    "MSI_SECRET",
    "CLOUDSDK_AUTH_ACCESS_TOKEN",
    "CLOUDSDK_AUTH_ACCESS_TOKEN_FILE",
    "CLOUDSDK_AUTH_CREDENTIAL_FILE_OVERRIDE",
    "CLOUDSDK_AUTH_AUTHORIZATION_TOKEN_FILE",
    "GOOGLE_OAUTH_ACCESS_TOKEN",
    "GOOGLE_GHA_CREDS_PATH",
    "AWS_SECURITY_TOKEN",
    "CLAUDE_CODE_MARL_SORREL",
    "CLAUDE_CODE_MARL_SORREL_UNTIL",
    "CLAUDE_TRUSTED_DEVICE_TOKEN",
    "CLAUDE_BRIDGE_OAUTH_TOKEN",
    "CLAUDE_BG_SESSION_CREDENTIAL",
    "CLAUDE_BG_AUTH_SNAPSHOT_PATH",
    "CLAUDE_CODE_ARTIFACTS_API_TOKEN",
    "CLAUDE_CODE_MEMORY_API_TOKEN",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_SLACK_TAG_TOKEN",
];

const ROUTING_ENV: &[&str] = with_aws_routing![
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_CUSTOM_HEADERS",
    "ANTHROPIC_PROFILE",
    "ANTHROPIC_FEDERATION_RULE_ID",
    "ANTHROPIC_ORGANIZATION_ID",
    "ANTHROPIC_SERVICE_ACCOUNT_ID",
    "ANTHROPIC_WORKSPACE_ID",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_MANTLE",
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
    "CLAUDE_CODE_SKIP_BEDROCK_AUTH",
    "CLAUDE_CODE_SKIP_VERTEX_AUTH",
    "CLAUDE_CODE_SKIP_FOUNDRY_AUTH",
    "CLAUDE_CODE_SKIP_MANTLE_AUTH",
    "CLAUDE_CODE_SKIP_ANTHROPIC_AWS_AUTH",
    "CLAUDE_CODE_SKIP_ANTHROPIC_GOOGLE_CLOUD_AUTH",
    "CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST",
    "ANTHROPIC_BEDROCK_BASE_URL",
    "ANTHROPIC_BEDROCK_MANTLE_BASE_URL",
    "ANTHROPIC_BEDROCK_REGION_PREFIX",
    "ANTHROPIC_SMALL_FAST_MODEL_AWS_REGION",
    "ANTHROPIC_VERTEX_BASE_URL",
    "ANTHROPIC_VERTEX_PROJECT_ID",
    "CLOUD_ML_REGION",
    "ANTHROPIC_FOUNDRY_BASE_URL",
    "ANTHROPIC_FOUNDRY_RESOURCE",
    "ANTHROPIC_AWS_BASE_URL",
    "ANTHROPIC_AWS_WORKSPACE_ID",
    "ANTHROPIC_GOOGLE_CLOUD_BASE_URL",
    "ANTHROPIC_GOOGLE_CLOUD_LOCATION",
    "ANTHROPIC_GOOGLE_CLOUD_PROJECT",
    "ANTHROPIC_GOOGLE_CLOUD_WORKSPACE_ID",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_CLOUD_PROJECT",
    "GCLOUD_PROJECT",
    "AZURE_CLIENT_ID",
    "AZURE_TENANT_ID",
    "CLAUDE_CODE_API_BASE_URL",
    "CLAUDE_CODE_CUSTOM_OAUTH_URL",
    "CLAUDE_CODE_OAUTH_CLIENT_ID",
    "ANTHROPIC_UNIX_SOCKET",
    "CLAUDE_CODE_USE_GATEWAY",
    "CLAUDE_LOCAL_OAUTH_API_BASE",
    "CLAUDE_LOCAL_OAUTH_APPS_BASE",
    "CLAUDE_LOCAL_OAUTH_CONSOLE_BASE",
    "GOOGLE_CLOUD_QUOTA_PROJECT",
    "GCE_METADATA_HOST",
    "AZURE_USERNAME",
    "AZURE_AUTHORITY_HOST",
    "AZURE_TOKEN_CREDENTIALS",
    "AZURE_CONFIG_DIR",
    "AZURE_ADDITIONALLY_ALLOWED_TENANTS",
    "AZURE_REGIONAL_AUTHORITY_NAME",
    "AZURE_POD_IDENTITY_AUTHORITY_HOST",
    "IDENTITY_ENDPOINT",
    "MSI_ENDPOINT",
    "IMDS_ENDPOINT",
    "GCE_METADATA_IP",
    "GCE_METADATA_ROOT",
    "GOOGLE_API_CERTIFICATE_CONFIG",
    "CLOUDSDK_CONFIG",
    "CLOUDSDK_ACTIVE_CONFIG_NAME",
    "CLOUDSDK_CORE_ACCOUNT",
    "CLOUDSDK_CORE_PROJECT",
    "ANTHROPIC_SCOPE",
    "AZD_CONFIG_DIR",
    "AWS_EC2_METADATA_SERVICE_ENDPOINT_MODE",
    "AWS_CREDENTIAL_SCOPE",
    "AWS_CREDENTIAL_EXPIRATION",
    "METADATA_SERVER_DETECTION",
    "GOOGLE_EXTERNAL_ACCOUNT_ALLOW_EXECUTABLES",
    "IDENTITY_SERVER_THUMBPRINT",
    "_CLAUDE_CODE_ASSUME_FIRST_PARTY_BASE_URL",
    "CLAUDE_CODE_MEMORY_API_BASE_URL",
    "CLAUDE_CODE_ARTIFACTS_API_BASE_URL",
    "CLAUDE_CODE_ARTIFACT_ASSET_BASE_URL",
    "CLAUDE_CODE_ARTIFACT_LIVE_BASE_URL",
    "CLAUDE_CODE_ARTIFACT_SYNC_BASE_URL",
    "CLAUDE_CODE_ARTIFACT_VIEWER_BASE_URL",
    "CLAUDE_BRIDGE_BASE_URL",
    "CLAUDE_BRIDGE_SESSION_INGRESS_URL",
    "CLAUDE_REMOTE_TOOLS_BRIDGE_URL",
    "CLAUDE_CODE_GB_BASE_URL",
    "CLAUDE_CODE_RUNNER_MODEL_SOCKET",
    "USE_LOCAL_OAUTH",
    "USE_STAGING_OAUTH",
    "LOCAL_BRIDGE",
];

/// Claude can also sign in with Anthropic profiles. 2.1.336 looks for them in
/// `ANTHROPIC_CONFIG_DIR`, then `$XDG_CONFIG_HOME/anthropic`, then `~/.config/anthropic`.
/// **Every `CLAUDE_CONFIG_DIR` shares that last folder.**
const LOGIN_STORAGE_ENV: &[&str] = &[
    "CLAUDE_SECURESTORAGE_CONFIG_DIR",
    "ANTHROPIC_CONFIG_DIR",
    "XDG_CONFIG_HOME",
    "CLAUDE_CODE_FEDERATION_CACHE_DIR",
    "CLAUDE_CODE_FORCE_WINDOWS_CREDMAN",
];

/// These change access, trust, or session ownership even with explicit launch flags.
/// For example, subprocess scrubbing forces default permissions, sandbox mode can skip
/// folder trust, and a child-session marker can disable saved sessions.
const MANAGED_ENV: &[&str] = &[
    "CLAUDE_CODE_RESTRICTED",
    "CLAUDE_CODE_SAFE_MODE",
    "CLAUDE_CODE_SIMPLE",
    "CLAUDE_CODE_SCRIPT_CAPS",
    "CLAUDE_CODE_EVEN_MORE_DANGEROUSLY_SKIP_PERMISSIONS",
    "CLAUDE_CODE_DISABLE_DANGEROUS_RM_TIMEOUT",
    "CLAUDE_CODE_DISABLE_INLINE_SHELL_RM_PROMPT",
    "CLAUDE_CODE_DISABLE_MOUNTED_DRIVE_RM_PROMPT",
    "CLAUDE_CODE_DISABLE_SUBSTITUTION_RM_PROMPT",
    "CLAUDE_CODE_STRICT_INLINE_SHELL_RM_PROMPT",
    "CLAUDE_CODE_SKIP_PROMPT_HISTORY",
    "CLAUDE_CODE_RESUME_INTERRUPTED_TURN",
    "CLAUDE_CODE_PROJECT_DIR_NAME",
    "CLAUDE_CODE_SANDBOXED",
    "CLAUDE_CODE_RELAUNCH_HOME_TRUST",
    "CLAUDE_CODE_RESUME_FROM_SESSION",
    "CLAUDE_CODE_REMOTE_SDK_URL",
    "CLAUDE_BG_SESSION_PERMISSION_RULES",
    "CLAUDE_CODE_CLIENT_DATA_URL",
    "CLAUDE_CODE_ALLOW_OTHER_MODELS",
    "CLAUDE_CODE_IGNORE_PERSISTED_TRUST",
    "CLAUDE_BG_WORKSPACE_TRUSTED",
    "CLAUDE_CODE_RELAUNCH_BYPASS_SWITCH",
    "CLAUDE_CODE_DISABLE_POWERSHELL_CMD_RM_DENY",
    "CLAUDE_CODE_DISABLE_POWERSHELL_LIBRARY_LOAD_GUARD",
    "CLAUDE_CODE_DISABLE_REDIRECT_DENY_RECHECK",
    "CLAUDE_CODE_SUBPROCESS_ENV_SCRUB",
    "CLAUDE_CODE_BRIDGE_CHILD_HELD_TO_AUTO",
    "CLAUDE_CODE_BRIDGE_CHILD_AUTO_DEFAULT",
    "CLAUDE_CODE_BRIDGE_CHILD_MACHINE_SETTINGS",
    "IS_DEMO",
    "CLAUBBIT",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_DISABLE_EXPORTED_VARIABLE_PROMPT",
    "CLAUDE_CODE_DISABLE_POWERSHELL_ALIAS_SHADOW_CHECK",
    "CLAUDE_CODE_RESTRICT_PERSONAL_CONFIG",
];

/// The main model flag takes precedence over the default. Aliases still need their
/// provider-specific mappings, and subagents can use their own model and effort.
const MODEL_DEFAULTS: &[&str] = &[
    "ANTHROPIC_MODEL",
    "ANTHROPIC_DEFAULT_MODEL",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "ANTHROPIC_DEFAULT_FABLE_MODEL",
    "ANTHROPIC_SMALL_FAST_MODEL",
    "CLAUDE_CODE_SUBAGENT_MODEL",
    "CLAUDE_CODE_SUBAGENT_MODEL_FORCE",
    "CLAUDE_CODE_SUBAGENT_EFFORT",
    "CLAUDE_CODE_WORKFLOW_SUBAGENT_MODEL",
];

/// These can override or disable the effort requested for the main model.
const EFFORT_ENV: &[&str] = &[
    "CLAUDE_CODE_EFFORT_LEVEL",
    "MAX_THINKING_TOKENS",
    "CLAUDE_CODE_DISABLE_THINKING",
    "CLAUDE_CODE_DISABLE_ADAPTIVE_THINKING",
];

/// Settings files, agents and `--bare` can each change access, the model or the login.
const REFUSED_OPTIONS: &[&str] = &[
    "--permission-mode",
    "--permission-prompts",
    "--permission-prompt-tool",
    "--dangerously-skip-permissions",
    "--allow-dangerously-skip-permissions",
    "--enable-auto-mode",
    "--allowedTools",
    "--allowed-tools",
    "--disallowedTools",
    "--disallowed-tools",
    "--tools",
    "--restricted",
    "--remote-control",
    "--rc",
    "--settings",
    "--managed-settings",
    "--setting-sources",
    "--bare",
    "--safe-mode",
    "--agent",
    "--agents",
    "--sdk-url",
    "--model",
    "--fallback-model",
    "--effort",
    "--continue",
    "-c",
    "--resume",
    "-r",
    "--resume-session-at",
    "--session-id",
    "--fork-session",
    "--from-pr",
    "--no-session-persistence",
    "--cloud",
    "--remote",
    "--environment",
    "--teleport",
    "--desktop",
    "--background",
    "--bg",
    "--exec",
    "--worktree",
    "-w",
    "--tmux",
    "--mcp-config",
    "--strict-mcp-config",
    "--print",
    "-p",
    "--input-format",
    "--output-format",
    "--init-only",
    "--inherit-permission-mode",
    "--plan-mode-required",
    "--trust-workspace",
    "--trusted-folder",
    "--managed-settings-in-initialize",
    "--project-config-root",
    "--forward-home-settings",
    "--cwd",
    "--agent-type",
    "--agent-id",
    "--agent-name",
    "--team-name",
    "--pool",
    "--project",
    "--routine",
    "--runner-declares",
    "--client-data-url",
    "--host-auth-is-org-sign-in",
    "--parent-session-id",
    "--attach-serve",
    "--session-began-as-copy",
    "--session-mirror",
    "--session-tunnel",
    "--messaging-socket-path",
    "--rewind-files",
    "--resume-drops-turn",
    "--reply-on-resume",
    "--allow-other-models",
    "--deep-link-origin",
    "--deep-link-cwd-b64",
    "--deep-link-repo",
    "--deep-link-last-fetch",
    "--ignore-persisted-trust",
    "--thinking",
    "--max-thinking-tokens",
    "--advisor",
    "--handle-uri",
    "--await-claim",
    "--await-initialize",
    "--initialize-fields",
    "--channels",
    "--dangerously-load-development-channels",
];

/// More 2.1.332 options that always need a value. Most aren't in `--help`. They're separate
/// because `model_args` also uses `VALUE_OPTIONS`, and launches must not change.
const MORE_VALUE_OPTIONS: &[&str] = &[
    "--append-subagent-system-prompt",
    "--append-subagent-system-prompt-file",
    "--plan-mode-instructions",
    "--max-turns",
    "--task-budget",
    "--thinking-display",
    "--plugin-dir-no-mcp",
    "--fast-mode",
    "--proactivity",
    "--prefill",
    "--workload",
    "--teammate-mode",
    "--watch-artifact",
    "--watch-artifact-no-autoreact",
    "--ref",
    "--on-branch",
    "--correlation-id",
    "--metadata",
    "--prefill-b64",
    "--agent-color",
    "--lead-verify-key",
];

/// `refused_anywhere` has the refused flags that 2.1.332 looks for before normal parsing.
/// It finds `--bare` and `--safe-mode` in every word before `--`, and
/// `--ignore-persisted-trust`, `--session-tunnel`, `--handle-uri` and `--tmux` with
/// `--worktree` in every word. Its other lookups skip the values of options they know, but that could change,
/// so all of them are refused anywhere.
const ARG_RULES: ArgRules = ArgRules {
    agent: "claude",
    syntax: Syntax::Joined,
    refused: REFUSED_OPTIONS,
    refused_anywhere: &[
        "--settings",
        "--managed-settings",
        "--setting-sources",
        "--bare",
        "--safe-mode",
        "--restricted",
        "--sdk-url",
        "--print",
        "-p",
        "--init-only",
        "--input-format",
        "--output-format",
        "--background",
        "--bg",
        "--mcp-config",
        "--strict-mcp-config",
        "--session-id",
        "--no-session-persistence",
        "--ignore-persisted-trust",
        "--session-tunnel",
        "--tmux",
        "--worktree",
        "-w",
        "--handle-uri",
    ],
    value_options: &[VALUE_OPTIONS, MORE_VALUE_OPTIONS],
    next_word: NextWord::Any,
    subcommands: &[
        "agents",
        "attach",
        "auth",
        "auto-mode",
        "daemon",
        "doctor",
        "gateway",
        "import",
        "install",
        "kill",
        "logs",
        "mcp",
        "plugin",
        "plugins",
        "purge",
        "remote-control",
        "rc",
        "remote",
        "sync",
        "bridge",
        "import-conversations",
        "workspace-trust",
        "design-login",
        "edit-hook",
        "respawn",
        "rm",
        "self-hosted-runner",
        "setup-token",
        "stop",
        "ultrareview",
        "update",
        "upgrade",
        "edit-permission-rules",
        "edit-memory-settings",
        "edit-skill-overrides",
        "edit-sandbox-settings",
        "edit-chrome-settings",
        "worktree-hook",
        "project",
        "sandbox",
        "apply-project-settings",
    ],
    refused_operand: None,
    config: None,
};

/// Claude's transport-only stdio flags: stream-json in and out, partial messages and
/// echoed user messages. The profile adds `--permission-mode bypassPermissions` under
/// [`Permissions::Unattended`] (the default); [`Permissions::AgentDefault`] omits it and
/// [`Permissions::Custom`] replaces it. Headless mode has no bypass warning screen,
/// so [`ClaudeProfile::accepting_bypass_warning`] only affects PTY launches.
/// Claude exits non-zero on an unknown flag.
pub const CLAUDE_RPC_FLAGS: &[&str] = &[
    "--print",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
    "--include-partial-messages",
    "--replay-user-messages",
];

// Trust dialog. verified: claude 2.1.293, unchanged in 2.1.295 (live smoke; older builds use
// the same labels). Option order changed across versions: older builds list "Yes, I trust
// this folder" first and selected, 2.1.28x+ lists "No, exit" first and selected — a bare
// Enter exits claude. Older builds number the options ("1."); the pointer is "❯" (">" and
// "›" as fallbacks). 2.1.295 redraws the dialog with "No, exit" selected again when a key
// comes within ~140 ms of its first draw (the gate's `Timing::dialog_settle`).
const TRUST_HEADER: &str = "quick safety check";
const TRUST_YES: &str = "yes, i trust this folder";
const NO_EXIT: &str = "no, exit";

// Bypass-permissions warning (`--permission-mode bypassPermissions`). verified: claude
// 2.1.293, unchanged in 2.1.295 (live smoke): "WARNING: Claude Code running in Bypass
// Permissions mode", options "❯ No, exit" (first, selected) / "Yes, I accept", no
// numbering. In an untrusted folder it follows the trust dialog, pointer back on "No, exit".
const BYPASS_HEADER: &str = "claude code running in bypass permissions mode";
const BYPASS_YES: &str = "yes, i accept";

// Ready composer: a brand marker and a composer-chrome marker, both required.
// "(shift+tab to cycle)" and "/effort" are claude 2.1.293's composer footer ("⏵⏵ auto mode on
// (shift+tab to cycle)", "◐ medium · /effort"), which shows none of the older markers.
// verified: claude 2.1.293 in auto and bypass mode only, 2.1.295 in bypass mode (live smoke)
// — the default-mode footer was not measured (a startup gate's timers cover a footer with
// neither).
const BRAND: &[&str] = &["claude code", "bypass permissions mode", "cwd:"];
const COMPOSER_CHROME: &[&str] = &[
    "esc to interrupt",
    "ctrl-c to quit",
    "type your message",
    "(shift+tab to cycle)", // verified: claude 2.1.293
    "/effort",              // verified: claude 2.1.293
];

fn trust_pointer() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    cached(
        &RE,
        r"[❯›>] ?(?:[0-9]+\. ?)?(yes, i trust this folder|no, exit)",
    )
}

fn bypass_pointer() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    cached(&RE, r"[❯›>] ?(?:[0-9]+\. ?)?(yes, i accept|no, exit)")
}

/// claude's screens. `ClaudeProfile::new()` follows [`BYPASS_WARNING_VERIFIED`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClaudeProfile {
    accept_bypass_warning: bool,
    /// Only set by [`leaving_trust_to_user`](AgentProfile::leaving_trust_to_user).
    leave_trust: bool,
}

impl ClaudeProfile {
    /// The built-in profile: accepts the bypass warning iff [`BYPASS_WARNING_VERIFIED`].
    pub const fn new() -> Self {
        Self::accepting_bypass_warning(BYPASS_WARNING_VERIFIED)
    }

    /// A profile that steers the bypass warning to "Yes, I accept" (`true`) or recognises
    /// it without a key (`false`).
    pub const fn accepting_bypass_warning(accept: bool) -> Self {
        Self {
            accept_bypass_warning: accept,
            leave_trust: false,
        }
    }

    /// Whether this profile steers the bypass warning to "Yes, I accept".
    pub const fn accepts_bypass_warning(&self) -> bool {
        self.accept_bypass_warning
    }

    fn dialog_in(&self, text: &str) -> Option<Dialog> {
        let trust = has_all(text, &[TRUST_HEADER, TRUST_YES]);
        let bypass = has_all(text, &[BYPASS_HEADER, BYPASS_YES]);
        // The latest dialog counts (a rolling buffer holds the trust dialog before the
        // warning); both offer "No, exit", so each is read from its own header on.
        if bypass && (!trust || text.rfind(BYPASS_HEADER) > text.rfind(TRUST_HEADER)) {
            let key = if self.accept_bypass_warning {
                let warning = from_last(text, BYPASS_HEADER);
                steer_two(warning, bypass_pointer(), BYPASS_YES, NO_EXIT)
            } else {
                None
            };
            return Some(Dialog {
                kind: DialogKind::BypassWarning,
                key,
            });
        }
        trust.then(|| Dialog {
            kind: DialogKind::Trust,
            key: steer_two(
                from_last(text, TRUST_HEADER),
                trust_pointer(),
                TRUST_YES,
                NO_EXIT,
            ),
        })
    }
}

impl Default for ClaudeProfile {
    fn default() -> Self {
        Self::new()
    }
}

/// The selected row of claude's slash-command menu (`  ❯ /clear   Start a new session …`)
/// opens below the composer and carries its marker indented by two spaces; the composer's
/// marker sits in the first column (or inside a `│` border in older builds).
fn is_menu_row(chrome: &str) -> bool {
    chrome.chars().count() >= 2 && !chrome.contains(&['│', '┃', '|'][..])
}

impl AgentProfile for ClaudeProfile {
    #[cfg(feature = "tools")]
    fn mcp_backend(&self, _: crate::tools::ToolTransport) -> Option<crate::tools::McpBackend> {
        Some(crate::tools::McpBackend::Claude)
    }
    /// The session the agent's `sessions/<pid>.json` names under `CLAUDE_CONFIG_DIR` (else
    /// `~/.claude`); turns end explicitly with `turn_duration` or an interruption. Best
    /// effort, see [`turns::ambient`](crate::agent::turns::ambient).
    #[cfg(feature = "turns")]
    fn ambient_turns(
        &self,
    ) -> Option<std::sync::Arc<dyn crate::agent::turns::ambient::AmbientSource>> {
        Some(std::sync::Arc::new(super::ambient::claude::ClaudeAmbient))
    }
    fn compatibility(&self) -> crate::agent::compatibility::Compatibility {
        use crate::agent::compatibility::{Compatibility, Evidence, EvidenceKind, Support};
        const WRITER_CAPTURE: Evidence = Evidence {
            operation: "direct PTY transcript writer binding with host-enforced exclusive access",
            kind: EvidenceKind::CapturedTranscript,
            cli_version: Some("2.1.296"),
            platform: Some("macos-aarch64"),
            source: "tests/fixtures/transcripts/claude-2.1.296/capture.json",
        };
        Compatibility {
            revision: Some(env!("CARGO_PKG_VERSION")),
            pty: Support::Supported,
            rpc_launch: Support::Supported,
            login_check: Support::Supported,
            evidence: &[
                // A host's finished app-session driver, on the installed version.
                Evidence {
                    operation: "host app session: prompt, unattended action without a request, \
                                exact-session reopen with one follow-up, model lookup and a \
                                local stdio MCP call",
                    kind: EvidenceKind::LiveCheck,
                    cli_version: Some("2.1.337"),
                    platform: Some("macos-aarch64"),
                    source: "docs/agent-launch-validation.md",
                },
                #[cfg(feature = "questions")]
                Evidence {
                    operation: "interactive question tool call and result",
                    kind: EvidenceKind::CapturedTranscript,
                    cli_version: Some("2.1.296"),
                    platform: Some("macos-aarch64"),
                    source: "tests/fixtures/questions/claude-2.1.296.jsonl",
                },
                #[cfg(feature = "questions")]
                Evidence {
                    operation: "interactive question answer keys",
                    kind: EvidenceKind::LiveCheck,
                    cli_version: Some("2.1.296"),
                    platform: Some("macos-aarch64"),
                    source: "tests/fixtures/questions/README.md",
                },
                Evidence {
                    operation: "question dialog recognition",
                    kind: EvidenceKind::CapturedTerminal,
                    cli_version: Some("2.1.296"),
                    platform: Some("macos-aarch64"),
                    source: "tests/fixtures/claude-2.1.296-question-single.bin",
                },
                Evidence {
                    operation: "ready screen recognition",
                    kind: EvidenceKind::CapturedTerminal,
                    cli_version: Some("2.1.293"),
                    platform: None,
                    source: "tests/fixtures/claude-2.1.293-ready.bin",
                },
                Evidence {
                    cli_version: Some("2.1.327"),
                    ..super::MODEL_ARGV_EVIDENCE
                },
                // Not a general order: with other settings, a hook can report the ID first.
                Evidence {
                    operation: "stream-json resume session ID order with --safe-mode: after-first-input",
                    kind: EvidenceKind::LiveCheck,
                    cli_version: Some("2.1.332"),
                    platform: Some("macos-aarch64"),
                    source: "docs/agent-launch-validation.md",
                },
                WRITER_CAPTURE,
                Evidence {
                    operation: "direct PTY final reply parsing",
                    ..WRITER_CAPTURE
                },
                #[cfg(feature = "turns")]
                Evidence {
                    cli_version: Some("2.1.296"),
                    source: "tests/fixtures/transcripts/ambient/claude-2.1.296/README.md",
                    ..super::AMBIENT_PARSING
                },
                #[cfg(feature = "turns")]
                Evidence {
                    cli_version: Some("2.1.296"),
                    platform: Some("macos-aarch64"),
                    source: "tests/fixtures/transcripts/claude-2.1.296/capture.json",
                    ..super::AMBIENT_PARSING
                },
                #[cfg(feature = "turns")]
                super::AMBIENT_LOOKUP,
                #[cfg(feature = "questions")]
                Evidence {
                    cli_version: Some("2.1.296"),
                    source: "tests/fixtures/transcripts/ambient/claude-2.1.296/README.md",
                    ..super::AMBIENT_QUESTION_RECORDS
                },
                #[cfg(feature = "questions")]
                super::AMBIENT_QUESTION_RELAY,
            ],
        }
    }

    #[cfg(feature = "questions")]
    fn question_shown(
        &self,
        screen: &str,
        pending: &crate::agent::questions::PendingQuestion,
    ) -> bool {
        use crate::agent::questions::providers::{self, Provider};
        providers::shown(Provider::Claude, screen, pending)
    }
    #[cfg(feature = "questions")]
    fn answer_keys(
        &self,
        screen: &str,
        pending: &crate::agent::questions::PendingQuestion,
        answers: &[crate::agent::questions::Answer],
    ) -> Result<Vec<crate::agent::questions::KeyStep>, crate::agent::questions::AnswerError> {
        use crate::agent::questions::providers::{self, Provider};
        providers::keys(Provider::Claude, screen, pending, answers)
    }
    fn id(&self) -> &str {
        "claude"
    }

    fn dialog(&self, text: &str) -> Option<Dialog> {
        let text = normalize(text);
        if text.is_empty() {
            return None;
        }
        self.dialog_in(&text)
    }

    fn leaves_dialog_to_user(&self, kind: DialogKind) -> bool {
        self.leave_trust && kind == DialogKind::Trust
    }

    fn leaving_trust_to_user(&self) -> Option<Arc<dyn AgentProfile>> {
        Some(Arc::new(Self {
            leave_trust: true,
            ..*self
        }))
    }

    fn question_dialog(&self, screen: &str) -> bool {
        dialog_at_bottom(
            screen,
            24,
            ". chat about this",
            &["enter to select ·", "to navigate ·"],
            "esc to cancel",
        ) || dialog_at_bottom(
            screen,
            24,
            "review your answers",
            &["ready to submit your answers?", "1. submit answers"],
            "2. cancel",
        )
    }

    fn input_ready(&self, screen: &str) -> bool {
        let text = normalize(screen);
        if text.is_empty() || self.dialog_in(&text).is_some() {
            return false;
        }
        has_any(&text, BRAND) && has_any(&text, COMPOSER_CHROME)
    }

    fn pending_input(&self, screen: &str, sent: &str) -> Option<bool> {
        pending_input_where(screen, sent, is_menu_row)
    }

    fn launchers(&self) -> &'static [&'static str] {
        &["claude"]
    }

    /// claude has no pre-trust flag: folder trust lives in its config (`.claude.json`),
    /// which the crate never edits — the trust dialog is steered instead.
    fn launch(
        &self,
        perms: &Permissions,
        _trust: &TrustPolicy,
        _cwd: &Path,
        _shell: ShellKind,
    ) -> LaunchPlan {
        let unattended = if self.accept_bypass_warning {
            BYPASS_ARGS
        } else {
            &[]
        };
        LaunchPlan::new("claude").with_permissions(perms, unattended, &[])
    }

    fn efforts(&self) -> &'static [&'static str] {
        &["low", "medium", "high", "xhigh", "max"]
    }

    fn model_args(&self, choice: &ModelChoice, base_args: &[String]) -> crate::Result<Vec<String>> {
        super::long_model_args(self, choice, base_args, "--effort", VALUE_OPTIONS, |word| {
            word.split_once('=').map_or(word, |(name, _)| name)
        })
    }

    fn reset_command(&self) -> Option<&'static str> {
        Some("/clear")
    }

    /// verified: claude 2.1.293 — title `✳ Claude Code` idle, `◐ Claude Code` working (not
    /// Braille; only one working frame seen); DEC 2026 frames only under
    /// `TERM_PROGRAM=vscode`; OSC 9;4 not seen (signed out, no real turn).
    fn signals(&self) -> SignalHints {
        SignalHints {
            title_spinner: false,
            osc_progress: Unlock::Unknown,
            sync_frames: Unlock::WithIdentity(KnownTerminal::VsCode),
        }
    }

    /// See [`LoginCheck`] for the three-way verification table.
    fn login_check(&self) -> Option<LoginCheck> {
        Some(LoginCheck {
            args: &["auth", "status"],
            signed_out_marker: "\"loggedIn\": false",
        })
    }

    /// Recorded with 2.1.332 (`tests/fixtures/sign-in/`). No other type is confirmed.
    fn sign_in_markers(&self) -> &'static [(SignInMarker, SignInMethod)] {
        &[(
            SignInMarker::StdoutJson(&[("loggedIn", "true"), ("authMethod", "\"claude.ai\"")]),
            SignInMethod::ClaudeAi,
        )]
    }

    fn display_name(&self) -> &str {
        "Claude"
    }

    fn homepage(&self) -> Option<&str> {
        Some("https://claude.com/product/claude-code")
    }

    fn config_dir_env(&self) -> Option<&'static str> {
        Some("CLAUDE_CONFIG_DIR")
    }

    /// Claude Code's model list can have this entry, which points to its own default.
    fn default_model_alias(&self) -> Option<&'static str> {
        Some("default")
    }

    fn default_config_dir(&self) -> Option<&'static str> {
        Some(DEFAULT_CONFIG_DIR)
    }

    /// Anthropic profiles. Every `CLAUDE_CONFIG_DIR` reads this folder, and a profile can
    /// sign Claude in instead of its own login. `ANTHROPIC_CONFIG_DIR` and
    /// `XDG_CONFIG_HOME` move it, but extra accounts never inherit them. On Windows, it's
    /// `%APPDATA%\Anthropic`, which is only this path if `APPDATA` has its default value.
    fn shared_login_dirs(&self) -> &'static [&'static str] {
        if cfg!(windows) {
            &["AppData/Roaming/Anthropic"]
        } else {
            &[".config/anthropic"]
        }
    }

    fn api_key_env(&self) -> &'static [&'static str] {
        API_KEY_ENV
    }

    fn routing_env(&self) -> &'static [&'static str] {
        ROUTING_ENV
    }

    fn login_storage_env(&self) -> &'static [&'static str] {
        LOGIN_STORAGE_ENV
    }

    fn sign_in_command(&self) -> Option<SignInCommand> {
        Some(SignInCommand::Fixed(&["auth", "login"]))
    }

    /// `config/tests/separation_live.rs` (T-041) on 2026-12-05: see
    /// `docs/agent-launch-validation.md#separate-accounts`.
    fn separation_evidence(&self) -> &'static [SeparationEvidence] {
        const PASSED: &[SeparationEvidence] = &[SeparationEvidence::passed(
            "2.1.337",
            "macos",
            "aarch64",
            "2026-12-05",
        )];
        PASSED
    }

    fn options_end(&self, args: &[String]) -> usize {
        ARG_RULES.options_end(args)
    }

    fn check_user_args(&self, args: &[String]) -> crate::Result<()> {
        ARG_RULES.check(args)
    }

    fn managed_launch_env(&self) -> &'static [&'static str] {
        MANAGED_ENV
    }

    fn excluded_model_env(
        &self,
        inherit_credentials: bool,
        choice: Option<&ModelChoice>,
    ) -> Vec<&'static str> {
        let mut excluded = Vec::new();
        if !inherit_credentials {
            excluded.extend_from_slice(MODEL_DEFAULTS);
        }
        if !inherit_credentials || choice.is_some_and(|model| model.effort.is_some()) {
            excluded.extend_from_slice(EFFORT_ENV);
        }
        // Extra body fields are merged into the request and can replace the selected model or effort.
        if !inherit_credentials || choice.is_some() {
            excluded.push("CLAUDE_CODE_EXTRA_BODY");
        }
        excluded
    }

    fn check_user_env(&self, name: &str) -> crate::Result<()> {
        let mut reserved = self.excluded_model_env(false, None);
        reserved.extend_from_slice(MANAGED_ENV);
        check_env(self.id(), name, self.config_dir_env(), &reserved)
    }

    fn rpc_overrides(&self) -> RpcOverrides {
        RpcOverrides {
            launcher: true,
            model: true,
            extra_args: true,
        }
    }

    /// Claude's persistent stream-json control protocol. The session facade starts it
    /// with `claude::launch_with_options`, not with this profile's `--print` launch.
    fn rpc_protocol(&self) -> Option<RpcProtocol> {
        Some(RpcProtocol::ClaudeStreamJson)
    }

    /// `probe` changes nothing: claude has no "no session" flag here.
    fn rpc_launch_with_options(&self, options: &RpcLaunchOptions) -> crate::Result<RpcLaunch> {
        RpcLaunch::new("claude", CLAUDE_RPC_FLAGS)
            .with_permissions(&options.permissions, BYPASS_ARGS, &[])
            .with_options(
                self,
                options,
                options.resume.then_some("--continue"),
                |choice, base| self.model_args(choice, base),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{ScreenState, TrustKey};

    // Visible-screen renders of claude's trust dialog.
    const HEADER: &[&str] = &[
        " Accessing workspace:",
        "",
        " /Users/me/project",
        "",
        " Quick safety check: Is this a project you created or one you trust? (Like your own code, a well-known open source",
        " project, or work from your team). If not, take a moment to review what's in this folder first.",
        "",
        " Claude Code'll be able to read, edit, and execute files here.",
        "",
        " Security guide",
        "",
    ];
    const FOOTER: &[&str] = &["", " Enter to confirm · Esc to cancel"];

    fn screen(options: &[&str]) -> String {
        [HEADER, options, FOOTER].concat().join("\n")
    }

    // Raw PTY stream captured from claude 2.1.282: the initial frame ("No, exit" first and
    // selected), then the partial redraw after one Down arrow.
    const RAW_INITIAL: &str = concat!(
        "\u{1b}[2GQuick\u{1b}[8Gsafety\u{1b}[15Gcheck:\u{1b}[22GIs\u{1b}[25Gthis\u{1b}[30Ga\u{1b}[32Gproject\r\r\n",
        "\u{1b}[2GClaude\u{1b}[9GCode'll\u{1b}[17Gbe\u{1b}[20Gable\u{1b}[25Gto\u{1b}[28Gread,\r\r\n",
        "\u{1b}[2G\u{1b}[38;2;177;185;249m❯\u{1b}[4GNo,\u{1b}[8Gexit\u{1b}[39m\r\r\n",
        "\u{1b}[4GYes,\u{1b}[9GI\u{1b}[11Gtrust\u{1b}[17Gthis\u{1b}[22Gfolder\r\r\n\r\r\n",
        "\u{1b}[2G\u{1b}[38;2;153;153;153mEnter\u{1b}[8Gto\u{1b}[11Gconfirm\u{1b}[19G·\u{1b}[21GEsc\u{1b}[25Gto\u{1b}[28Gcancel\u{1b}[39m\r\r\n",
    );
    const RAW_AFTER_DOWN: &str = concat!(
        "\u{1b}[?2026h\u{1b}[1D\u{1b}[4B\r\u{1b}[1C\u{1b}[4A \u{1b}[4GNo, exit\r\u{1b}[1C\u{1b}[1B",
        "\u{1b}[38;2;177;185;249m❯\u{1b}[4GYes, I trust this folder\u{1b}[39m\r\r\n\u{1b}[?2026l",
    );

    // The bypass warning as claude 2.1.293 draws it.
    fn warning(options: &[&str]) -> String {
        let head: &[&str] = &[
            "  WARNING: Claude Code running in Bypass Permissions mode",
            "",
            "  In Bypass Permissions mode, Claude Code will not ask for your approval before running potentially dangerous",
            "  commands.",
            "",
            "  By proceeding, you accept all responsibility for actions taken while running in Bypass Permissions mode.",
            "",
        ];
        [head, options, &["", "  Enter to confirm · Esc to cancel"]]
            .concat()
            .join("\n")
    }

    fn key(text: &str) -> Option<TrustKey> {
        ClaudeProfile::new().dialog(text).and_then(|d| d.key)
    }

    fn trust(key: Option<TrustKey>) -> Option<Dialog> {
        Some(Dialog {
            kind: DialogKind::Trust,
            key,
        })
    }

    #[test]
    fn steers_down_when_no_exit_is_listed_first_and_selected() {
        let text = screen(&[" ❯ No, exit", "   Yes, I trust this folder"]);
        assert_eq!(
            ClaudeProfile::new().dialog(&text),
            trust(Some(TrustKey::Down))
        );
    }

    #[test]
    fn confirms_once_yes_is_selected() {
        let text = screen(&["   No, exit", " ❯ Yes, I trust this folder"]);
        assert_eq!(key(&text), Some(TrustKey::Enter));
    }

    #[test]
    fn confirms_the_older_layout_where_yes_is_first_and_selected() {
        let text = screen(&[" ❯ 1. Yes, I trust this folder", "   2. No, exit"]);
        assert_eq!(key(&text), Some(TrustKey::Enter));
    }

    #[test]
    fn steers_up_in_the_older_layout_when_no_is_selected() {
        let text = screen(&["   1. Yes, I trust this folder", " ❯ 2. No, exit"]);
        assert_eq!(key(&text), Some(TrustKey::Up));
    }

    #[test]
    fn accepts_the_ascii_pointer_fallback() {
        let text = screen(&[" > No, exit", "   Yes, I trust this folder"]);
        assert_eq!(key(&text), Some(TrustKey::Down));
    }

    #[test]
    fn has_no_key_when_no_pointer_is_readable() {
        let text = screen(&["   No, exit", "   Yes, I trust this folder"]);
        assert_eq!(ClaudeProfile::new().dialog(&text), trust(None));
    }

    #[test]
    fn ignores_a_shell_prompt_pointer_above_the_dialog() {
        let text = ["❯ claude"]
            .iter()
            .chain(HEADER)
            .chain(&[" ❯ No, exit", "   Yes, I trust this folder"])
            .chain(FOOTER)
            .copied()
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(key(&text), Some(TrustKey::Down));
    }

    #[test]
    fn reads_the_selection_from_the_captured_raw_stream() {
        assert_eq!(
            ClaudeProfile::new().dialog(RAW_INITIAL),
            trust(Some(TrustKey::Down))
        );
        let after = format!("{RAW_INITIAL}{RAW_AFTER_DOWN}");
        assert_eq!(key(&after), Some(TrustKey::Enter));
    }

    #[test]
    fn scopes_a_rolling_buffer_to_the_latest_full_render() {
        let old_yes_frame = screen(&[" ❯ Yes, I trust this folder", "   No, exit"]);
        assert_eq!(
            key(&format!("{old_yes_frame}{RAW_INITIAL}")),
            Some(TrustKey::Down)
        );
    }

    #[test]
    fn the_trust_dialog_needs_both_markers() {
        let p = ClaudeProfile::new();
        assert_eq!(p.dialog("Quick safety check"), None);
        assert_eq!(p.dialog("❯ Yes, I trust this folder"), None);
        assert_eq!(p.dialog(""), None);
    }

    #[test]
    fn the_built_in_profile_follows_the_constant() {
        assert_eq!(
            ClaudeProfile::new().accepts_bypass_warning(),
            BYPASS_WARNING_VERIFIED
        );
        assert_eq!(ClaudeProfile::default(), ClaudeProfile::new());
    }

    #[test]
    fn a_non_accepting_profile_leaves_the_bypass_warning_to_the_user() {
        let p = ClaudeProfile::accepting_bypass_warning(false);
        assert!(!p.accepts_bypass_warning());
        let text = warning(&["  ❯ No, exit", "    Yes, I accept"]);
        let dialog = Some(Dialog {
            kind: DialogKind::BypassWarning,
            key: None,
        });
        assert_eq!(p.dialog(&text), dialog);
        assert!(!p.input_ready(&text));
    }

    #[test]
    fn an_accepting_profile_steers_the_bypass_warning_to_accept() {
        let p = ClaudeProfile::accepting_bypass_warning(true);
        let keyed = |text: &str| p.dialog(text).map(|d| (d.kind, d.key));
        let on_no = warning(&["  ❯ No, exit", "    Yes, I accept"]);
        assert_eq!(
            keyed(&on_no),
            Some((DialogKind::BypassWarning, Some(TrustKey::Down)))
        );
        let on_yes = warning(&["    No, exit", "  ❯ Yes, I accept"]);
        assert_eq!(
            keyed(&on_yes),
            Some((DialogKind::BypassWarning, Some(TrustKey::Enter)))
        );
        // Never Enter blind: no readable pointer, no key.
        let unreadable = warning(&["    No, exit", "    Yes, I accept"]);
        assert_eq!(keyed(&unreadable), Some((DialogKind::BypassWarning, None)));
        // A layout with "Yes" first steers up from "No".
        let yes_first = warning(&["    Yes, I accept", "  ❯ No, exit"]);
        assert_eq!(
            keyed(&yes_first),
            Some((DialogKind::BypassWarning, Some(TrustKey::Up)))
        );
    }

    /// The copy leaves only the trust prompt to the user. Nothing else changes, including
    /// whether it accepts the warning.
    #[test]
    fn the_trust_leaving_copy_keeps_the_warning_choice() {
        use crate::agent::{ProfileRegistry, TrustPolicy};

        let kinds = [
            DialogKind::Trust,
            DialogKind::FullAccess,
            DialogKind::BypassWarning,
            DialogKind::UpdatePrompt,
        ];
        let left = |p: &dyn AgentProfile| kinds.map(|kind| p.leaves_dialog_to_user(kind));
        for accept in [false, true] {
            let original = ClaudeProfile::accepting_bypass_warning(accept);
            assert_eq!(left(&original), [false; 4]);
            let copy = original.leaving_trust_to_user().unwrap();
            let again = copy.leaving_trust_to_user().unwrap();
            for copy in [copy, again] {
                assert_eq!(copy.id(), original.id());
                assert_eq!(left(copy.as_ref()), [true, false, false, false]);
                for text in [
                    screen(&[" ❯ No, exit", "   Yes, I trust this folder"]),
                    screen(&["   No, exit", " ❯ Yes, I trust this folder"]),
                    screen(&["   No, exit", "   Yes, I trust this folder"]),
                    warning(&["  ❯ No, exit", "    Yes, I accept"]),
                    warning(&["    No, exit", "  ❯ Yes, I accept"]),
                    "Claude Code\n esc to interrupt".into(),
                ] {
                    assert_eq!(copy.classify(&text), original.classify(&text), "{text}");
                }
                let launch = |p: &dyn AgentProfile| {
                    let (perms, trust) = (Permissions::Unattended, TrustPolicy::unattended());
                    p.launch(&perms, &trust, Path::new("/x"), ShellKind::Posix)
                };
                assert_eq!(launch(copy.as_ref()), launch(&original));
            }
        }
        // The built-in constructors still leave nothing to the user.
        assert_eq!(left(&ClaudeProfile::new()), [false; 4]);
        let builtin = ProfileRegistry::builtin();
        for id in builtin.ids() {
            let profile = builtin.get(&id).unwrap();
            let copy = profile.leaving_trust_to_user();
            assert_eq!(copy.is_some(), id == "claude", "{id}");
            assert_eq!(left(profile.as_ref()), [false; 4], "{id}");
        }
    }

    #[test]
    fn the_latest_of_trust_dialog_and_bypass_warning_counts() {
        let p = ClaudeProfile::accepting_bypass_warning(true);
        let trust_yes = screen(&["   No, exit", " ❯ Yes, I trust this folder"]);
        let warning_no = warning(&["  ❯ No, exit", "    Yes, I accept"]);
        let then_warning = format!("{trust_yes}\n{warning_no}");
        assert_eq!(
            p.dialog(&then_warning).map(|d| (d.kind, d.key)),
            Some((DialogKind::BypassWarning, Some(TrustKey::Down)))
        );
        let then_trust = format!("{warning_no}\n{trust_yes}");
        assert_eq!(p.dialog(&then_trust), trust(Some(TrustKey::Enter)));
    }

    #[test]
    fn ready_needs_a_brand_marker_and_a_composer_marker() {
        let p = ClaudeProfile::new();
        assert!(p.input_ready("Claude Code\n> \n esc to interrupt"));
        assert!(p.input_ready("cwd: /x\n ctrl-c to quit"));
        assert!(p.input_ready(" bypass permissions mode\n type your message"));
        assert!(p.input_ready(
            " ▐▛███▛█   Claude Code v2.1.293\n❯ \n  ⏵⏵ auto mode on (shift+tab to cycle)"
        ));
        assert!(p.input_ready(" Claude Code v2.1.293\n◐ medium · /effort"));
        assert!(!p.input_ready(" ▐▛███▛█   Claude Code v2.1.293"));
        assert!(!p.input_ready("❯ \n  ⏵⏵ auto mode on (shift+tab to cycle) · /effort"));
        assert_eq!(
            p.classify("Claude Code\n esc to interrupt"),
            ScreenState::InputReady
        );
        assert_eq!(p.classify("Claude Code"), ScreenState::Unknown);
    }

    #[test]
    fn a_dialog_is_never_ready() {
        let p = ClaudeProfile::new();
        let text = format!(
            "{}\n Claude Code\n (shift+tab to cycle)",
            screen(&[" ❯ No, exit", "   Yes, I trust this folder"])
        );
        assert!(!p.input_ready(&text));
        assert!(matches!(p.classify(&text), ScreenState::Dialog(_)));
    }

    #[test]
    fn the_slash_menu_row_below_the_composer_is_not_the_composer() {
        let p = ClaudeProfile::new();
        let menu = [
            "❯ /clear",
            "──────────",
            "  ❯ /clear                      Start a new session with empty context",
            "                                /resume)",
        ]
        .join("\n");
        assert_eq!(p.pending_input(&menu, "/clear"), Some(true));
        // The default rule reads the menu row instead.
        assert_eq!(
            crate::agent::detect::pending_input_default(&menu, "/clear"),
            Some(false)
        );
        // A bordered composer (older builds) is still read.
        let sent = "first line of the pasted text\nsecond";
        assert_eq!(
            p.pending_input("│ > first line of the pasted text │", sent),
            Some(true)
        );
        assert_eq!(
            p.pending_input("❯ \n  ❯ /clear  menu", "/clear"),
            Some(false)
        );
    }
}
