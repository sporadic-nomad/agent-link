//! What each change does to a copy of the settings. Nothing else changes: the folder checks
//! only look at files. The whole document is checked afterwards.
//!
//! **A change checks only what it changes.** Other saved problems must never stop it, so
//! that they can be fixed one at a time. In particular, never use `driver_problems` here.

use std::path::Path;

use agent_link::final_env::check_name;
use serde_json::Value;

use super::{
    ChangeProblem, MissingItem, MutationContext, MutationError, SettingsMutation, ValueChange,
};
use crate::accounts::{self, AccountDecision, FolderProblem};
use crate::check::{
    InvalidSettings, SettingsPlace, SettingsProblem, check_json, check_text, check_text_json,
    check_value, is_variable, variable_key,
};
use crate::driver::DriverDescriptor;
use crate::driver_check::DriverProblem;
use crate::host::Host;
use crate::id::{InstanceId, McpServerId, RoleId};
use crate::instance::{AgentInstanceConfig, ModelChoice, NamedValue, StoredValue};
use crate::settings::AgentSettings;
use crate::{SecretBackendConfig, SecretRef, SecretValue};

type Result<T = (), E = MutationError> = std::result::Result<T, E>;

/// One change to a copy of the settings, with what it needs and what came of it.
pub(super) struct Change<'a> {
    pub host: &'a Host,
    pub context: &'a MutationContext,
    pub account_ids: fn() -> Option<u64>,
    pub settings: AgentSettings,
    /// New secrets, written in this order before the save.
    pub writes: Vec<SecretWrite>,
    /// A new account, whose folder doesn't exist yet.
    pub created_instance: Option<InstanceId>,
    pub created_mcp_server: Option<McpServerId>,
    pub kept_folders: Vec<String>,
}

/// The folder that the app creates for an account, which is also what a reset restores.
pub(super) fn own_folder(host: &Host, id: &InstanceId) -> String {
    let folder = host.config().accounts_root.join(id.as_str());
    let text = folder.into_os_string().into_string();
    text.expect("`Host::new` checks that it's UTF-8")
}

fn rejected(
    id: &InstanceId,
    field: &'static str,
    problem: impl Into<ChangeProblem>,
) -> MutationError {
    let id = id.clone();
    MutationError::Rejected {
        place: SettingsPlace::Instance { id, field },
        problem: problem.into(),
    }
}

fn whole(id: &InstanceId, problem: ChangeProblem) -> MutationError {
    MutationError::Rejected {
        place: SettingsPlace::WholeInstance(id.clone()),
        problem,
    }
}

fn invalid(id: &InstanceId, field: &'static str, problem: SettingsProblem) -> MutationError {
    let id = id.clone();
    MutationError::Invalid(InvalidSettings {
        place: SettingsPlace::Instance { id, field },
        problem,
    })
}

fn trim(text: String) -> String {
    text.trim().to_owned()
}

impl<'a> Change<'a> {
    /// Makes the change. After an error, the copy can be half changed, so never save it.
    pub(super) fn apply(&mut self, mutation: SettingsMutation) -> Result {
        use SettingsMutation as M;
        match mutation {
            M::AssignRole {
                role_id,
                instance_id,
            } => self.assign_role(role_id, instance_id)?,
            M::SetInstanceEnabled {
                instance_id: id,
                enabled,
            } => self.set_enabled(&id, enabled)?,
            M::CreateInstance {
                driver_id,
                display_name,
                accent_color,
            } => self.create_instance(&driver_id, display_name, accent_color)?,
            M::RemoveInstance { instance_id: id } => self.remove_instance(&id)?,
            M::ResetInstance { instance_id: id } => self.reset_instance(&id)?,
            M::SetInstanceDisplayName {
                instance_id: id,
                value,
            } => self.instance(&id)?.1.display_name = value.map(trim),
            M::SetInstanceAccentColor {
                instance_id: id,
                value,
            } => self.instance(&id)?.1.accent_color = value.map(trim),
            M::SetInstanceProgram {
                instance_id: id,
                value,
            } => self.instance(&id)?.1.program = value.map(trim),
            M::SetInstanceConfigDir {
                instance_id: id,
                value,
            } => self.set_config_dir(&id, value)?,
            // Spaces can be part of an argument.
            M::SetInstanceExtraArgs {
                instance_id: id,
                value,
            } => {
                let drivers = self.host.drivers();
                let (driver, instance) = self.instance(&id)?;
                crate::check::check_optional(&value)
                    .map_err(|why| invalid(&id, "extra_args", why))?;
                let profile = drivers.profile(&driver.id).expect("registered driver");
                crate::resolve::check_extra_args_edit(
                    driver,
                    profile.as_ref(),
                    instance,
                    value.as_deref(),
                )
                .map_err(|why| rejected(&id, "extra_args", why))?;
                instance.extra_args = value;
            }
            M::SetInstanceCredentialInheritance {
                instance_id: id,
                value,
            } => self.instance(&id)?.1.inherit_credentials = value,
            M::SetInstanceModelChoice {
                instance_id: id,
                value,
            } => self.set_model_choice(&id, value)?,
            M::AddCustomModel {
                instance_id: id,
                model,
            } => {
                let (driver, instance) = self.instance(&id)?;
                check_model_choice(driver, &id, "custom_models")?;
                let model = trim(model);
                check_model_name(&id, "custom_models", &model)?;
                instance.custom_models.push(model);
            }
            M::RemoveCustomModel {
                instance_id: id,
                model,
            } => {
                let models = &mut self.instance(&id)?.1.custom_models;
                let found = models.iter().position(|saved| *saved == model);
                models.remove(found.ok_or(MutationError::NotFound(MissingItem::CustomModel))?);
            }
            M::SetInstanceEnv {
                instance_id: id,
                name,
                new_name,
                secret,
                value,
            } => self.set_variable(&id, name, new_name, secret, value)?,
            M::RemoveInstanceEnv {
                instance_id: id,
                name,
            } => {
                let variables = &mut self.instance(&id)?.1.environment;
                let found = find_variable(variables, &name);
                variables.remove(found.ok_or(MutationError::NotFound(MissingItem::Variable))?);
            }
            M::SetInstanceDriverField {
                instance_id: id,
                key,
                value,
            } => self.set_field(&id, key, value)?,
            M::ClearInstanceDriverField {
                instance_id: id,
                key,
            } => {
                let (driver, instance) = self.instance(&id)?;
                // Otherwise, this could remove a newer release's field.
                if !driver.fields.iter().any(|field| field.key == key) {
                    return Err(MutationError::NotFound(MissingItem::Field));
                }
                instance.driver_fields.remove(&key);
            }
            M::UpsertMcpServer {
                server_id,
                display_name,
                enabled,
                transport,
            } => self.upsert_mcp_server(server_id, display_name, enabled, transport)?,
            M::RemoveMcpServer { server_id } => self.remove_mcp_server(&server_id)?,
            M::SetInstanceMcpEnabled {
                instance_id,
                server_id,
                enabled,
            } => self.set_mcp_enabled(&instance_id, &server_id, enabled)?,
        }
        Ok(())
    }

    /// The instance to change, and its driver. An unavailable instance never changes, and
    /// only [`remove_instance`](Self::remove_instance) works without a driver.
    pub(super) fn instance(
        &mut self,
        id: &InstanceId,
    ) -> Result<(&'a DriverDescriptor, &mut AgentInstanceConfig)> {
        let instance = self.settings.instances.get_mut(id);
        let instance = instance.ok_or(MutationError::NotFound(MissingItem::Instance))?;
        let driver = instance.driver(self.host.drivers());
        let driver = driver.ok_or_else(|| whole(id, ChangeProblem::Unavailable))?;
        Ok((driver, instance))
    }

    // Roles and whole instances

    /// Whatever the role now uses must work, even if it's a default. Roles that follow this
    /// one use the same instance.
    fn assign_role(&mut self, role: RoleId, instance: Option<InstanceId>) -> Result {
        match instance {
            Some(instance) => self.settings.roles.insert(role.clone(), instance),
            None => self.settings.roles.remove(&role),
        };
        let used = self.settings.instance_for(&role, self.host);
        let used = used.ok_or(MutationError::NotFound(MissingItem::Role))?;
        let instance = self.settings.instances.get(used);
        let instance = instance.ok_or(MutationError::NotFound(MissingItem::Instance))?;

        let drivers = self.host.drivers();
        let problem = if instance.driver(drivers).is_none() {
            ChangeProblem::Unavailable
        } else if !instance.enabled {
            ChangeProblem::Disabled
        } else if let Err(problem) = instance.check_app_sessions(drivers) {
            problem.into()
        } else {
            return Ok(());
        };
        let place = SettingsPlace::Role(role);
        Err(MutationError::Rejected { place, problem })
    }

    /// Every role that uses an instance, whether it's assigned or not.
    fn check_unused(&self, id: &InstanceId) -> Result<(), ChangeProblem> {
        let roles = self.host.config().roles.iter().map(|role| &role.id);
        let users = roles.filter(|role| self.settings.instance_for(role, self.host) == Some(id));
        let users: Vec<_> = users.cloned().collect();
        if users.is_empty() {
            Ok(())
        } else {
            Err(ChangeProblem::InUse(users))
        }
    }

    fn set_enabled(&mut self, id: &InstanceId, enabled: bool) -> Result {
        self.instance(id)?.1.enabled = enabled;
        if !enabled {
            self.check_unused(id)
                .map_err(|problem| rejected(id, "enabled", problem))?;
        }
        Ok(())
    }

    /// The folder is created later, once the whole document is known to be valid.
    fn create_instance(
        &mut self,
        driver: &str,
        display_name: String,
        accent_color: Option<String>,
    ) -> Result {
        let drivers = self.host.drivers();
        if drivers.get(driver).is_none() {
            return Err(MutationError::NotFound(MissingItem::Driver));
        }
        let version = self.context.cli_version.as_deref();
        if let AccountDecision::Blocked(block) = drivers.account_decision(driver, version) {
            return Err(MutationError::AccountBlocked(block));
        }
        let bits = (self.account_ids)().ok_or(MutationError::RandomUnavailable)?;
        let id = InstanceId::new(format!("{driver}_{bits:016x}"));
        let id = id.expect("registration leaves room for this");
        if self.settings.instances.contains_key(&id) {
            return Err(MutationError::AccountFolder(FolderProblem::Exists));
        }
        let folder = own_folder(self.host, &id);
        // Launches would refuse it at once, so nothing is saved. Nor is a folder that would
        // create a shared login folder on its way.
        if let Some(profile) = drivers.profile(driver) {
            let home = self.context.home.as_deref();
            let paths = accounts::shared_login_paths(profile.as_ref(), home);
            accounts::shared_login(paths.as_deref()).map_err(MutationError::AccountFolder)?;
            let paths = paths.unwrap_or_default();
            if accounts::inside_shared_login(Path::new(&folder), &paths) {
                return Err(MutationError::AccountFolder(FolderProblem::SharedLogin));
            }
        }
        let mut instance = AgentInstanceConfig::new(driver);
        instance.display_name = Some(trim(display_name));
        instance.accent_color = accent_color.map(trim);
        instance.config_dir = Some(folder);
        self.settings.instances.insert(id.clone(), instance);
        self.created_instance = Some(id);
        Ok(())
    }

    /// An account can be removed even if its driver is unknown. Otherwise, it would always
    /// count towards the limit, and nobody could delete its secrets.
    fn remove_instance(&mut self, id: &InstanceId) -> Result {
        let instance = self.settings.instances.get(id);
        let instance = instance.ok_or(MutationError::NotFound(MissingItem::Instance))?;
        if id.as_str() == instance.driver_id {
            // If it's unavailable, it can't be reset either, so that comes first.
            self.instance(id)?;
            return Err(whole(id, ChangeProblem::BuiltIn));
        }
        self.check_unused(id)
            .map_err(|problem| whole(id, problem))?;
        // Only roles that the host doesn't have can still use it. Nobody can see those, and
        // the document isn't valid if one of them uses a missing instance.
        self.settings.roles.retain(|_, used| used != id);
        let removed = self.settings.instances.remove(id);
        let used = removed.and_then(|instance| instance.config_dir);
        // If it was moved, its own folder can still have an earlier login.
        let own = own_folder(self.host, id);
        let own_path = Path::new(&own);
        let is_used = accounts::is_shared(own_path, used.as_deref().map(Path::new));
        let moved = !is_used && own_path.symlink_metadata().is_ok();
        self.kept_folders = used.into_iter().chain(moved.then_some(own)).collect();
        Ok(())
    }

    fn reset_instance(&mut self, id: &InstanceId) -> Result {
        let (driver, instance) = self.instance(id)?;
        if id.as_str() != driver.id {
            return Err(whole(id, ChangeProblem::ExtraAccount));
        }
        let moves = instance.config_dir.is_some();
        *instance = AgentInstanceConfig::new(&driver.id);
        // Otherwise, its folder stays the same, even if another instance now uses it too.
        if moves {
            self.check_not_shared(id)?;
        }
        Ok(())
    }

    // Config folders

    /// A reset doesn't need the folder to exist, because launches check that.
    fn set_config_dir(&mut self, id: &InstanceId, value: Option<String>) -> Result {
        let field = "config_dir";
        let (driver, _) = self.instance(id)?;
        let folder = match value {
            Some(text) => {
                check_value(&text).map_err(|problem| invalid(id, field, problem))?;
                let folder = accounts::check_chosen(&text, self.context.home.as_deref());
                Some(folder.map_err(|problem| rejected(id, field, problem))?)
            }
            None if id.as_str() == driver.id => None,
            None => Some(own_folder(self.host, id)),
        };
        let drivers = self.host.drivers();
        let (_, instance) = self.instance(id)?;
        instance.config_dir = folder;
        let checked = instance.check_config_dir(drivers);
        checked.map_err(|problem| rejected(id, field, problem))?;
        self.check_not_shared(id)
    }

    /// Compares the real folders of the driver's instances, even ones that are off. The
    /// whole document's check compares only the text that's saved, and not the defaults.
    fn check_not_shared(&self, id: &InstanceId) -> Result {
        let instances = &self.settings.instances;
        let defaults = &self.context.default_config_dirs;
        let folder = |instance: &'_ AgentInstanceConfig| {
            let chosen = instance.config_dir.as_deref().map(Path::new);
            let default = || defaults.get(&instance.driver_id).map(|path| path.as_path());
            chosen.or_else(default).map(Path::to_owned)
        };
        let driver = &instances[id].driver_id;
        let others = instances
            .iter()
            .filter(|(other, instance)| *other != id && instance.driver_id == *driver);
        let others: Vec<_> = others.filter_map(|(_, other)| folder(other)).collect();
        let others = others.iter().map(|other| other.as_path());
        if folder(&instances[id]).is_some_and(|folder| accounts::is_shared(&folder, others)) {
            return Err(rejected(id, "config_dir", FolderProblem::Shared));
        }
        Ok(())
    }

    // Models

    /// **If it isn't known which efforts the model supports, any that a launch can use is
    /// allowed.** Otherwise, agents that don't say could never have one.
    fn set_model_choice(&mut self, id: &InstanceId, choice: Option<ModelChoice>) -> Result {
        let field = "model_choice";
        let context = self.context;
        let (driver, instance) = self.instance(id)?;
        let choice = choice.map(|it| ModelChoice {
            model: trim(it.model),
            effort: it.effort.map(trim),
        });
        if let Some(ModelChoice { model, effort }) = &choice {
            check_model_choice(driver, id, field)?;
            let known = context.model_efforts.get(model);
            let is_supported = |effort: &String| {
                driver.offers_effort(effort) && known.is_none_or(|it| it.contains(effort))
            };
            if !effort.as_ref().is_none_or(is_supported) {
                return Err(rejected(id, field, ChangeProblem::UnsupportedEffort));
            }
            check_model_name(id, field, model)?;
        }
        instance.model_choice = choice;
        Ok(())
    }

    // Values

    fn set_variable(
        &mut self,
        id: &InstanceId,
        name: String,
        new_name: Option<String>,
        secret: bool,
        value: ValueChange,
    ) -> Result {
        let store = &self.host.config().secret_backend;
        let field = "environment";
        let drivers = self.host.drivers();
        let (_, instance) = self.instance(id)?;
        let found = find_variable(&instance.environment, &name);
        let missing = MutationError::NotFound(MissingItem::Variable);
        if found.is_none() && new_name.is_some() {
            return Err(missing);
        }
        let old = found.map(|found| instance.environment[found].value.clone());
        if old.is_none() && matches!(value, ValueChange::Keep {}) {
            return Err(missing);
        }

        // Even if only the value changes. The old name doesn't matter after a rename.
        let name = new_name.unwrap_or(name);
        if !is_variable(&name) {
            return Err(invalid(id, field, SettingsProblem::InvalidName));
        }
        // Its error isn't used, because it repeats the name.
        if check_name(&name).is_err() {
            return Err(rejected(id, field, ChangeProblem::ShellVariable));
        }
        let checked = instance.check_variable(id, &name, drivers);
        checked.map_err(|problem| rejected(id, field, problem))?;

        let check =
            |value: &Value| check_text_json(value).map_err(|problem| invalid(id, field, problem));
        let blank = || invalid(id, field, SettingsProblem::Blank);
        let (value, write) = new_value(old, value, secret, store, check, blank)?;
        let value = value.ok_or_else(|| rejected(id, field, ChangeProblem::SecretNeedsValue))?;
        let entry = NamedValue::new(name, value);
        match found {
            Some(found) => instance.environment[found] = entry,
            None => instance.environment.push(entry),
        }
        self.writes.extend(write);
        Ok(())
    }

    fn set_field(&mut self, id: &InstanceId, key: String, value: ValueChange) -> Result {
        let store = &self.host.config().secret_backend;
        let name = "driver_fields";
        let drivers = self.host.drivers();
        let (driver, instance) = self.instance(id)?;
        let missing = MutationError::NotFound(MissingItem::Field);
        let Some(field) = driver.fields.iter().find(|field| field.key == key) else {
            return Err(missing);
        };
        let old = instance.driver_fields.get(&key).cloned();
        if old.is_none() && matches!(value, ValueChange::Keep {}) {
            return Err(missing);
        }
        let check = |value: &Value| {
            check_json(value).map_err(|problem| invalid(id, name, problem))?;
            // `check_field` can't see a secret's value later.
            if field.secret && !field.accepts(value) {
                return Err(rejected(id, name, DriverProblem::NotAccepted));
            }
            Ok(())
        };
        let blank = || invalid(id, name, SettingsProblem::Blank);
        let (value, write) = new_value(old, value, field.secret, store, check, blank)?;
        let value = value.ok_or_else(|| rejected(id, name, ChangeProblem::SecretNeedsValue))?;
        instance.driver_fields.insert(key.clone(), value);
        let profile = drivers.profile(&driver.id).expect("registered driver");
        let checked = match instance.check_field(&key, drivers) {
            Err(problem) => Err(rejected(id, name, problem)),
            // As an extra-argument edit checks its words against the saved fields.
            Ok(()) => crate::resolve::check_field_edit(driver, profile.as_ref(), instance, &key)
                .map_err(|problem| rejected(id, name, problem)),
        };
        self.writes.extend(write);
        checked
    }
}

/// Finds a variable by its name. Only Windows ignores case.
fn find_variable(variables: &[NamedValue], name: &str) -> Option<usize> {
    let key = variable_key(name);
    let mut variables = variables.iter();
    variables.position(|variable| variable_key(&variable.name) == key)
}

/// Sensitive material held only during preparation and the backend write.
pub(crate) struct SecretWrite {
    pub reference: SecretRef,
    pub value: SecretValue,
}

/// Prepare the reference in memory so the whole document can be checked before I/O.
/// `blank` is the error for an empty secret.
pub(super) fn new_value(
    old: Option<StoredValue>,
    change: ValueChange,
    secret: bool,
    store: &SecretBackendConfig,
    check: impl Fn(&Value) -> Result,
    blank: impl FnOnce() -> MutationError,
) -> Result<(Option<StoredValue>, Option<SecretWrite>)> {
    let value = match (change, old) {
        (ValueChange::Set { value }, _)
        | (ValueChange::Keep {}, Some(StoredValue::Plain { value })) => value,
        (ValueChange::Keep {}, kept) => return Ok((kept.filter(|_| secret), None)),
    };
    check(&value)?;
    if !secret {
        return Ok((Some(StoredValue::Plain { value }), None));
    }
    let Value::String(text) = value else {
        return Err(MutationError::InvalidRequest);
    };
    // A launch can't tell an empty secret from a missing one, so it would never work.
    // Before a new ID, so that the old secret is kept.
    if text.is_empty() {
        return Err(blank());
    }
    let reference = crate::secrets::new_reference(store)?;
    let stored = StoredValue::Secret {
        reference: reference.clone(),
    };
    Ok((
        Some(stored),
        Some(SecretWrite {
            reference,
            value: SecretValue::new(text),
        }),
    ))
}

/// Models are only for agents that can use one in at least one kind of launch.
fn check_model_choice(driver: &DriverDescriptor, id: &InstanceId, field: &'static str) -> Result {
    if driver.offers_model() {
        Ok(())
    } else {
        Err(rejected(id, field, ChangeProblem::NoModelChoice))
    }
}

/// A saved model must be one that launches can pass. Otherwise, choosing it would stop every
/// launch and check of its instance. The document's own rules come first.
fn check_model_name(id: &InstanceId, field: &'static str, model: &str) -> Result {
    check_text(model).map_err(|problem| invalid(id, field, problem))?;
    if crate::resolve::is_launchable_model(model) {
        Ok(())
    } else {
        Err(rejected(id, field, ChangeProblem::UnsupportedModel))
    }
}
