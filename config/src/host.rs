//! What the application supplies at startup: its roles, where extra accounts go, and where
//! secrets are kept. None of it is saved with the settings.

use std::collections::BTreeSet;
use std::fmt;
use std::path::PathBuf;

use crate::driver::{DriverRegistry, Transport};
use crate::id::{InstanceId, RoleId};

/// Which instance a role uses until the operator assigns one.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RoleDefault {
    /// The same one as another role, even after that role is assigned.
    FollowRole(RoleId),
    /// A driver's built-in instance.
    Instance(InstanceId),
}

/// A job that the host gives to an agent in app sessions.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RoleDescriptor {
    /// Its ID in saved settings, which must never change.
    pub id: RoleId,
    /// Its name for people.
    pub label: String,
    /// A short explanation, which can be empty.
    pub description: String,
    /// What it uses until it's assigned.
    pub default: RoleDefault,
}

impl RoleDescriptor {
    /// A role without a description.
    pub fn new(id: RoleId, label: impl Into<String>, default: RoleDefault) -> Self {
        Self {
            id,
            label: label.into(),
            description: String::new(),
            default,
        }
    }

    /// Sets [`description`](Self::description).
    #[must_use]
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }
}

/// Where secrets are kept. The host chooses one store, and no other is ever used instead.
///
/// `Debug` shows only which kind it is.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SecretBackendConfig {
    /// The operating system's keychain.
    OsKeychain {
        /// The service name for this host's entries. It can't be blank or have control
        /// characters.
        service: String,
    },
    /// Unencrypted files that only this user can read.
    PlaintextFile {
        /// Their folder, as an absolute path without NUL characters.
        folder: PathBuf,
    },
}

impl SecretBackendConfig {
    fn is_valid(&self) -> bool {
        match self {
            Self::OsKeychain { service } => {
                !service.trim().is_empty() && !service.chars().any(char::is_control)
            }
            Self::PlaintextFile { folder } => {
                folder.is_absolute() && !folder.as_os_str().as_encoded_bytes().contains(&0)
            }
        }
    }
}

impl fmt::Debug for SecretBackendConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::OsKeychain { .. } => "OsKeychain",
            Self::PlaintextFile { .. } => "PlaintextFile",
        })
    }
}

/// The application's choices. [`Host::new`] checks them.
///
/// `Debug` hides the paths and the service name.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct HostConfig {
    /// The roles, in the order to show them.
    pub roles: Vec<RoleDescriptor>,
    /// The folder for extra accounts' own folders, as an absolute path in UTF-8 without NUL
    /// characters. Account paths are saved as exact text. A relative one would depend on
    /// where the app was started, so an account could lose its login.
    pub accounts_root: PathBuf,
    /// Where secrets are kept.
    pub secret_backend: SecretBackendConfig,
}

impl HostConfig {
    /// A host with these choices.
    pub fn new(
        roles: Vec<RoleDescriptor>,
        accounts_root: PathBuf,
        secret_backend: SecretBackendConfig,
    ) -> Self {
        Self {
            roles,
            accounts_root,
            secret_backend,
        }
    }

    fn role(&self, id: &RoleId) -> Option<&RoleDescriptor> {
        self.roles.iter().find(|role| role.id == *id)
    }
}

impl fmt::Debug for HostConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostConfig")
            .field("roles", &self.roles)
            .field("secret_backend", &self.secret_backend)
            .finish_non_exhaustive()
    }
}

/// A checked host and its drivers. They can't change afterwards.
#[derive(Clone, Debug)]
pub struct Host {
    config: HostConfig,
    drivers: DriverRegistry,
}

impl Host {
    /// Checks `config` against `drivers`. Register the host's own drivers first. This
    /// reads and creates no files.
    pub fn new(config: HostConfig, drivers: DriverRegistry) -> Result<Self, HostError> {
        let root = &config.accounts_root;
        let is_text = root.to_str().is_some_and(|text| !text.contains('\0'));
        if !root.is_absolute() || !is_text {
            return Err(HostError::AccountsRoot);
        }
        if !config.secret_backend.is_valid() {
            return Err(HostError::SecretBackend);
        }
        let mut ids = BTreeSet::new();
        for role in &config.roles {
            if !ids.insert(&role.id) {
                return Err(HostError::DuplicateRole(role.id.clone()));
            }
            if role.label.trim().is_empty() {
                return Err(HostError::BlankLabel(role.id.clone()));
            }
        }
        for role in &config.roles {
            check_default(&config, &drivers, role)?;
        }
        for role in &config.roles {
            check_ends(&config, role)?;
        }
        Ok(Self { config, drivers })
    }

    /// The application's choices.
    pub fn config(&self) -> &HostConfig {
        &self.config
    }

    /// Every agent the host offers.
    pub fn drivers(&self) -> &DriverRegistry {
        &self.drivers
    }

    /// The role with this ID.
    pub fn role(&self, id: &RoleId) -> Option<&RoleDescriptor> {
        self.config.role(id)
    }
}

/// Checks that a role's default exists. One that names an instance must run app sessions,
/// so roles that follow it can too.
fn check_default(
    config: &HostConfig,
    drivers: &DriverRegistry,
    role: &RoleDescriptor,
) -> Result<(), HostError> {
    let role_id = role.id.clone();
    match &role.default {
        RoleDefault::FollowRole(follows) if config.role(follows).is_none() => {
            Err(HostError::MissingRole {
                role: role_id,
                follows: follows.clone(),
            })
        }
        RoleDefault::FollowRole(_) => Ok(()),
        RoleDefault::Instance(instance) => match drivers.get(instance.as_str()) {
            None => Err(HostError::MissingInstance {
                role: role_id,
                instance: instance.clone(),
            }),
            Some(driver) if driver.transport(Transport::AppSession).is_none() => {
                Err(HostError::NoAppSessions {
                    role: role_id,
                    instance: instance.clone(),
                })
            }
            Some(_) => Ok(()),
        },
    }
}

/// Checks that following the defaults from `role` reaches an instance. Without a loop, that
/// takes fewer steps than there are roles.
fn check_ends(config: &HostConfig, role: &RoleDescriptor) -> Result<(), HostError> {
    let mut current = Some(role);
    for _ in &config.roles {
        match current.map(|role| &role.default) {
            Some(RoleDefault::FollowRole(follows)) => current = config.role(follows),
            Some(RoleDefault::Instance(_)) | None => return Ok(()),
        }
    }
    Err(HostError::RoleLoop(role.id.clone()))
}

/// Why a host can't start. It never holds a path, a label or the service name.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum HostError {
    /// Two roles have this ID.
    #[error("there is more than one {0} role")]
    DuplicateRole(RoleId),
    /// A role's label is blank.
    #[error("the {0} role's label is blank")]
    BlankLabel(RoleId),
    /// A role follows one that doesn't exist.
    #[error("the {role} role follows {follows}, which doesn't exist")]
    MissingRole {
        /// The role with this default.
        role: RoleId,
        /// The missing role.
        follows: RoleId,
    },
    /// A role's default isn't the built-in instance of any driver.
    #[error("the {role} role's default, {instance}, isn't a built-in instance")]
    MissingInstance {
        /// The role with this default.
        role: RoleId,
        /// The missing instance.
        instance: InstanceId,
    },
    /// Following the defaults from this role never reaches an instance.
    #[error("following the {0} role's default leads to a loop")]
    RoleLoop(RoleId),
    /// A role's default can't run app sessions.
    #[error("the {role} role's default, {instance}, can't run app sessions")]
    NoAppSessions {
        /// The role with this default.
        role: RoleId,
        /// The instance.
        instance: InstanceId,
    },
    /// The accounts folder isn't an absolute path in UTF-8, or contains NUL.
    #[error("the accounts folder must be an absolute path in UTF-8, without NUL")]
    AccountsRoot,
    /// The keychain service name isn't valid, or the secrets folder isn't an absolute path
    /// without NUL.
    #[error(
        "the secret store needs a valid service name, or a folder with an absolute path \
         without NUL"
    )]
    SecretBackend,
}
