//! Fills in a snapshot. It's pure: it reads no files, secrets or environment.
//!
//! **All text comes from the settings' own fields, registered drivers, or fixed messages.**
//! Never use a check's raw text. The matches on this crate's types have no wildcard, so a
//! new variant needs a decision here.

use std::collections::{BTreeMap, BTreeSet};

use agent_link::probe::{ModelProbeError, ModelSource, SignInMethod};
use agent_link::program::ProgramError;

use super::types::*;
use super::{ObservedInstance, ObservedSettings};
use crate::accounts::{AccountBlock, AccountDecision, FolderProblem, is_version};
use crate::driver::{DriverDescriptor, SignInSupport, Transport};
use crate::driver_check::{DriverProblem, DriverSetting};
use crate::field::{FieldControl, FieldDescriptor, FieldTarget, TextFormat};
use crate::host::{Host, RoleDefault, RoleDescriptor};
use crate::id::{InstanceId, McpServerId};
use crate::instance::{AgentInstanceConfig, NamedValue, SecretBackendKind, StoredValue};
use crate::resolve::{
    ChipRemoval, LaunchOverrides, LaunchPreview, LaunchStatus, LaunchTarget, ResolveError,
    active_field, resolve,
};
use crate::secrets::SecretError;
use crate::settings::{AgentSettings, McpServerConfig, McpTransport};
use crate::status::{CheckEvidence, CheckFailure, CheckedStatus, ProgramState};
use crate::store::{LoadedSettings, LockReason};

pub(super) fn snapshot(
    host: &Host,
    observed: ObservedSettings,
    version: SnapshotVersion,
) -> AgentSettingsSnapshot {
    let ObservedSettings {
        loaded,
        secret_store_available,
        instances: checks,
    } = observed;
    let (revision, settings) = match loaded {
        LoadedSettings::Ready {
            revision, settings, ..
        } => (revision, settings),
        LoadedSettings::Locked(locked) => {
            return AgentSettingsSnapshot::Locked(LockedSnapshot {
                version,
                revision: locked.revision,
                lock: match locked.reason {
                    LockReason::InvalidJson => SnapshotLock::InvalidJson,
                    LockReason::Invalid => SnapshotLock::Invalid,
                    LockReason::NewerSchema => SnapshotLock::NewerSchema,
                },
            });
        }
    };
    let unchecked = ObservedInstance::default();
    let rows = Rows {
        host,
        enabled: all_enabled(&settings),
    };
    let instances: Vec<_> = settings
        .instances
        .iter()
        .map(|(id, it)| rows.instance(id, it, checks.get(id).unwrap_or(&unchecked)))
        .collect();
    let drivers = host.drivers().descriptors();
    let roles = host.config().roles.iter();
    AgentSettingsSnapshot::Ready(Box::new(ReadySnapshot {
        version,
        revision,
        lock: (),
        roles: roles.map(|it| role(host, &settings, it)).collect(),
        drivers: drivers
            .map(|it| driver(host, &settings, &checks, it))
            .collect(),
        checking: instances.iter().any(|it| it.checking || it.models.checking),
        instances,
        mcp_servers: McpServersSnapshot {
            available: true,
            servers: settings.mcp_servers.iter().map(mcp_server).collect(),
        },
        secret_backend: SecretBackendSnapshot {
            kind: host.config().secret_backend.kind(),
            available: secret_store_available,
        },
    }))
}

/// Only for previews, so that a disabled instance has one too. **Never launch these.**
fn all_enabled(settings: &AgentSettings) -> AgentSettings {
    let mut settings = settings.clone();
    for instance in settings.instances.values_mut() {
        instance.enabled = true;
    }
    settings
}

// Roles and drivers

fn role(host: &Host, settings: &AgentSettings, role: &RoleDescriptor) -> RoleSnapshot {
    let default = match &role.default {
        RoleDefault::Instance(id) => id.clone(),
        RoleDefault::FollowRole(follows) => {
            let followed = settings.instance_for(follows, host);
            followed.expect("`Host::new` checks followed roles").clone()
        }
    };
    let assigned = settings.roles.get(&role.id).cloned();
    let used = assigned.clone().unwrap_or_else(|| default.clone());
    let instance = settings.instances.get(&used);
    let driver = instance.and_then(|it| it.driver(host.drivers()));
    // `check_app_sessions` allows an unknown driver, so it isn't enough here.
    let can_run = driver.is_some_and(|it| it.transport(Transport::AppSession).is_some());
    let problem = match instance {
        None => Some(RoleProblem::MissingInstance),
        Some(_) if driver.is_none() => Some(RoleProblem::Unavailable),
        Some(it) if !it.enabled => Some(RoleProblem::Disabled),
        Some(_) if !can_run => Some(RoleProblem::NoAppSessions),
        Some(_) => None,
    };
    RoleSnapshot {
        id: role.id.clone(),
        label: role.label.clone(),
        description: role.description.clone(),
        default: match &role.default {
            RoleDefault::FollowRole(role_id) => RoleDefaultSnapshot::FollowRole {
                role_id: role_id.clone(),
            },
            RoleDefault::Instance(instance_id) => RoleDefaultSnapshot::Instance {
                instance_id: instance_id.clone(),
            },
        },
        assigned_instance_id: assigned,
        default_instance_id: default,
        instance_id: used,
        can_run_app_sessions: can_run,
        problem,
    }
}

fn driver(
    host: &Host,
    settings: &AgentSettings,
    checks: &BTreeMap<InstanceId, ObservedInstance>,
    driver: &DriverDescriptor,
) -> DriverSnapshot {
    let transports = driver.transports.iter().map(|(&transport, support)| {
        let support = TransportSnapshot {
            model: support.model,
            efforts: support.efforts.clone(),
            extra_args: support.extra_args,
            mcp: support.mcp,
        };
        (transport_kind(transport), support)
    });
    DriverSnapshot {
        id: driver.id.clone(),
        display_name: driver.display_name.clone(),
        homepage: driver.homepage.clone(),
        launchers: driver.launchers.clone(),
        config_dir_env: driver.config_dir_env.clone(),
        transports: transports.collect(),
        sign_in: match driver.sign_in {
            SignInSupport::None => SignInKind::None,
            SignInSupport::Command => SignInKind::Command,
            SignInSupport::NeedsProvider => SignInKind::NeedsProvider,
        },
        new_accounts: new_accounts(host, settings, checks, driver),
        untested: driver.untested,
        fields: driver.fields.iter().map(field).collect(),
    }
}

/// A new account uses the driver's default program. The built-in instance's check is only
/// about that one if none of its settings could choose another, such as with `PATH`.
fn new_accounts(
    host: &Host,
    settings: &AgentSettings,
    checks: &BTreeMap<InstanceId, ObservedInstance>,
    driver: &DriverDescriptor,
) -> AccountSnapshot {
    let mut instances = settings.instances.iter();
    let found = instances
        .find(|(id, _)| id.as_str() == driver.id)
        .filter(|(_, it)| finds_default_program(driver, it))
        .and_then(|(id, _)| checks.get(id)?.status.as_ref())
        .and_then(|status| status.result.as_ref().ok());
    let version = found.and_then(cli_version);
    match host.drivers().account_decision(&driver.id, version) {
        // That program hasn't been checked, so it's checked when an account is created.
        // After a check without a version, even if it's missing, nothing allows one.
        AccountDecision::Blocked(AccountBlock::UnreadableVersion) if found.is_none() => {
            AccountSnapshot::Unknown {}
        }
        decision => account_decision(decision),
    }
}

/// Whether none of the instance's own settings reach the program lookup. Its program,
/// variables, config folder and variable fields all do, and the login shell's startup
/// files can then choose another `PATH`. Argument fields don't.
fn finds_default_program(driver: &DriverDescriptor, instance: &AgentInstanceConfig) -> bool {
    let mut variables = driver.fields.iter().filter(|field| {
        matches!(field.target, FieldTarget::Environment { .. })
            && active_field(instance, &field.key).is_some()
    });
    instance.program.is_none()
        && instance.environment.is_empty()
        && instance.config_dir.is_none()
        && variables.next().is_none()
}

fn transport_kind(transport: Transport) -> TransportKind {
    match transport {
        Transport::AppSession => TransportKind::AppSession,
        Transport::Terminal => TransportKind::Terminal,
    }
}

fn field(field: &FieldDescriptor) -> FieldSnapshot {
    let control = match &field.control {
        FieldControl::Text {
            format,
            placeholder,
        } => FieldControlSnapshot::Text {
            format: match *format {
                TextFormat::Any => TextFormatSnapshot::Any {},
                TextFormat::Integer { min, max } => TextFormatSnapshot::Integer { min, max },
            },
            placeholder: placeholder.clone(),
        },
        FieldControl::Password => FieldControlSnapshot::Password {},
        FieldControl::Select { options } => {
            let options = options.iter().map(|option| SelectOptionSnapshot {
                value: option.value.clone(),
                label: option.label.clone(),
            });
            FieldControlSnapshot::Select {
                options: options.collect(),
            }
        }
        FieldControl::Switch => FieldControlSnapshot::Switch {},
    };
    let target = match field.target.clone() {
        FieldTarget::Argument { option } => FieldTargetSnapshot::Argument { option },
        FieldTarget::Environment { name } => FieldTargetSnapshot::Environment { name },
    };
    let visible_when = field.visible_when.as_ref().map(|rule| VisibilitySnapshot {
        field: rule.field.clone(),
        values: rule.values.clone(),
    });
    let transports = field.transports.iter().copied().map(transport_kind);
    FieldSnapshot {
        key: field.key.clone(),
        label: field.label.clone(),
        description: field.description.clone(),
        control,
        target,
        default: field.default.clone(),
        visible_when,
        secret: field.secret,
        routing: field.routing,
        reserved_env: field.reserved_env.clone(),
        transports: transports.collect(),
    }
}

// Values

/// **The only way for a saved value to get into a snapshot.** For a driver's field, use
/// [`driver_fields`] instead, because a secret one can be saved as a plain value.
fn value(value: &StoredValue) -> ValueSnapshot {
    match value {
        StoredValue::Plain { value } => ValueSnapshot::Plain {
            value: value.clone(),
        },
        StoredValue::Secret { .. } => ValueSnapshot::Secret { has_value: true },
    }
}

fn named_values(values: &[NamedValue]) -> Vec<NamedValueSnapshot> {
    let values = values.iter().map(|entry| NamedValueSnapshot {
        name: entry.name.clone(),
        value: value(&entry.value),
    });
    values.collect()
}

/// Fields with a value, and every secret one that the driver has. **A known secret's value
/// is never shown**, even if it was saved as a plain one.
///
/// **Deliberate decision for v1:** plain values in fields that the driver doesn't have are
/// shown, including all of an unknown driver's. Nothing says whether they're secrets, so
/// one could be. **This isn't a bug, so don't hide them without a new decision.** It
/// doesn't cover previews, errors, `Debug` or logs.
fn driver_fields(
    driver: Option<&DriverDescriptor>,
    instance: &AgentInstanceConfig,
) -> BTreeMap<String, ValueSnapshot> {
    let saved = instance.driver_fields.iter();
    let mut shown: BTreeMap<_, _> = saved.map(|(key, it)| (key.clone(), value(it))).collect();
    let fields = driver.into_iter().flat_map(|driver| &driver.fields);
    for field in fields.filter(|field| field.secret) {
        let has_value = instance.driver_fields.contains_key(&field.key);
        shown.insert(field.key.clone(), ValueSnapshot::Secret { has_value });
    }
    shown
}

fn mcp_server((id, server): (&McpServerId, &McpServerConfig)) -> McpServerSnapshot {
    McpServerSnapshot {
        id: id.clone(),
        display_name: server.display_name.clone(),
        enabled: server.enabled,
        transport: match &server.transport {
            McpTransport::Stdio {
                executable,
                args,
                environment,
            } => McpTransportSnapshot::Stdio {
                executable: executable.clone(),
                args: args.clone(),
                environment: named_values(environment),
            },
            McpTransport::Http { url, headers } => McpTransportSnapshot::Http {
                url: url.clone(),
                headers: named_values(headers),
            },
        },
    }
}

// Instances

struct Rows<'a> {
    host: &'a Host,
    /// From [`all_enabled`].
    enabled: AgentSettings,
}

impl Rows<'_> {
    fn instance(
        &self,
        id: &InstanceId,
        it: &AgentInstanceConfig,
        observed: &ObservedInstance,
    ) -> InstanceSnapshot {
        let drivers = self.host.drivers();
        let driver = it.driver(drivers);
        let status = observed.status.as_ref();
        let found = status.and_then(|status| status.result.as_ref().ok());
        let version = found.and_then(cli_version);
        let signed_in = found.and_then(|found| found.signed_in);
        let is_account = id.as_str() != it.driver_id;
        let account = is_account.then(|| match driver {
            Some(_) => self.account(id, it, status, version),
            None => AccountSnapshot::Unknown {},
        });
        let driver_problems: Vec<_> = it
            .driver_problems(id, drivers)
            .into_iter()
            .filter_map(driver_problem)
            .collect();
        let errors = match driver {
            Some(_) => self.errors(id, it, driver, status, is_account),
            None => Vec::new(),
        };
        let profile = drivers.profile(&it.driver_id);
        let default = profile.and_then(|profile| profile.default_model_alias());
        let models = models(it, observed, default);
        let previews = driver.map(|driver| self.previews(id, driver, version, &models));
        let previews = previews.unwrap_or_default();
        let mut row = InstanceSnapshot {
            id: id.clone(),
            driver_id: it.driver_id.clone(),
            label: it
                .display_name
                .clone()
                .or_else(|| driver.map(|driver| driver.display_name.clone()))
                .unwrap_or_else(|| it.driver_id.clone()),
            display_name: it.display_name.clone(),
            accent_color: it.accent_color.clone(),
            enabled: it.enabled,
            customized: is_customized(it),
            program: it.program.clone(),
            config_dir: it.config_dir.clone(),
            model_choice: it.model_choice.clone(),
            custom_models: it.custom_models.clone(),
            extra_args: it.extra_args.clone(),
            inherit_credentials: it.inherit_credentials,
            inherits_credentials: it.inherit_credentials.unwrap_or(!is_account),
            environment: named_values(&it.environment),
            driver_fields: driver_fields(driver, it),
            disabled_mcp_servers: it.disabled_mcp_servers.clone(),
            state: InstanceState::Checking,
            checking: observed.checking,
            installed: found.and_then(installed),
            signed_in,
            sign_in_method: found
                .filter(|_| signed_in == Some(true))
                .and_then(|found| sign_in_method(found.method)),
            cli_version: version.map(String::from),
            executable: found
                .and_then(|found| found.executable.as_ref())
                .map(|path| path.to_string_lossy().into_owned()),
            account,
            driver_problems,
            errors,
            previews,
            models,
        };
        row.state = state(&row, driver.is_some(), status.is_some());
        row
    }

    /// Folder problems come first, because then even the version isn't checked.
    fn account(
        &self,
        id: &InstanceId,
        it: &AgentInstanceConfig,
        status: Option<&CheckedStatus>,
        version: Option<&str>,
    ) -> AccountSnapshot {
        let failure = status.and_then(failure);
        match failure {
            Some(CheckFailure::MissingFolder) => {
                return folder_block(status.and_then(|status| status.folder_problem));
            }
            Some(CheckFailure::Account(block)) => return account_block(block),
            _ => {}
        }
        let found = status.and_then(|status| status.result.as_ref().ok());
        if let Some(block) = found.and_then(|found| found.blocked) {
            return account_block(block);
        }
        let decision = it.account_decision(id, self.host.drivers(), version);
        match decision.expect("it's an extra account") {
            // No check has finished, or there's no program, which the row already shows.
            AccountDecision::Blocked(AccountBlock::UnreadableVersion)
                if status.is_none()
                    || found.is_some_and(|found| found.program == ProgramState::Missing) =>
            {
                AccountSnapshot::Unknown {}
            }
            decision => account_decision(decision),
        }
    }

    fn errors(
        &self,
        id: &InstanceId,
        it: &AgentInstanceConfig,
        driver: Option<&DriverDescriptor>,
        status: Option<&CheckedStatus>,
        is_account: bool,
    ) -> Vec<InstanceErrorSnapshot> {
        let store = &self.host.config().secret_backend;
        let selected = store.kind();
        let mut errors: Vec<_> = status
            .and_then(|status| check_error(status, is_account, selected))
            .into_iter()
            .collect();
        // This needs no check, so it's also known for a disabled instance.
        let fields = driver.into_iter().flat_map(|driver| &driver.fields);
        let fields = fields.filter_map(|field| it.driver_fields.get(&field.key));
        // And the servers that its launches would attach.
        let has_mcp = driver.is_some_and(|driver| driver.transports.values().any(|t| t.mcp));
        let servers = crate::mcp::enabled(&self.enabled, it).filter(|_| has_mcp);
        let servers = servers.flat_map(|id| crate::mcp::entries(&self.enabled.mcp_servers[id]));
        let mut values = it
            .environment
            .iter()
            .chain(servers)
            .map(|entry| &entry.value)
            .chain(fields);
        let other = values.find_map(|value| match value {
            StoredValue::Secret { reference } if !store.holds(reference) => Some(reference.backend),
            _ => None,
        });
        let is_known = |error: &InstanceErrorSnapshot| error.code == Code::SecretWrongStore;
        if let Some(other) = other.filter(|_| !errors.iter().any(is_known)) {
            errors.push(wrong_store(other, selected));
        }
        errors.extend(driver.and_then(|driver| self.mcp_conflict(id, it, driver)));
        errors
    }

    /// The servers that are on for the instance and break its agent's own rules, or would
    /// change a variable that its launches decide, on any transport where it has MCP.
    /// Values that are secrets aren't known here, so launches check again with them.
    fn mcp_conflict(
        &self,
        id: &InstanceId,
        it: &AgentInstanceConfig,
        driver: &DriverDescriptor,
    ) -> Option<InstanceErrorSnapshot> {
        let settings = &self.enabled;
        let profile = self.host.drivers().profile(&it.driver_id)?;
        let servers: Vec<_> = crate::mcp::enabled(settings, it)
            .map(|id| (id.clone(), settings.mcp_servers[id].clone()))
            .collect();
        let drivers = self.host.drivers();
        let managed = |name: &str| {
            crate::mcp::managed_by_launch(profile.as_ref(), name)
                || crate::mcp::reserved_by_instance(it, id, name, drivers)
        };
        let mut ids = BTreeSet::new();
        // Most agents have the same backend on both transports, which needs one check.
        let mut backends = Vec::new();
        for (&transport, support) in &driver.transports {
            let backend = crate::mcp::backend(profile.as_ref(), transport);
            let backend = backend.filter(|_| support.mcp && !servers.is_empty());
            if let Some(backend) = backend.filter(|it| !backends.contains(it)) {
                backends.push(backend);
            }
        }
        for backend in backends {
            if let Err(found) = crate::mcp::conflicts(&servers, backend, &managed) {
                ids.extend(found);
            }
        }
        (!ids.is_empty()).then(|| InstanceErrorSnapshot::mcp_conflict(ids))
    }

    fn previews(
        &self,
        id: &InstanceId,
        driver: &DriverDescriptor,
        version: Option<&str>,
        models: &ModelsSnapshot,
    ) -> BTreeMap<TransportKind, PreviewSnapshot> {
        let efforts = models.models.iter().filter_map(|model| {
            let efforts = model.efforts.clone()?;
            Some((model.id.clone(), efforts))
        });
        // A missing program has its own error, and the preview is still useful.
        let status = LaunchStatus {
            installed: None,
            cli_version: version.map(String::from),
            // Previews start nothing.
            checked_program: None,
            model_efforts: efforts.collect(),
        };
        let status = BTreeMap::from([(id.clone(), status)]);
        let transports = driver.transports.keys().copied();
        transports
            .map(|transport| {
                let launch = resolve(
                    self.host,
                    &self.enabled,
                    LaunchTarget::Instance(id.clone()),
                    transport,
                    LaunchOverrides::default(),
                    &status,
                );
                let preview = match &launch {
                    Ok(launch) => preview(launch.preview()),
                    Err(error) => preview_error(error),
                };
                (transport_kind(transport), preview)
            })
            .collect()
    }
}

use InstanceErrorCode as Code;

/// Turning an instance off isn't a custom setting.
fn is_customized(instance: &AgentInstanceConfig) -> bool {
    let mut unchanged = AgentInstanceConfig::new(&instance.driver_id);
    unchanged.enabled = instance.enabled;
    *instance != unchanged
}

/// Checks can come from a host's own runner, so this allows only a version number.
fn cli_version(found: &CheckEvidence) -> Option<&str> {
    found.cli_version.as_deref().filter(|text| is_version(text))
}

fn installed(found: &CheckEvidence) -> Option<bool> {
    match found.program {
        ProgramState::Available | ProgramState::CannotStart => Some(true),
        ProgramState::Missing => Some(false),
        ProgramState::LookupFailed => None,
        ProgramState::Unknown => found.executable.is_some().then_some(true),
    }
}

fn sign_in_method(method: SignInMethod) -> Option<SignInMethodSnapshot> {
    match method {
        SignInMethod::ClaudeAi => Some(SignInMethodSnapshot::ClaudeAi),
        SignInMethod::ChatGpt => Some(SignInMethodSnapshot::ChatGpt),
        // Another crate's type. A new method is hidden until it's added here.
        _ => None,
    }
}

/// What stops launches, or otherwise why the check failed.
fn failure(status: &CheckedStatus) -> Option<CheckFailure> {
    let failed = || status.result.as_ref().err().copied();
    status.launch_block.or_else(failed)
}

/// `checked` is whether there's a current result.
fn state(row: &InstanceSnapshot, is_available: bool, checked: bool) -> InstanceState {
    let mut previews = row.previews.values();
    let is_error = |preview: &PreviewSnapshot| matches!(preview, PreviewSnapshot::Error { .. });
    let failed_previews = row.previews.values().filter(|it| is_error(it)).count();
    let stops = row.errors.iter().any(|error| stops_launches(error.code))
        || !row.driver_problems.is_empty()
        || matches!(row.account, Some(AccountSnapshot::Blocked { .. }))
        || (!row.previews.is_empty() && previews.all(is_error));
    let warns = !row.errors.is_empty()
        || row.signed_in == Some(false)
        || matches!(row.account, Some(AccountSnapshot::Untested {}))
        || failed_previews > 0;
    if !is_available {
        InstanceState::Unavailable
    } else if !row.enabled {
        InstanceState::Disabled
    } else if !checked {
        InstanceState::Checking
    } else if row.installed == Some(false) {
        InstanceState::Missing
    } else if stops {
        InstanceState::Error
    } else if warns {
        InstanceState::Warning
    } else {
        InstanceState::Ready
    }
}

fn stops_launches(code: Code) -> bool {
    match code {
        Code::SettingsInvalid
        | Code::SecretUnavailable
        | Code::SecretMissing
        | Code::SecretWrongStore
        | Code::ProgramMissing
        | Code::ProgramCannotStart
        | Code::SignedOut
        | Code::McpConflict => true,
        // These only mean that something isn't known.
        Code::ProgramLookupFailed | Code::VersionCheckFailed | Code::CheckFailed => false,
    }
}

// Problems and errors

impl InstanceErrorSnapshot {
    fn new(code: InstanceErrorCode, message: &str) -> Self {
        Self {
            code,
            message: message.into(),
            mcp_server_ids: Vec::new(),
        }
    }

    /// An error that names the servers that break this agent's own rules, together or
    /// alone. The instance can't launch until one is turned off for it or changed.
    pub fn mcp_conflict(servers: impl IntoIterator<Item = McpServerId>) -> Self {
        let message = "these MCP servers can't be used together with this agent";
        let mut error = Self::new(Code::McpConflict, message);
        error.mcp_server_ids = servers.into_iter().collect();
        error
    }
}

fn check_error(
    status: &CheckedStatus,
    is_account: bool,
    selected: SecretBackendKind,
) -> Option<InstanceErrorSnapshot> {
    let error = InstanceErrorSnapshot::new;
    if let Some(failure) = failure(status) {
        return Some(match failure {
            // `account` has the reason.
            CheckFailure::MissingFolder | CheckFailure::Account(_) if is_account => return None,
            CheckFailure::MissingFolder | CheckFailure::Account(_) | CheckFailure::Settings => {
                error(Code::SettingsInvalid, "its settings can't be used")
            }
            CheckFailure::Secret(secret) => match secret {
                SecretError::Unavailable => error(Code::SecretUnavailable, &secret.to_string()),
                SecretError::Missing => error(Code::SecretMissing, &secret.to_string()),
                SecretError::WrongBackend(backend) => wrong_store(backend, selected),
            },
            CheckFailure::MissingProgram => error(Code::ProgramMissing, &failure.to_string()),
            CheckFailure::CannotStart => error(Code::ProgramCannotStart, &failure.to_string()),
            CheckFailure::SignedOut => error(
                Code::SignedOut,
                "sign in, or set a key, to use this account",
            ),
            CheckFailure::Unavailable
            | CheckFailure::Stopped
            | CheckFailure::Timeout
            | CheckFailure::Worker
            | CheckFailure::Cache => error(Code::CheckFailed, "the check didn't finish"),
        });
    }
    let found = status.result.as_ref().ok()?;
    match found.program {
        ProgramState::Available => None,
        ProgramState::Missing => Some(error(Code::ProgramMissing, "the program is missing")),
        ProgramState::CannotStart => Some(error(
            Code::ProgramCannotStart,
            "the program can't be started",
        )),
        ProgramState::LookupFailed => Some(error(
            Code::ProgramLookupFailed,
            &lookup_message(found.lookup_error.as_ref()),
        )),
        ProgramState::Unknown => Some(error(
            Code::VersionCheckFailed,
            "the program's version check didn't work",
        )),
    }
}

/// Some lookup errors hold other text, so only ones with fixed text are used.
fn lookup_message(error: Option<&ProgramError>) -> String {
    match error {
        Some(
            error @ (ProgramError::TimedOut
            | ProgramError::ShellFailed { .. }
            | ProgramError::OutputTooLarge
            | ProgramError::TildeInPath
            | ProgramError::NoPath
            | ProgramError::NoResult
            | ProgramError::InvalidResult),
        ) => error.to_string(),
        _ => "the program lookup failed".into(),
    }
}

/// `backend` is the kind of store that has the secret, and `selected` the one in use. With
/// the same kind, it's another Keychain service or folder.
fn wrong_store(backend: SecretBackendKind, selected: SecretBackendKind) -> InstanceErrorSnapshot {
    let message = match (backend, backend == selected) {
        (SecretBackendKind::OsKeychain, false) => {
            "a secret is in the system keychain, which isn't the store that's in use"
        }
        (SecretBackendKind::PlaintextFile, false) => {
            "a secret is in plain files, which isn't the store that's in use"
        }
        (SecretBackendKind::OsKeychain, true) => {
            "a secret is in another keychain service, which isn't the one that's in use"
        }
        (SecretBackendKind::PlaintextFile, true) => {
            "a secret is in another folder of plain files, which isn't the one that's in use"
        }
    };
    InstanceErrorSnapshot::new(Code::SecretWrongStore, message)
}

fn driver_problem(
    (setting, problem): (DriverSetting, DriverProblem),
) -> Option<DriverProblemSnapshot> {
    let code = match problem {
        DriverProblem::ManagedVariable => DriverProblemCode::ManagedVariable,
        DriverProblem::NoConfigDir => DriverProblemCode::NoConfigDir,
        DriverProblem::NotAccepted => DriverProblemCode::NotAccepted,
        DriverProblem::PlainSecret => DriverProblemCode::PlainSecret,
        DriverProblem::NotSecret => DriverProblemCode::NotSecret,
        // Not about a setting. Roles show it instead.
        DriverProblem::NoAppSessions => return None,
    };
    Some(DriverProblemSnapshot {
        setting: match setting {
            DriverSetting::ConfigDir => ProblemSetting::ConfigDir {},
            DriverSetting::Variable(name) => ProblemSetting::Environment { name },
            DriverSetting::Field(key) => ProblemSetting::DriverField { key },
        },
        code,
        message: problem.to_string(),
    })
}

fn account_decision(decision: AccountDecision) -> AccountSnapshot {
    match decision {
        AccountDecision::Tested => AccountSnapshot::Tested {},
        AccountDecision::Untested => AccountSnapshot::Untested {},
        AccountDecision::Blocked(block) => account_block(block),
    }
}

fn account_block(block: AccountBlock) -> AccountSnapshot {
    let reason = match block {
        AccountBlock::NoEvidence => AccountBlockReason::NoEvidence,
        AccountBlock::UnreadableVersion => AccountBlockReason::UnreadableVersion,
        AccountBlock::TooOld => AccountBlockReason::TooOld,
        AccountBlock::KnownProblem => AccountBlockReason::KnownProblem,
    };
    AccountSnapshot::Blocked {
        reason,
        message: block.to_string(),
    }
}

fn folder_block(problem: Option<FolderProblem>) -> AccountSnapshot {
    use AccountBlockReason as Reason;
    let (reason, message) = match problem {
        Some(FolderProblem::Missing) => {
            (Reason::FolderMissing, "this account's folder doesn't exist")
        }
        Some(FolderProblem::Link) => (Reason::FolderLink, "this account's folder is a link"),
        Some(FolderProblem::Shared) => (
            Reason::FolderShared,
            "another instance of this agent uses this account's folder",
        ),
        Some(FolderProblem::SharedLogin) => (
            Reason::SharedLogin,
            "a login that every account of this agent would share exists",
        ),
        // It isn't a folder or can't be read, or the reason isn't known. The others are
        // about choosing or creating a folder.
        None
        | Some(
            FolderProblem::NotFolder
            | FolderProblem::Unavailable
            | FolderProblem::HomeUnknown
            | FolderProblem::NotAbsolute
            | FolderProblem::Home
            | FolderProblem::Root
            | FolderProblem::Exists
            | FolderProblem::UnsafeRoot
            | FolderProblem::NotPrivate,
        ) => (
            Reason::FolderUnavailable,
            "this account's folder can't be used",
        ),
    };
    AccountSnapshot::Blocked {
        reason,
        message: message.into(),
    }
}

// Previews

impl PreviewSnapshot {
    /// An error with this code's fixed text.
    pub fn error(code: PreviewErrorCode) -> Self {
        let message = match code {
            PreviewErrorCode::DriverSettings => "some settings break this agent's rules",
            PreviewErrorCode::ShellVariable => "a shell can't keep one of the variables",
            PreviewErrorCode::UnsupportedModel => "this model can't be chosen here",
            PreviewErrorCode::UnsupportedEffort => "this effort can't be chosen here",
            PreviewErrorCode::ExtraArguments => "the extra arguments can't be used here",
            PreviewErrorCode::DriverField => "one of the agent's own settings can't be used here",
            PreviewErrorCode::Profile => "the agent refuses these settings together",
            PreviewErrorCode::Unavailable => "the agent can't launch here",
        };
        Self::Error {
            code,
            message: message.into(),
        }
    }
}

/// The resolver's own text only names settings, options and variables. It never has the
/// free text from a host's profile.
fn preview_error(error: &ResolveError) -> PreviewSnapshot {
    let code = match error {
        ResolveError::DriverSettings(_) => PreviewErrorCode::DriverSettings,
        ResolveError::ShellVariable(_) => PreviewErrorCode::ShellVariable,
        ResolveError::UnsupportedModel => PreviewErrorCode::UnsupportedModel,
        ResolveError::UnsupportedEffort => PreviewErrorCode::UnsupportedEffort,
        ResolveError::Arguments(_) => PreviewErrorCode::ExtraArguments,
        ResolveError::Field(_) | ResolveError::FieldCombination(_) => PreviewErrorCode::DriverField,
        ResolveError::ProfileChoice => PreviewErrorCode::Profile,
        ResolveError::MissingRole(_)
        | ResolveError::MissingInstance(_)
        | ResolveError::PinnedInstanceMismatch
        | ResolveError::Unavailable
        | ResolveError::Disabled
        | ResolveError::MissingProgram
        | ResolveError::AppSession(_)
        | ResolveError::UnsupportedTransport
        | ResolveError::UnsupportedMcp
        | ResolveError::MissingMcpServer(_)
        | ResolveError::DisabledMcpServer(_) => PreviewErrorCode::Unavailable,
    };
    PreviewSnapshot::Error {
        code,
        message: error.to_string(),
    }
}

fn preview(preview: &LaunchPreview) -> PreviewSnapshot {
    let chips = preview.chips.iter().map(|chip| ChipSnapshot {
        text: chip.text.clone(),
        tooltip: chip.tooltip.clone(),
        remove: match &chip.remove {
            ChipRemoval::SetInstanceModelChoice { instance_id, value } => {
                ChipRemovalSnapshot::SetInstanceModelChoice {
                    instance_id: instance_id.clone(),
                    value: value.clone(),
                }
            }
        },
    });
    PreviewSnapshot::Ready {
        program: preview.program.clone(),
        args: preview.args.clone(),
        env_keys: preview.env_keys.clone(),
        chips: chips.collect(),
    }
}

// Models

/// `default` is the profile's name for its default model. It repeats the app's `null`
/// choice, so it's left out, unless the instance uses it.
fn models(
    it: &AgentInstanceConfig,
    observed: &ObservedInstance,
    default: Option<&str>,
) -> ModelsSnapshot {
    let status = observed.status.as_ref();
    let current = status.and_then(|status| status.model_fingerprint.as_ref());
    let row = observed.models.as_ref();
    let row = row.filter(|row| Some(&row.fingerprint) == current);
    let (status, models, error) = match row.map(|row| &row.result) {
        None => (ModelsStatus::Unknown, Vec::new(), None),
        Some(Err(error)) => (ModelsStatus::Failed, Vec::new(), Some(probe_error(*error))),
        Some(Ok(list)) if list.source == ModelSource::Fallback => {
            (ModelsStatus::NotSupported, Vec::new(), None)
        }
        Some(Ok(list)) => {
            let chosen = it.model_choice.as_ref().map(|it| it.model.as_str());
            let hidden = default.filter(|alias| chosen != Some(alias));
            let models = list.models.iter();
            let models = models
                .filter(|model| Some(model.id.as_str()) != hidden)
                .map(|model| ModelSnapshot {
                    id: model.id.clone(),
                    label: model.label.clone(),
                    efforts: model.efforts.clone(),
                    default_effort: model.default_effort.clone(),
                    is_default: model.is_default,
                });
            (ModelsStatus::Listed, models.collect(), None)
        }
    };
    // A current list can still be used if it couldn't be replaced.
    let app_error = observed.model_error.map(|failure| match failure {
        CheckFailure::Cache => ModelErrorSnapshot {
            code: ModelErrorCode::CacheUnavailable,
            message: "the saved model list can't be read or replaced".into(),
        },
        CheckFailure::Settings
        | CheckFailure::Unavailable
        | CheckFailure::MissingFolder
        | CheckFailure::Secret(_)
        | CheckFailure::Account(_)
        | CheckFailure::MissingProgram
        | CheckFailure::CannotStart
        | CheckFailure::SignedOut
        | CheckFailure::Stopped
        | CheckFailure::Timeout
        | CheckFailure::Worker => ModelErrorSnapshot {
            code: ModelErrorCode::WorkerFailed,
            message: "the model lookup stopped unexpectedly".into(),
        },
    });
    ModelsSnapshot {
        status: match status {
            ModelsStatus::Unknown if app_error.is_some() => ModelsStatus::Failed,
            status => status,
        },
        checking: observed.looking_up,
        models,
        error: app_error.or(error),
    }
}

/// Adds how to fix it to the errors where the cause isn't clear.
fn probe_error(error: ModelProbeError) -> ModelErrorSnapshot {
    use ModelErrorCode as Model;
    use ModelProbeError as Probe;
    let (code, message) = match error {
        Probe::ProgramMissing => (Model::ProgramMissing, None),
        Probe::ProgramLookupFailed => (Model::ProgramLookupFailed, None),
        Probe::InvalidEnvironment => (Model::InvalidEnvironment, None),
        Probe::InvalidCommand => (Model::InvalidCommand, None),
        Probe::FolderUnavailable => (
            Model::FolderUnavailable,
            Some(
                "there's no safe temporary folder. Other users may be able to write to it, \
                 and the app can use another one if TMPDIR or XDG_RUNTIME_DIR is set. This \
                 isn't a problem with the agent",
            ),
        ),
        Probe::StartFailed => (Model::StartFailed, None),
        Probe::TimedOut => (Model::TimedOut, None),
        Probe::Failed => (Model::Failed, None),
        Probe::Refused => (Model::Refused, None),
        Probe::NoModels => (
            Model::NoModels,
            Some("the agent has no models. It may not be signed in"),
        ),
        Probe::Unreadable => (
            Model::Unreadable,
            Some("the agent's answer can't be read. A shell startup file may print something"),
        ),
        Probe::OutputTooLarge => (Model::OutputTooLarge, None),
        Probe::TooManyModels => (Model::TooManyModels, None),
        Probe::TooManyPages => (Model::TooManyPages, None),
        Probe::RepeatedCursor => (Model::RepeatedCursor, None),
        Probe::ProfilePanicked => (Model::ProfilePanicked, None),
        // Another crate's type. A new error is a plain failure until it's added here.
        _ => (Model::Failed, None),
    };
    // These errors have only fixed text.
    let message = message.map_or_else(|| error.to_string(), String::from);
    ModelErrorSnapshot { code, message }
}
