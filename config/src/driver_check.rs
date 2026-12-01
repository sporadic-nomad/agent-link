//! A driver's own rules for saved settings, such as which values its fields accept.
//!
//! **Loads never use them, so they can't lock settings.** A release can change these rules,
//! and their lists can grow. Use them for changes, which are refused only for the setting
//! being changed, so that problems can be fixed one at a time. Also use them for launches,
//! which stop only for the affected instance or role.

use std::fmt;

use crate::check::{is_variable, variable_key};
use crate::driver::{DriverRegistry, Transport};
use crate::field::FieldDescriptor;
use crate::id::InstanceId;
use crate::instance::{AgentInstanceConfig, StoredValue};

/// A driver's rule that a saved setting breaks. It never holds a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum DriverProblem {
    /// The app sets or removes this variable itself, one of the agent's fields sets or
    /// reserves it, or the profile refuses it.
    #[error("the app manages this variable")]
    ManagedVariable,
    /// A config folder was chosen, but the agent has no way to use it.
    #[error("this agent's config folder can't be chosen")]
    NoConfigDir,
    /// The field can't have this value.
    #[error("this field can't have this value")]
    NotAccepted,
    /// The field is a secret, but its value was saved as a plain one. **Never show or use
    /// the value.** It can be replaced, cleared or moved to the secret store.
    #[error("this field must be a secret")]
    PlainSecret,
    /// The field isn't a secret, but its value is one.
    #[error("this field can't be a secret")]
    NotSecret,
    /// The agent can't run app sessions, so roles can't use it.
    #[error("this agent can't run app sessions")]
    NoAppSessions,
}

/// The saved setting that has a [`DriverProblem`]. It never holds a value.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DriverSetting {
    /// The instance's config folder.
    ConfigDir,
    /// The variable with this name.
    Variable(String),
    /// The driver's own field with this key.
    Field(String),
}

impl fmt::Display for DriverSetting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ConfigDir => f.write_str("the config folder"),
            Self::Variable(name) => write!(f, "the {name} variable"),
            Self::Field(key) => write!(f, "the {key} field"),
        }
    }
}

/// Nothing is known about an unknown driver's rules, so its settings always pass. Its
/// instance is [unavailable](AgentInstanceConfig::driver), so don't change or launch it
/// anyway. `id` is always this instance's ID.
impl AgentInstanceConfig {
    /// Every problem with this instance's saved settings: its config folder, then its
    /// variables and fields, each in order. **If there are any, it can't launch.** The same
    /// checks exist for single settings, for when only one changes.
    ///
    /// Variables with invalid names are left out, because [`check`](crate::AgentSettings::check)
    /// refuses them, and the name could hold a pasted value. Roles also need
    /// [`check_app_sessions`](Self::check_app_sessions), which terminals don't.
    pub fn driver_problems(
        &self,
        id: &InstanceId,
        drivers: &DriverRegistry,
    ) -> Vec<(DriverSetting, DriverProblem)> {
        let names = self.environment.iter().map(|entry| &entry.name);
        let variables = names.filter(|name| is_variable(name)).map(|name| {
            let result = self.check_variable(id, name, drivers);
            (DriverSetting::Variable(name.clone()), result)
        });
        let fields = self.driver_fields.keys().map(|key| {
            let result = self.check_field(key, drivers);
            (DriverSetting::Field(key.clone()), result)
        });
        let config_dir = (DriverSetting::ConfigDir, self.check_config_dir(drivers));
        std::iter::once(config_dir)
            .chain(variables)
            .chain(fields)
            .filter_map(|(setting, result)| Some((setting, result.err()?)))
            .collect()
    }

    /// Checks the name of one variable. It's a
    /// [`ManagedVariable`](DriverProblem::ManagedVariable) if:
    ///
    /// - the profile refuses it
    ///   ([`check_user_env`](agent_link::agent::AgentProfile::check_user_env)), or it's the
    ///   driver's config folder variable
    /// - one of the driver's fields sets or reserves it, because each setting has one place
    /// - it can move an extra account's login
    ///   ([`login_storage_env`](agent_link::agent::AgentProfile::login_storage_env)),
    ///   including by changing `HOME`, `USERPROFILE`, `APPDATA` or `LOCALAPPDATA`
    ///
    /// This doesn't check if the name is valid, or if a shell can keep it.
    pub fn check_variable(
        &self,
        id: &InstanceId,
        name: &str,
        drivers: &DriverRegistry,
    ) -> Result<(), DriverProblem> {
        let profile = drivers.profile(&self.driver_id);
        let Some((driver, profile)) = self.driver(drivers).zip(profile) else {
            return Ok(());
        };
        let is_account = id.as_str() != self.driver_id;
        let login_storage = is_account.then(|| profile.login_storage_env());
        let fields = driver.fields.iter().flat_map(FieldDescriptor::env_names);
        let mut managed = fields
            .chain(driver.config_dir_env.as_deref())
            .chain(login_storage.into_iter().flatten().copied())
            .chain(
                is_account
                    .then_some(crate::field::HOME_ENV)
                    .into_iter()
                    .flatten()
                    .copied(),
            );
        let key = variable_key(name);
        if managed.any(|managed| variable_key(managed) == key)
            || profile.check_user_env(name).is_err()
        {
            return Err(DriverProblem::ManagedVariable);
        }
        Ok(())
    }

    /// Checks the saved value of one of the driver's fields. A field that isn't saved, or
    /// that this version doesn't know, has no problems. **To change a field, the driver must
    /// have it**, so check that too.
    pub fn check_field(&self, key: &str, drivers: &DriverRegistry) -> Result<(), DriverProblem> {
        let mut fields = self.driver(drivers).into_iter().flat_map(|it| &it.fields);
        let field = fields.find(|field| field.key == key);
        let Some((field, value)) = field.zip(self.driver_fields.get(key)) else {
            return Ok(());
        };
        match value {
            StoredValue::Secret { .. } if !field.secret => Err(DriverProblem::NotSecret),
            StoredValue::Plain { .. } if field.secret => Err(DriverProblem::PlainSecret),
            StoredValue::Plain { value } if !field.accepts(value) => {
                Err(DriverProblem::NotAccepted)
            }
            StoredValue::Plain { .. } | StoredValue::Secret { .. } => Ok(()),
        }
    }

    /// Checks that the driver can use the chosen config folder, if there is one. Otherwise,
    /// the agent would use its main folder instead.
    pub fn check_config_dir(&self, drivers: &DriverRegistry) -> Result<(), DriverProblem> {
        match self.driver(drivers) {
            Some(driver) if self.config_dir.is_some() && driver.config_dir_env.is_none() => {
                Err(DriverProblem::NoConfigDir)
            }
            _ => Ok(()),
        }
    }

    /// Checks that this instance can run app sessions. Use this when it's assigned to a
    /// role, and before each app session.
    pub fn check_app_sessions(&self, drivers: &DriverRegistry) -> Result<(), DriverProblem> {
        match self.driver(drivers) {
            Some(driver) if driver.transport(Transport::AppSession).is_none() => {
                Err(DriverProblem::NoAppSessions)
            }
            _ => Ok(()),
        }
    }
}
