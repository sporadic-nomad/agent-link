//! Rules from a driver's current lists, for changes and launches. **Never use them when
//! settings load.** The lists can grow, and then a name that was saved earlier would lock
//! settings.

use crate::check::{SettingsProblem, variable_key};
use crate::driver::DriverRegistry;
use crate::field::FieldDescriptor;
use crate::id::InstanceId;
use crate::instance::AgentInstanceConfig;

impl AgentInstanceConfig {
    /// Checks the name of one variable against the driver. Use this when a variable is added
    /// or changed, and for every variable before a launch. `id` is this instance's ID.
    ///
    /// A variable is [`ManagedVariable`](SettingsProblem::ManagedVariable) if:
    ///
    /// - the profile refuses it
    ///   ([`check_user_env`](agent_link::agent::AgentProfile::check_user_env)), or it's the
    ///   driver's config folder variable
    /// - one of the driver's fields sets or reserves it, because each setting has one place
    /// - it can move an extra account's login
    ///   ([`login_storage_env`](agent_link::agent::AgentProfile::login_storage_env))
    ///
    /// This doesn't check if the name is valid, or if a shell can keep it. Nothing is known
    /// about an unknown driver's variables, so they all pass. Its instance is unavailable,
    /// so don't change or launch it anyway.
    pub fn check_variable(
        &self,
        id: &InstanceId,
        name: &str,
        drivers: &DriverRegistry,
    ) -> Result<(), SettingsProblem> {
        let profile = drivers.profile(&self.driver_id);
        let Some((driver, profile)) = self.driver(drivers).zip(profile) else {
            return Ok(());
        };
        let is_account = id.as_str() != self.driver_id;
        let login_storage = is_account.then(|| profile.login_storage_env());
        let fields = driver.fields.iter().flat_map(FieldDescriptor::env_names);
        let mut managed = fields
            .chain(driver.config_dir_env.as_deref())
            .chain(login_storage.into_iter().flatten().copied());
        let key = variable_key(name);
        if managed.any(|managed| variable_key(managed) == key)
            || profile.check_user_env(name).is_err()
        {
            return Err(SettingsProblem::ManagedVariable);
        }
        Ok(())
    }

    /// Checks that the driver can use the chosen config folder, if there is one. Use this
    /// when the folder changes, and before each launch. Otherwise, the agent would use its
    /// main folder instead. Nothing is known about an unknown driver, so it passes.
    pub fn check_config_dir(&self, drivers: &DriverRegistry) -> Result<(), SettingsProblem> {
        match self.driver(drivers) {
            Some(driver) if self.config_dir.is_some() && driver.config_dir_env.is_none() => {
                Err(SettingsProblem::NoConfigDir)
            }
            _ => Ok(()),
        }
    }
}
