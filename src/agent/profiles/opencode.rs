//! opencode: no startup dialog, the ready composer, and how to start it.
//!
//! Composer submission evidence has not been measured for the supplied profile. An
//! unreadable composer returns `SubmitUnverified`; use measured profile support or
//! the structured RPC transport when verified delivery is required. A host that accepts
//! unverified submission can opt into `UnreadableComposer::EnterOnce`: one Enter without
//! composer evidence, reported as `UnverifiedEnter` (not measured against opencode).
//!
//! | | opencode |
//! |---|---|
//! | `launchers()` | `opencode` |
//! | `launch()` | `opencode`; unattended: env default [`OPENCODE_PERMISSION_ENV`]`=`[`OPENCODE_PERMISSION_DEFAULT`]; no pre-trust (no trust dialog) |
//! | `model_args()` | `-m <id>`; a requested effort is refused (no TUI effort option); flag declared from a prior 1.18.21 help listing, not recorded here |
//! | `question_dialog()` | numbered `question` picker with custom answer and keyboard footer (1.18.21) |
//! | `reset_command()` | `/new` |
//! | `login_check()` | none (`opencode auth list` is a listing, not a check) |
//! | `rpc_launch()` | `opencode` + [`OPENCODE_RPC_FLAGS`] + the unattended env default (no resume flag); explicit policy through `rpc_launch_with_options()` |
//! | `signals()` | title spinner not measured; sync frames once its DECRQM 2026 query is answered; OSC 9;4 not measured |
//! | `ambient_feed()` | feature `turns`: best-effort replies from its TUI's server — `/event` `session.idle`, then the last assistant message's text parts when it finished `stop` (shapes of 1.18.21 as recorded by the predecessor crate; synthetic fixtures only, no live check) |
//! | `ambient_feed_launch()` | feature `turns`, only through `AgentTerminal::spawn_with_ambient_feed`: `--port <free loopback port> --hostname 127.0.0.1`, env `OPENCODE_SERVER_USERNAME=opencode`, `OPENCODE_SERVER_PASSWORD=<fresh 32 hex digits>` |

use std::path::Path;

use super::user_input::{ArgRules, NextWord, Syntax, check_env, with_aws_keys, with_aws_routing};
use crate::agent::detect::{dialog_at_bottom, has_any};
use crate::agent::{
    AgentProfile, Dialog, LaunchPlan, ModelChoice, Permissions, RpcLaunch, RpcLaunchOptions,
    RpcOverrides, RpcProtocol, ShellKind, SignInCommand, SignalHints, TrustPolicy, Unlock,
};
use crate::screen::normalize;

/// Live ACP results for 2.4.2, recorded in `docs/agent-launch-validation.md`.
const OPENCODE_2_4_2: crate::agent::compatibility::Evidence =
    crate::agent::compatibility::Evidence {
        operation: "",
        kind: crate::agent::compatibility::EvidenceKind::LiveCheck,
        cli_version: Some("2.4.2"),
        platform: Some("macos-aarch64"),
        source: "docs/agent-launch-validation.md",
    };

/// opencode's headless stdio subcommand: Agent Client Protocol (`acp`).
pub const OPENCODE_RPC_FLAGS: &[&str] = &["acp"];

/// opencode's env override for its `permission` config section: a JSON object merged over
/// whatever the user's `opencode.json` resolved to.
pub const OPENCODE_PERMISSION_ENV: &str = "OPENCODE_PERMISSION";

/// Broad unattended default (YOLO equivalent) for PTY and RPC launches. Applied only
/// under [`Permissions::Unattended`] and only when the host env policy does not set
/// [`OPENCODE_PERMISSION_ENV`]. Explicit CLI rules can still constrain operations.
///
/// Source evidence: OpenCode v1.18.25 `packages/core/src/v1/config/permission.ts`
/// accepts wildcard keys, and `packages/opencode/src/config/config.ts` merges this env
/// object over native permission config. Live ACP check on macOS arm64, v1.18.25:
/// a real `task` subagent read an external marker file and returned it to its parent
/// with this value and with the narrow workaround, using a local scripted model peer.
/// Native policy remained pending at the deadline without forwarding an approval.
/// This evidence does not cover OpenCode v2. **2.4.2 ignores this variable**, so a main
/// session there still asked before a read (see `docs/agent-launch-validation.md`). This
/// profile's launches don't know the version and still set only this variable.
pub const OPENCODE_PERMISSION_DEFAULT: &str = r#"{"*":"allow"}"#;

/// Narrow compatibility workaround, distinct from the broad unattended default.
/// Pre-allows only `external_directory`. A permission request raised inside a
/// subagent (the `task` tool) is neither forwarded to the client nor answered: opencode
/// looks the subagent's session up in its ACP registry, misses (only client-created
/// sessions are registered) and drops the request, so the tool waits forever and the turn
/// never ends — a healthy-looking session stuck at "working", nothing logged. A subagent
/// straying outside the project (a `~/.m2` glob, a `/tmp` read) hits `external_directory`,
/// so allowing it removes that trigger. Other subagent permission requests can still hang.
/// Confirmed against opencode 1.18.21; still present in 1.18.25.
///
/// Select explicitly with [`Permissions::Custom`] and an env entry
/// `(OPENCODE_PERMISSION_ENV.into(), OPENCODE_EXTERNAL_DIRECTORY_WORKAROUND.into())`,
/// or set it in the host env policy. [`Permissions::AgentDefault`] applies no workaround.
pub const OPENCODE_EXTERNAL_DIRECTORY_WORKAROUND: &str = r#"{"external_directory":"allow"}"#;

// Sources for the lists below are in docs/permissions-and-probes.md ("Profile facts").
/// Incomplete: OpenCode reads any key variable that its models.dev catalogue names.
const API_KEY_ENV: &[&str] = with_aws_keys![
    "OPENCODE_API_KEY",
    "OPENCODE_AUTH_CONTENT",
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_GENERATIVE_AI_API_KEY",
    "AZURE_API_KEY",
    "OPENROUTER_API_KEY",
    "GROQ_API_KEY",
    "MISTRAL_API_KEY",
    "XAI_API_KEY",
    "DEEPSEEK_API_KEY",
    "GITHUB_TOKEN",
    "CLOUDFLARE_API_TOKEN",
    "ANTHROPIC_AUTH_TOKEN",
    "AZURE_OPENAI_API_KEY",
    "AZURE_COGNITIVE_SERVICES_API_KEY",
    "GOOGLE_VERTEX_API_KEY",
];

const ROUTING_ENV: &[&str] = with_aws_routing![
    "OPENCODE_MODELS_URL",
    "OPENCODE_MODELS_PATH",
    "AZURE_RESOURCE_NAME",
    "AZURE_COGNITIVE_SERVICES_RESOURCE_NAME",
    "CLOUDFLARE_ACCOUNT_ID",
    "CLOUDFLARE_GATEWAY_ID",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_CLOUD_PROJECT",
    "GCLOUD_PROJECT",
    "GOOGLE_CLOUD_LOCATION",
    "GOOGLE_VERTEX_PROJECT",
    "GOOGLE_VERTEX_LOCATION",
    "VERTEX_LOCATION",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_CUSTOM_HEADERS",
    "OPENAI_BASE_URL",
    "OPENAI_ORG_ID",
    "OPENAI_PROJECT_ID",
    "OPENAI_CUSTOM_HEADERS",
    "GOOGLE_VERTEX_ENDPOINT",
    "GOOGLE_CLOUD_QUOTA_PROJECT",
    "GCE_METADATA_HOST",
    "GCE_METADATA_IP",
    "GCE_METADATA_ROOT",
    "GOOGLE_API_CERTIFICATE_CONFIG",
    "CLOUDSDK_CONFIG",
];

const LOGIN_STORAGE_ENV: &[&str] = &["OPENCODE_DB", "XDG_DATA_HOME", "XDG_STATE_HOME"];

/// Config variables can set permissions, models, providers and MCP servers. The server
/// variables belong to [`AgentProfile::ambient_feed_launch`]'s launches. `OPENCODE_ROUTE`
/// can open a chosen session in the terminal UI. `OPENCODE_TEST_HOME` replaces the home
/// folder for some files.
const MANAGED_ENV: &[&str] = &[
    OPENCODE_PERMISSION_ENV,
    "OPENCODE_CONFIG",
    "OPENCODE_CONFIG_CONTENT",
    "OPENCODE_CLI_CONFIG_CONTENT",
    "XDG_CONFIG_HOME",
    "OPENCODE_SERVER_USERNAME",
    "OPENCODE_SERVER_PASSWORD",
    "OPENCODE_PASSWORD",
    "OPENCODE_ROUTE",
    "OPENCODE_TEST_HOME",
];

/// From the 2.4.2 help, plus 1.x options. 2.4.2 also accepts its short names after two
/// dashes, so `--s` is `--session`.
const REFUSED_OPTIONS: &[&str] = &[
    "--auto",
    "--no-auto",
    "--yolo",
    "--dangerously-skip-permissions",
    "--agent",
    "--model",
    "-m",
    "--variant",
    "--server",
    "--continue",
    "-c",
    "--session",
    "-s",
    "--fork",
    "--port",
    "--hostname",
    "--mdns",
    "--cors",
    "--cwd",
    "--login",
    "--c",
    "--s",
    "--m",
];

/// 2.4.2's parser reads every word that starts with a dash as an option, never as a value,
/// apart from numbers. A bare word is the project folder.
const ARG_RULES: ArgRules = ArgRules {
    agent: "opencode",
    syntax: Syntax::Joined,
    refused: REFUSED_OPTIONS,
    refused_anywhere: &[],
    value_options: &[&["--prompt", "--log-level", "--completions"]],
    next_word: NextWord::NotDashed,
    subcommands: &[
        "upgrade",
        "update",
        "uninstall",
        "acp",
        "api",
        "debug",
        "auth",
        "mcp",
        "plugin",
        "models",
        "stats",
        "mini",
        "run",
        "session",
        "service",
        "reload",
        "machine",
        "pair",
        "serve",
    ],
    refused_operand: Some("a project folder"),
    config: None,
};

// Ready composer. verified: opencode 1.18.21 (cold launch, signed out; no fixture): the
// logo is block art, so "opencode" is not on screen; the composer shows "Ask anything…" with
// "tab agents" / "ctrl+p commands" hints. The older rule ("opencode" + a composer hint)
// stays for older builds.
const READY_PROMPT: &str = "ask anything";
const READY_HINTS: &[&str] = &["tab agents", "ctrl+p commands"];
const LEGACY_HINTS: &[&str] = &["type a message", "press enter", "ctrl+c"];

/// opencode's screens. It shows no startup dialog. Pending input uses the default rule:
/// opencode's composer (`┃  Ask anything…`) has no prompt marker, so it reads `None`
/// (unreadable) — not measured with a paste. A submit therefore gets no Enter unless it
/// opts into [`UnreadableComposer::EnterOnce`](crate::agent::UnreadableComposer::EnterOnce).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OpencodeProfile;

impl AgentProfile for OpencodeProfile {
    #[cfg(feature = "tools")]
    fn mcp_backend(
        &self,
        transport: crate::tools::ToolTransport,
    ) -> Option<crate::tools::McpBackend> {
        match transport {
            crate::tools::ToolTransport::Rpc => Some(crate::tools::McpBackend::Acp),
            crate::tools::ToolTransport::Pty => None,
        }
    }
    fn compatibility(&self) -> crate::agent::compatibility::Compatibility {
        use crate::agent::compatibility::{Compatibility, Evidence, EvidenceKind, Support};
        Compatibility {
            revision: Some(env!("CARGO_PKG_VERSION")),
            pty: Support::Supported,
            rpc_launch: Support::Supported,
            login_check: Support::Unsupported,
            evidence: &[
                // A host's finished app-session driver, on the installed version.
                Evidence {
                    operation: "host app session: prompt, unattended action without a request, \
                                exact-session reopen with one follow-up, model lookup and a \
                                local stdio MCP call",
                    kind: EvidenceKind::LiveCheck,
                    cli_version: Some("2.4.2"),
                    platform: Some("macos-aarch64"),
                    source: "docs/agent-launch-validation.md",
                },
                Evidence {
                    operation: "question dialog recognition",
                    kind: EvidenceKind::CapturedTerminal,
                    cli_version: Some("1.18.21"),
                    platform: Some("macos-aarch64"),
                    source: "tests/fixtures/opencode-1.18.21-question.bin",
                },
                #[cfg(feature = "questions")]
                Evidence {
                    operation: "session-bound PTY question observation and HTTP answer",
                    kind: EvidenceKind::LiveCheck,
                    cli_version: Some("1.18.21"),
                    platform: Some("macos-aarch64"),
                    source: "tests/fixtures/questions/opencode-1.18.21/README.md",
                },
                Evidence {
                    operation: "ready screen recognition",
                    kind: EvidenceKind::SyntheticFixture,
                    cli_version: Some("1.18.21"),
                    platform: None,
                    source: "src/agent/profiles/opencode.rs",
                },
                #[cfg(feature = "turns")]
                Evidence {
                    operation: "ambient turn feed from the TUI server: launch flags, routes and event shapes",
                    kind: EvidenceKind::Declaration,
                    cli_version: Some("1.18.21"),
                    platform: None,
                    source: "docs/pty-ambient-turns.md",
                },
                #[cfg(feature = "turns")]
                Evidence {
                    operation: "ambient turn feed client rules and server-owner check against a scripted server",
                    kind: EvidenceKind::SyntheticFixture,
                    cli_version: None,
                    platform: Some("macos-aarch64"),
                    source: "tests/ambient_feed.rs",
                },
                #[cfg(feature = "questions")]
                Evidence {
                    operation: "ambient question list and reply on the TUI server without a directory query",
                    kind: EvidenceKind::Declaration,
                    cli_version: Some("1.18.21"),
                    platform: None,
                    source: "docs/agents-and-delivery.md",
                },
                #[cfg(feature = "questions")]
                super::AMBIENT_QUESTION_RELAY,
                Evidence {
                    operation: "unattended ACP subagent external-file read with local model peer",
                    kind: EvidenceKind::LiveCheck,
                    cli_version: Some("1.18.25"),
                    platform: Some("macos-aarch64"),
                    source: "docs/permission-validation.md",
                },
                // Only the argv construction is tested here. The flag itself is carried
                // from a prior measurement that this repository does not record.
                Evidence {
                    operation: "PTY model flag in the default TUI command",
                    kind: EvidenceKind::Declaration,
                    cli_version: Some("1.18.21"),
                    platform: None,
                    source: "docs/agents-and-delivery.md",
                },
                super::MODEL_ARGV_EVIDENCE,
                Evidence {
                    operation: "ACP initialize advertises session/resume and session/load; both \
                                restore the exact session without a prompt, and a made-up ID is \
                                rejected",
                    ..OPENCODE_2_4_2
                },
                Evidence {
                    operation: "ACP permission requests offer allow_once, allow_always and \
                                reject_once, in that order",
                    ..OPENCODE_2_4_2
                },
                // The rule is added by `agent-link-config`, not by this profile's launches.
                Evidence {
                    operation: "ACP full access with the V2 rule in OPENCODE_CONFIG_CONTENT, for \
                                file reads in the main session and a direct subagent",
                    ..OPENCODE_2_4_2
                },
            ],
        }
    }

    fn id(&self) -> &str {
        "opencode"
    }

    fn dialog(&self, _text: &str) -> Option<Dialog> {
        None
    }

    fn question_dialog(&self, screen: &str) -> bool {
        // The final blank panel row still draws its left border below the controls.
        let screen = screen.trim_end();
        let panel = screen
            .rsplit_once('\n')
            .filter(|(_, last)| last.trim() == "┃")
            .map_or(screen, |(body, _)| body);
        dialog_at_bottom(
            panel,
            24,
            ". type your own answer",
            &["↑↓ select", "enter submit"],
            "esc dismiss",
        )
    }

    fn input_ready(&self, screen: &str) -> bool {
        let text = normalize(screen);
        (text.contains(READY_PROMPT) && has_any(&text, READY_HINTS))
            || (text.contains("opencode") && has_any(&text, LEGACY_HINTS))
    }

    fn launchers(&self) -> &'static [&'static str] {
        &["opencode"]
    }

    /// The permission default is env, not a flag: a host typing the launch line into a
    /// running shell must put it into the shell's spawn env
    /// ([`LaunchPlan::merge_env_into`]).
    fn launch(
        &self,
        perms: &Permissions,
        _trust: &TrustPolicy,
        _cwd: &Path,
        _shell: ShellKind,
    ) -> LaunchPlan {
        LaunchPlan::new("opencode").with_permissions(
            perms,
            &[],
            &[(OPENCODE_PERMISSION_ENV, OPENCODE_PERMISSION_DEFAULT)],
        )
    }

    /// `-m <id>` after the permission arguments; the permission env is unchanged.
    /// The TUI command has no reasoning-effort option, so any requested effort returns
    /// [`Error::Unsupported`](crate::Error::Unsupported) instead of launching without
    /// it. Omit the effort to select only the model.
    ///
    /// Like the Codex mapping, a base word spelling the model option (`-m…`, `--model`
    /// or `--model=…`) returns [`Error::InvalidInput`](crate::Error::InvalidInput), even
    /// as another option's operand.
    ///
    /// Evidence: `-m` is listed by opencode 1.18.21's TUI help per prior measurement;
    /// not re-recorded here; opencode 2.x not covered. That measurement found
    /// `--variant` on `opencode run` only, which this profile does not launch.
    fn model_args(&self, choice: &ModelChoice, base_args: &[String]) -> crate::Result<Vec<String>> {
        super::requested_effort(self, choice)?;
        if base_args
            .iter()
            .any(|word| word.starts_with("-m") || word == "--model" || word.starts_with("--model="))
        {
            return Err(crate::Error::InvalidInput(
                "opencode launch already supplies a model".into(),
            ));
        }
        Ok(vec!["-m".into(), choice.model.clone()])
    }

    fn reset_command(&self) -> Option<&'static str> {
        Some("/new")
    }

    fn display_name(&self) -> &str {
        "OpenCode"
    }

    fn homepage(&self) -> Option<&str> {
        Some("https://opencode.ai")
    }

    fn config_dir_env(&self) -> Option<&'static str> {
        Some("OPENCODE_CONFIG_DIR")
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

    // Config can add providers and models. These are all in `MANAGED_ENV`.
    fn model_list_env(&self) -> &'static [&'static str] {
        &[
            "OPENCODE_CONFIG",
            "OPENCODE_CONFIG_CONTENT",
            "OPENCODE_CLI_CONFIG_CONTENT",
            "XDG_CONFIG_HOME",
            "OPENCODE_TEST_HOME",
        ]
    }

    fn sign_in_command(&self) -> Option<SignInCommand> {
        Some(SignInCommand::Fixed(&["auth", "login"]))
    }

    fn check_user_args(&self, args: &[String]) -> crate::Result<()> {
        ARG_RULES.check(args)
    }

    fn managed_launch_env(&self) -> &'static [&'static str] {
        &[OPENCODE_PERMISSION_ENV]
    }

    fn check_user_env(&self, name: &str) -> crate::Result<()> {
        check_env(self.id(), name, self.config_dir_env(), MANAGED_ENV)
    }

    /// Its TUI's own server: OpenCode writes no transcript to tail. Best effort, read from
    /// the shapes of 1.18.21 (see [`turns::ambient`](crate::agent::turns::ambient)); OpenCode
    /// 2.x is not covered.
    #[cfg(feature = "turns")]
    fn ambient_feed(
        &self,
    ) -> Option<std::sync::Arc<dyn crate::agent::turns::ambient::AmbientFeed>> {
        Some(std::sync::Arc::new(
            super::ambient::opencode::OpencodeServer,
        ))
    }

    /// `--port <a loopback port free at spawn> --hostname 127.0.0.1` and Basic auth:
    /// `OPENCODE_SERVER_USERNAME=opencode`, a fresh 32-hex-digit
    /// `OPENCODE_SERVER_PASSWORD` from 16 bytes of OS randomness.
    #[cfg(feature = "turns")]
    fn ambient_feed_launch(
        &self,
        plan: &mut LaunchPlan,
    ) -> crate::Result<Option<crate::agent::turns::ambient::AmbientEndpoint>> {
        super::ambient::opencode::launch_server(plan).map(Some)
    }

    /// verified: opencode 1.18.21, cold launch only — title `OpenCode`; it asks DECRQM 2026
    /// and draws DEC 2026 frames once answered (the crate answers by default; with
    /// `answer_queries` off it depends on the host's renderer); spinner and OSC 9;4 not
    /// measured.
    fn signals(&self) -> SignalHints {
        SignalHints {
            title_spinner: false,
            osc_progress: Unlock::Unknown,
            sync_frames: Unlock::WhenQueryAnswered,
        }
    }

    // No `login_check`: `opencode auth list` is a credential listing that exits 0 whether or
    // not the provider the project uses has credentials, so it cannot answer the question.

    fn rpc_overrides(&self) -> RpcOverrides {
        RpcOverrides {
            launcher: true,
            model: false,
            extra_args: true,
        }
    }

    /// `opencode acp` speaks ACP stable v1.
    fn rpc_protocol(&self) -> Option<RpcProtocol> {
        Some(RpcProtocol::Acp)
    }

    /// No resume flag: `acp` takes no `--continue`. Restore the exact session after
    /// `initialize` instead, with `session/resume` or `session/load`. 2.4.2 advertised and
    /// accepted both (`docs/agent-launch-validation.md`). `probe` changes nothing.
    fn rpc_launch_with_options(&self, options: &RpcLaunchOptions) -> crate::Result<RpcLaunch> {
        RpcLaunch::new("opencode", OPENCODE_RPC_FLAGS)
            .with_permissions(
                &options.permissions,
                &[],
                &[(OPENCODE_PERMISSION_ENV, OPENCODE_PERMISSION_DEFAULT)],
            )
            .with_options(self, options, None, super::no_acp_model)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::ScreenState;

    const LOGO: &str =
        "  █▀▀█ █▀▀█ █▀▀█ █▀▀▄ █▀▀▀ █▀▀█ █▀▀▄ █▀▀█\n  █__█ █__█ █^^^ █  █ █___ █__█ █__█ █^^^";

    #[test]
    fn the_1_18_composer_is_ready_although_opencode_is_not_on_screen() {
        let ready = format!(
            "{LOGO}\n\n  ┃  Ask anything... \"Fix a TODO in the codebase\"\n  ┃  Build  GPT-5.6\n                                   tab agents  ctrl+p commands\n  /private/tmp/apt.x                                   1.18.21"
        );
        assert_eq!(OpencodeProfile.classify(&ready), ScreenState::InputReady);
        assert_eq!(OpencodeProfile.classify(LOGO), ScreenState::Unknown);
        assert!(OpencodeProfile.input_ready("Ask anything\n ctrl+p commands"));
        assert!(!OpencodeProfile.input_ready("Ask anything"));
        assert!(!OpencodeProfile.input_ready("tab agents  ctrl+p commands"));
    }

    #[test]
    fn keeps_the_older_rule() {
        assert_eq!(
            OpencodeProfile.classify("opencode\n> type a message"),
            ScreenState::InputReady
        );
        assert!(OpencodeProfile.input_ready("opencode\npress enter to send"));
        assert!(OpencodeProfile.input_ready("opencode · ctrl+c to exit"));
        assert!(!OpencodeProfile.input_ready("opencode"));
    }

    #[test]
    fn never_reports_a_dialog() {
        let text = "Do you trust the contents of this directory? yes, continue";
        assert_eq!(OpencodeProfile.dialog(text), None);
        assert_eq!(
            OpencodeProfile.pending_input("  ┃  Ask anything", "x"),
            None
        );
    }
}
