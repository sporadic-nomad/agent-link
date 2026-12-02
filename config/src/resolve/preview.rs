//! Display-only output. Operator arguments never enter a command used to build a preview.
use super::*;
use agent_link::agent::{Permissions, RpcLaunchOptions, ShellKind, TrustPolicy};
use std::path::Path;

/// A model or effort chip. Send its removal mutation with the current settings revision.
#[derive(Debug, Serialize)]
pub struct ArgvChip {
    /// Human-readable selected setting.
    pub text: String,
    /// Describes what removing this chip does.
    pub tooltip: String,
    /// Complete change for the instance settings editor.
    pub remove: ChipRemoval,
}

/// The only settings change that's safe to serialize. It's always a whole choice.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChipRemoval {
    /// Clear the choice, or keep its model with the model's own default effort.
    SetInstanceModelChoice {
        /// Selected instance.
        instance_id: InstanceId,
        /// Null, or the same model without its effort.
        value: Option<ModelChoice>,
    },
}

/// A display-only command before program lookup and working-folder-specific trust flags.
#[derive(Serialize)]
pub struct LaunchPreview {
    /// Configured program or first launcher candidate.
    pub program: String,
    /// Managed arguments, with user-supplied extra arguments omitted entirely.
    pub args: Vec<String>,
    /// Configured and profile-provided environment variable names, in sorted order.
    pub env_keys: Vec<String>,
    /// Removable model and effort settings.
    pub chips: Vec<ArgvChip>,
}
impl fmt::Debug for LaunchPreview {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaunchPreview")
            .field("env_keys", &self.env_keys)
            .finish_non_exhaustive()
    }
}

pub(super) fn preview(
    profile: &dyn AgentProfile,
    launch: &ResolvedInputs,
    choices: layers::Choices,
    record: &LaunchRecord,
) -> Result<LaunchPreview, ResolveError> {
    let program = launch.launchers[0].clone();
    let (mut args, env, defaults) = match launch.transport {
        Transport::AppSession => {
            let mut options = RpcLaunchOptions::default().with_launcher_override(&program);
            options.model = choices.model;
            // A registered profile may accept a word in terminals but refuse its use
            // in an RPC command. Validate the complete combination, then discard it:
            // a profile may reorder or transform private words in its returned argv.
            if !launch.extra_args.is_empty() || !launch.field_args.is_empty() {
                options.extra_args.extend_from_slice(&launch.field_args);
                options.extra_args.extend_from_slice(&launch.extra_args);
                super::rpc_launch(profile, &options).map_err(|error| match error {
                    agent_link::Error::ManagedArgument(name) => {
                        ArgumentProblem::Reserved(name.into()).into()
                    }
                    _ => ResolveError::ProfileChoice,
                })?;
                options.extra_args.clear();
            }
            // The same builder as the launch, so the preview shows the command that runs.
            let rpc =
                super::rpc_launch(profile, &options).map_err(|_| ResolveError::ProfileChoice)?;
            (rpc.args, rpc.env, rpc.env_defaults)
        }
        Transport::Terminal => {
            // The direct process builder may stat an executable on Windows. The profile's
            // pure mapping suffices here; executable-specific checks belong to materialization.
            let mut plan = profile.launch(
                &Permissions::Unattended,
                &TrustPolicy::default(),
                Path::new("."),
                ShellKind::native(),
            );
            let end = profile.options_end(&plan.args).min(plan.args.len());
            if let Some(model) = choices.model {
                let words = profile
                    .model_args(&model, &plan.args[..end])
                    .map_err(|_| ResolveError::ProfileChoice)?;
                if words.is_empty() {
                    return Err(ResolveError::UnsupportedModel);
                }
                plan.args.splice(end..end, words);
            }
            (plan.args, plan.env, plan.env_defaults)
        }
    };
    let end = profile.options_end(&args).min(args.len());
    if end < args.len()
        && launch
            .extra_args
            .iter()
            .chain(&launch.field_args)
            .any(|arg| arg == "--")
    {
        return Err(ArgumentProblem::Reserved("--".into()).into());
    }
    args.splice(end..end, launch.field_args.iter().cloned());
    let mut names: BTreeSet<_> = record.env_keys.iter().cloned().collect();
    names.extend(env.into_iter().chain(defaults).map(|(name, _)| name));
    // Without a version, the session can't start, so there's nothing more to show.
    let version = record.cli_version.as_deref();
    let session = launch.transport == Transport::AppSession;
    if session && crate::opencode::needs_rule(&record.driver_id, version).unwrap_or(false) {
        names.insert(crate::opencode::CONFIG_CONTENT_ENV.into());
    }
    let mut chips = Vec::new();
    if let Some(model) = record.model.as_ref().filter(|_| choices.is_instance) {
        let remove = |value| ChipRemoval::SetInstanceModelChoice {
            instance_id: record.instance_id.clone(),
            value,
        };
        chips.push(ArgvChip {
            text: format!("Model {model}"),
            tooltip: "Remove the instance model and its effort".into(),
            remove: remove(None),
        });
        if let Some(effort) = &record.effort {
            chips.push(ArgvChip {
                text: format!("Effort {effort}"),
                tooltip: "Remove the instance effort".into(),
                remove: remove(Some(ModelChoice {
                    model: model.clone(),
                    effort: None,
                })),
            });
        }
    }
    Ok(LaunchPreview {
        program,
        args,
        env_keys: names.into_iter().collect(),
        chips,
    })
}
