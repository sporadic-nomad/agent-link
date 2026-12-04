//! A host profile whose facts each test chooses, and a settings row in memory. Nothing here
//! starts a process.
#![allow(dead_code, reason = "each test target uses only some of these helpers")]

pub mod repository;
pub mod secret_store;

use std::path::Path;
use std::sync::Arc;

use agent_link::agent::compatibility::{Compatibility, Evidence};
use agent_link::agent::{
    AgentProfile, Dialog, LaunchPlan, ModelChoice, Permissions, RpcLaunch, RpcLaunchOptions,
    RpcOverrides, SeparationEvidence, ShellKind, SignInCommand, TrustPolicy,
};
use agent_link::{Error, Result};
use agent_link_config::Driver;
use serde_json::{Value, json};

/// A made-up agent. By default, it has only an ID.
#[derive(Clone, Default)]
pub struct TestProfile {
    pub id: String,
    /// Whether it has an RPC launch at all.
    pub rpc: bool,
    pub overrides: RpcOverrides,
    /// Whether terminal launches can choose a model.
    pub terminal_model: bool,
    /// A model that only terminal launches refuse.
    pub terminal_refused_model: Option<&'static str>,
    /// An effort that only terminal launches refuse.
    pub terminal_refused_effort: Option<&'static str>,
    /// Supply a distinct profile that leaves trust to the operator.
    pub leave_trust_copy: bool,
    /// Synthetic login-status command for tests that observe both subprocesses.
    pub login_check: Option<agent_link::agent::LoginCheck>,
    /// Whether both kinds of launch refuse a model without a `/`.
    pub needs_provider: bool,
    /// Whether both kinds of launch refuse a model without an effort.
    pub needs_effort: bool,
    /// The efforts that both kinds of launch accept.
    pub accepted_efforts: &'static [&'static str],
    /// The efforts that the profile lists.
    pub listed_efforts: &'static [&'static str],
    /// The entry in its model list that means its default model.
    pub default_model_alias: Option<&'static str>,
    /// What the profile records about its tests.
    pub compatibility: &'static [Evidence],
    pub config_dir: Option<&'static str>,
    pub default_config_dir: Option<&'static str>,
    /// Folders in the home folder that can sign in every config folder.
    pub shared_logins: &'static [&'static str],
    pub keys: &'static [&'static str],
    pub routing: &'static [&'static str],
    pub login_storage: &'static [&'static str],
    pub sign_in: Option<SignInCommand>,
    pub evidence: &'static [SeparationEvidence],
    /// Refused by `check_user_args` and `check_user_env`.
    pub refused: &'static [&'static str],
    /// Optional prefix whose error deliberately repeats an operator argument.
    pub private_arg_error: Option<&'static str>,
    /// Like `private_arg_error`, but only while building the RPC command.
    pub private_rpc_error: Option<&'static str>,
    /// A pair of options that may be used separately but never together.
    pub incompatible_args: Option<(&'static str, &'static str)>,
    /// Echo the launcher override into an argument to observe what the RPC builder received.
    pub show_launcher_arg: bool,
    /// Variables that its RPC launches always set.
    pub rpc_env: &'static [&'static str],
    /// Initial terminal arguments, including any operands after the options.
    pub terminal_args: &'static [&'static str],
    /// Variables that its terminal launches always set.
    pub terminal_env: &'static [&'static str],
    /// Variables that its terminal launches set only if the host doesn't.
    pub terminal_env_defaults: &'static [&'static str],
    /// Its MCP mapping, the same for both kinds of launch.
    pub mcp: Option<agent_link::tools::McpBackend>,
    /// Operands that its RPC launches end with, after a `--`.
    pub rpc_operands: &'static [&'static str],
}

impl TestProfile {
    pub fn new(id: &str) -> Self {
        Self {
            id: id.into(),
            ..Self::default()
        }
    }

    /// With an RPC launch that applies every override, and a terminal model choice.
    pub fn full(id: &str) -> Self {
        Self {
            rpc: true,
            overrides: RpcOverrides::default()
                .with_launcher(true)
                .with_model(true)
                .with_extra_args(true),
            terminal_model: true,
            accepted_efforts: &["brisk", "deep"],
            ..Self::new(id)
        }
    }

    pub fn driver(self) -> Driver {
        Driver::new(Arc::new(self))
    }

    fn check_choice(&self, choice: &ModelChoice) -> Result<()> {
        if self.needs_provider && !choice.model.contains('/') {
            return Err(Error::InvalidInput("the model needs a provider".into()));
        }
        if self.needs_effort && choice.effort.is_none() {
            return Err(Error::InvalidInput("the model needs an effort".into()));
        }
        match &choice.effort {
            Some(effort) if !self.accepted_efforts.contains(&effort.as_str()) => {
                Err(Error::Unsupported("that effort".into()))
            }
            _ => Ok(()),
        }
    }

    fn check(&self, text: &str) -> Result<()> {
        if self.refused.contains(&text) {
            return Err(Error::InvalidInput("the host manages that".into()));
        }
        Ok(())
    }
}

impl AgentProfile for TestProfile {
    fn id(&self) -> &str {
        &self.id
    }

    fn mcp_backend(
        &self,
        _: agent_link::tools::ToolTransport,
    ) -> Option<agent_link::tools::McpBackend> {
        self.mcp
    }

    fn dialog(&self, _: &str) -> Option<Dialog> {
        None
    }

    fn input_ready(&self, _: &str) -> bool {
        false
    }

    fn launch(&self, _: &Permissions, _: &TrustPolicy, _: &Path, _: ShellKind) -> LaunchPlan {
        let mut plan = LaunchPlan::new(self.id.as_str());
        plan.args = self
            .terminal_args
            .iter()
            .map(|arg| arg.to_string())
            .collect();
        plan.env = pairs(self.terminal_env);
        plan.env_defaults = pairs(self.terminal_env_defaults);
        plan
    }

    fn model_args(&self, choice: &ModelChoice, _: &[String]) -> Result<Vec<String>> {
        if !self.terminal_model {
            return Err(Error::Unsupported("a terminal model".into()));
        }
        if self.terminal_refused_model == Some(choice.model.as_str()) {
            return Err(Error::Unsupported("that model in terminals".into()));
        }
        let effort = choice.effort.as_deref();
        if effort.is_some() && effort == self.terminal_refused_effort {
            return Err(Error::Unsupported("that effort in terminals".into()));
        }
        self.check_choice(choice)?;
        Ok(vec!["--model".into(), choice.model.clone()])
    }

    fn efforts(&self) -> &'static [&'static str] {
        self.listed_efforts
    }

    fn default_model_alias(&self) -> Option<&'static str> {
        self.default_model_alias
    }

    fn compatibility(&self) -> Compatibility {
        let mut compatibility = Compatibility::default();
        compatibility.evidence = self.compatibility;
        compatibility
    }

    fn config_dir_env(&self) -> Option<&'static str> {
        self.config_dir
    }

    fn leaving_trust_to_user(&self) -> Option<Arc<dyn AgentProfile>> {
        self.leave_trust_copy.then(|| {
            Arc::new(Self {
                terminal_args: &["copy"],
                ..self.clone()
            }) as Arc<dyn AgentProfile>
        })
    }

    fn login_check(&self) -> Option<agent_link::agent::LoginCheck> {
        self.login_check
    }

    fn default_config_dir(&self) -> Option<&'static str> {
        self.default_config_dir
    }

    fn shared_login_dirs(&self) -> &'static [&'static str] {
        self.shared_logins
    }

    fn api_key_env(&self) -> &'static [&'static str] {
        self.keys
    }

    fn routing_env(&self) -> &'static [&'static str] {
        self.routing
    }

    fn login_storage_env(&self) -> &'static [&'static str] {
        self.login_storage
    }

    fn sign_in_command(&self) -> Option<SignInCommand> {
        self.sign_in
    }

    fn separation_evidence(&self) -> &'static [SeparationEvidence] {
        self.evidence
    }

    fn check_user_args(&self, args: &[String]) -> Result<()> {
        if let Some((a, b)) = self.incompatible_args {
            if [a, b].iter().all(|word| args.iter().any(|arg| arg == word)) {
                return Err(Error::InvalidInput(args.join(" ")));
            }
        }
        for arg in args {
            if let Some(name) = self.refused.iter().find(|name| **name == arg) {
                return Err(Error::ManagedArgument(name));
            }
            if self
                .private_arg_error
                .is_some_and(|prefix| arg.starts_with(prefix))
            {
                // A third-party diagnostic can repeat the entire private argument.
                return Err(Error::InvalidInput(format!("invalid {arg}")));
            }
        }
        Ok(())
    }

    fn check_user_env(&self, name: &str) -> Result<()> {
        self.check(name)
    }

    fn rpc_overrides(&self) -> RpcOverrides {
        self.overrides
    }

    fn rpc_launch_with_options(&self, options: &RpcLaunchOptions) -> Result<RpcLaunch> {
        if !self.rpc {
            return Err(Error::Unsupported("RPC launches".into()));
        }
        if self
            .private_rpc_error
            .is_some_and(|prefix| options.extra_args.iter().any(|arg| arg.starts_with(prefix)))
        {
            return Err(Error::Unsupported(options.extra_args.join(" ")));
        }
        if let Some(choice) = &options.model {
            self.check_choice(choice)?;
        }
        let program = options.launcher_override.as_deref().unwrap_or(&self.id);
        let mut launch = RpcLaunch::new(program, &["--rpc"]);
        if self.show_launcher_arg {
            launch.args.push(program.into());
        }
        launch.env = pairs(self.rpc_env);
        if !self.rpc_operands.is_empty() {
            launch.args.push("--".into());
            launch
                .args
                .extend(self.rpc_operands.iter().map(|it| (*it).into()));
        }
        Ok(launch)
    }
}

fn pairs(names: &[&str]) -> Vec<(String, String)> {
    names
        .iter()
        .map(|name| (name.to_string(), "value".into()))
        .collect()
}

/// Values that aren't a model and its effort. A value with only one of them is never a
/// choice.
pub fn wrong_choices() -> Vec<Value> {
    vec![
        json!("private-value"),
        json!(5),
        json!({}),
        json!({ "model": "private-value" }),
        json!({ "effort": "private-value" }),
        json!({ "effort": null }),
        json!({ "model": null, "effort": null }),
        json!({ "model": null, "effort": "private-value" }),
        json!({ "model": 5, "effort": null }),
        json!({ "model": "private-value", "effort": 5 }),
        json!({ "model": "private-value", "effort": ["high"] }),
        json!({ "model": "private-value", "effort": null, "speed": null }),
        // Serde can also read a list as an object.
        json!(["private-value", null]),
        json!(["private-value", "high"]),
    ]
}
