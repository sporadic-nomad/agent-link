//! Google Antigravity CLI (`agy`). Use `agy acp` for structured prompts or
//! [`Terminal::spawn`](crate::Terminal::spawn) for a user-operated PTY.

use std::path::Path;

use crate::agent::{
    AgentProfile, Dialog, LaunchPlan, Permissions, RpcLaunch, RpcLaunchOptions, ShellKind,
    TrustPolicy,
    compatibility::{Compatibility, Evidence, EvidenceKind, Support},
};

/// The Antigravity CLI's stable-v1 ACP stdio subcommand.
pub const ANTIGRAVITY_RPC_FLAGS: &[&str] = &["acp"];

const UNATTENDED_ARGS: &[&str] = &["--dangerously-skip-permissions"];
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

    /// Builds the raw PTY command. Unattended launches skip CLI permission prompts.
    /// Startup trust policy adds no arguments.
    fn launch(
        &self,
        perms: &Permissions,
        _trust: &TrustPolicy,
        _cwd: &Path,
        _shell: ShellKind,
    ) -> LaunchPlan {
        LaunchPlan::new("agy").with_permissions(perms, UNATTENDED_ARGS, &[])
    }

    /// Builds `agy acp` with the selected permission policy. Launch-time `resume`
    /// and `probe` options add no arguments. After initialization, use `session_resume`
    /// or `session_load` on the ACP client with the exact native session ID.
    fn rpc_launch_with_options(&self, options: &RpcLaunchOptions) -> crate::Result<RpcLaunch> {
        Ok(
            RpcLaunch::new("agy", ANTIGRAVITY_RPC_FLAGS).with_permissions(
                &options.permissions,
                UNATTENDED_ARGS,
                &[],
            ),
        )
    }
}
