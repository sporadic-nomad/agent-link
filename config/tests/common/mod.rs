//! A host profile whose facts each test chooses. Nothing here starts a process.
#![allow(dead_code, reason = "each test target uses only some of these helpers")]

use std::sync::Arc;

use agent_link::agent::{
    AgentProfile, Dialog, ModelChoice, RpcLaunch, RpcLaunchOptions, RpcOverrides,
    SeparationEvidence, SignInCommand,
};
use agent_link::{Error, Result};
use agent_link_config::Driver;

/// A made-up agent. By default, it has only an ID.
#[derive(Clone, Default)]
pub struct TestProfile {
    pub id: String,
    /// Whether it has an RPC launch at all.
    pub rpc: bool,
    pub overrides: RpcOverrides,
    /// Whether terminal launches can choose a model.
    pub terminal_model: bool,
    /// The efforts that both kinds of launch accept.
    pub efforts: &'static [&'static str],
    pub config_dir: Option<&'static str>,
    pub keys: &'static [&'static str],
    pub routing: &'static [&'static str],
    pub login_storage: &'static [&'static str],
    pub sign_in: Option<SignInCommand>,
    pub evidence: &'static [SeparationEvidence],
    /// Refused by `check_user_args` and `check_user_env`.
    pub refused: &'static [&'static str],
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
            efforts: &["brisk", "deep"],
            ..Self::new(id)
        }
    }

    pub fn driver(self) -> Driver {
        Driver::new(Arc::new(self))
    }

    fn check_effort(&self, choice: &ModelChoice) -> Result<()> {
        match &choice.effort {
            Some(effort) if !self.efforts.contains(&effort.as_str()) => {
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

    fn dialog(&self, _: &str) -> Option<Dialog> {
        None
    }

    fn input_ready(&self, _: &str) -> bool {
        false
    }

    fn model_args(&self, choice: &ModelChoice, _: &[String]) -> Result<Vec<String>> {
        if !self.terminal_model {
            return Err(Error::Unsupported("a terminal model".into()));
        }
        self.check_effort(choice)?;
        Ok(vec!["--model".into(), choice.model.clone()])
    }

    fn config_dir_env(&self) -> Option<&'static str> {
        self.config_dir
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
        args.iter().try_for_each(|arg| self.check(arg))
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
        if let Some(choice) = &options.model {
            self.check_effort(choice)?;
        }
        Ok(RpcLaunch::new(&self.id, &["--rpc"]))
    }
}
