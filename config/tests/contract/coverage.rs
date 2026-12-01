//! Every variant in the contract needs an example. A new variant doesn't compile until it's
//! added here, and then the test fails until an example has it.

use std::any::type_name;
use std::collections::{BTreeMap, BTreeSet};

use super::examples::{Example, Kind, examples};
use agent_link_config::*;

/// Names each variant, without a wildcard.
macro_rules! variants {
    ($name:ident: $type:ty { $($pattern:pat => $variant:literal,)+ }) => {
        pub fn $name(value: $type) -> &'static str {
            match value {
                $($pattern => $variant,)+
            }
        }

        impl Variants for $type {
            const ALL: &'static [&'static str] = &[$($variant),+];
            fn variant(self) -> &'static str {
                $name(self)
            }
        }
    };
}

trait Variants {
    const ALL: &'static [&'static str];
    fn variant(self) -> &'static str;
}

// Each of these is also the variant's name in JSON, or has an example with that name.

variants!(error_code: ErrorCode {
    ErrorCode::Invalid => "invalid",
    ErrorCode::Unauthorized => "unauthorized",
    ErrorCode::Forbidden => "forbidden",
    ErrorCode::NotFound => "not_found",
    ErrorCode::RevisionConflict => "revision_conflict",
    ErrorCode::SettingsLocked => "settings_locked",
    ErrorCode::ConversationReadOnly => "conversation_read_only",
    ErrorCode::AgentUnavailable => "agent_unavailable",
    ErrorCode::RateLimited => "rate_limited",
    ErrorCode::SecretStoreUnavailable => "secret_store_unavailable",
    ErrorCode::Internal => "internal",
});

variants!(mutation_kind: &SettingsMutation {
    SettingsMutation::AssignRole { .. } => "assign_role",
    SettingsMutation::SetInstanceEnabled { .. } => "set_instance_enabled",
    SettingsMutation::CreateInstance { .. } => "create_instance",
    SettingsMutation::RemoveInstance { .. } => "remove_instance",
    SettingsMutation::ResetInstance { .. } => "reset_instance",
    SettingsMutation::SetInstanceDisplayName { .. } => "set_instance_display_name",
    SettingsMutation::SetInstanceAccentColor { .. } => "set_instance_accent_color",
    SettingsMutation::SetInstanceProgram { .. } => "set_instance_program",
    SettingsMutation::SetInstanceConfigDir { .. } => "set_instance_config_dir",
    SettingsMutation::SetInstanceExtraArgs { .. } => "set_instance_extra_args",
    SettingsMutation::SetInstanceCredentialInheritance { .. } =>
        "set_instance_credential_inheritance",
    SettingsMutation::SetInstanceModel { .. } => "set_instance_model",
    SettingsMutation::SetInstanceModelOption { .. } => "set_instance_model_option",
    SettingsMutation::AddCustomModel { .. } => "add_custom_model",
    SettingsMutation::RemoveCustomModel { .. } => "remove_custom_model",
    SettingsMutation::SetInstanceEnv { .. } => "set_instance_env",
    SettingsMutation::RemoveInstanceEnv { .. } => "remove_instance_env",
    SettingsMutation::SetInstanceDriverField { .. } => "set_instance_driver_field",
    SettingsMutation::ClearInstanceDriverField { .. } => "clear_instance_driver_field",
    SettingsMutation::UpsertMcpServer { .. } => "upsert_mcp_server",
    SettingsMutation::RemoveMcpServer { .. } => "remove_mcp_server",
    SettingsMutation::SetInstanceMcpEnabled { .. } => "set_instance_mcp_enabled",
});

variants!(value_change: &ValueChange {
    ValueChange::Keep {} => "keep",
    ValueChange::Set { .. } => "set",
});

variants!(transport_change: &McpTransportChange {
    McpTransportChange::Stdio { .. } => "stdio",
    McpTransportChange::Http { .. } => "http",
});

variants!(snapshot: &AgentSettingsSnapshot {
    AgentSettingsSnapshot::Ready(_) => "ready",
    AgentSettingsSnapshot::Locked(_) => "locked",
});

variants!(lock: SnapshotLock {
    SnapshotLock::InvalidJson => "invalid_json",
    SnapshotLock::Invalid => "invalid",
    SnapshotLock::NewerSchema => "newer_schema",
});

variants!(role_default: &RoleDefaultSnapshot {
    RoleDefaultSnapshot::FollowRole { .. } => "follow_role",
    RoleDefaultSnapshot::Instance { .. } => "instance",
});

variants!(role_problem: RoleProblem {
    RoleProblem::MissingInstance => "missing_instance",
    RoleProblem::Unavailable => "unavailable",
    RoleProblem::Disabled => "disabled",
    RoleProblem::NoAppSessions => "no_app_sessions",
});

variants!(transport: TransportKind {
    TransportKind::AppSession => "app_session",
    TransportKind::Terminal => "terminal",
});

variants!(sign_in: SignInKind {
    SignInKind::None => "none",
    SignInKind::Command => "command",
    SignInKind::NeedsProvider => "needs_provider",
});

variants!(control: &FieldControlSnapshot {
    FieldControlSnapshot::Text { .. } => "text",
    FieldControlSnapshot::Password {} => "password",
    FieldControlSnapshot::Select { .. } => "select",
    FieldControlSnapshot::Switch {} => "switch",
});

variants!(text_format: &TextFormatSnapshot {
    TextFormatSnapshot::Any {} => "any",
    TextFormatSnapshot::Integer { .. } => "integer",
});

variants!(target: &FieldTargetSnapshot {
    FieldTargetSnapshot::Argument { .. } => "argument",
    FieldTargetSnapshot::Environment { .. } => "environment",
});

variants!(state: InstanceState {
    InstanceState::Checking => "checking",
    InstanceState::Ready => "ready",
    InstanceState::Warning => "warning",
    InstanceState::Error => "error",
    InstanceState::Disabled => "disabled",
    InstanceState::Missing => "missing",
    InstanceState::Unavailable => "unavailable",
});

variants!(sign_in_method: SignInMethodSnapshot {
    SignInMethodSnapshot::ClaudeAi => "claude_ai",
    SignInMethodSnapshot::ChatGpt => "chatgpt",
});

variants!(value: &ValueSnapshot {
    ValueSnapshot::Plain { .. } => "plain",
    ValueSnapshot::Secret { has_value: true } => "secret with a value",
    ValueSnapshot::Secret { has_value: false } => "secret without a value",
});

variants!(account: &AccountSnapshot {
    AccountSnapshot::Unknown {} => "unknown",
    AccountSnapshot::Tested {} => "tested",
    AccountSnapshot::Untested {} => "untested",
    AccountSnapshot::Blocked { .. } => "blocked",
});

variants!(block: AccountBlockReason {
    AccountBlockReason::NoEvidence => "no_evidence",
    AccountBlockReason::UnreadableVersion => "unreadable_version",
    AccountBlockReason::TooOld => "too_old",
    AccountBlockReason::KnownProblem => "known_problem",
    AccountBlockReason::FolderMissing => "folder_missing",
    AccountBlockReason::FolderLink => "folder_link",
    AccountBlockReason::FolderShared => "folder_shared",
    AccountBlockReason::FolderUnavailable => "folder_unavailable",
});

variants!(problem_setting: &ProblemSetting {
    ProblemSetting::ConfigDir {} => "config_dir",
    ProblemSetting::Environment { .. } => "environment",
    ProblemSetting::DriverField { .. } => "driver_field",
});

variants!(problem: DriverProblemCode {
    DriverProblemCode::ManagedVariable => "managed_variable",
    DriverProblemCode::NoConfigDir => "no_config_dir",
    DriverProblemCode::NotAccepted => "not_accepted",
    DriverProblemCode::PlainSecret => "plain_secret",
    DriverProblemCode::NotSecret => "not_secret",
});

variants!(instance_error: InstanceErrorCode {
    InstanceErrorCode::SettingsInvalid => "settings_invalid",
    InstanceErrorCode::SecretUnavailable => "secret_unavailable",
    InstanceErrorCode::SecretMissing => "secret_missing",
    InstanceErrorCode::SecretWrongStore => "secret_wrong_store",
    InstanceErrorCode::ProgramMissing => "program_missing",
    InstanceErrorCode::ProgramCannotStart => "program_cannot_start",
    InstanceErrorCode::ProgramLookupFailed => "program_lookup_failed",
    InstanceErrorCode::VersionCheckFailed => "version_check_failed",
    InstanceErrorCode::SignedOut => "signed_out",
    InstanceErrorCode::CheckFailed => "check_failed",
    InstanceErrorCode::McpConflict => "mcp_conflict",
});

variants!(preview: &PreviewSnapshot {
    PreviewSnapshot::Ready { .. } => "ready",
    PreviewSnapshot::Error { .. } => "error",
});

variants!(preview_error: PreviewErrorCode {
    PreviewErrorCode::DriverSettings => "driver_settings",
    PreviewErrorCode::ShellVariable => "shell_variable",
    PreviewErrorCode::UnsupportedModel => "unsupported_model",
    PreviewErrorCode::UnsupportedEffort => "unsupported_effort",
    PreviewErrorCode::ExtraArguments => "extra_arguments",
    PreviewErrorCode::DriverField => "driver_field",
    PreviewErrorCode::Profile => "profile",
    PreviewErrorCode::Unavailable => "unavailable",
});

variants!(chip: &ChipRemovalSnapshot {
    ChipRemovalSnapshot::SetInstanceModel { .. } => "set_instance_model",
    ChipRemovalSnapshot::SetInstanceModelOption { .. } => "set_instance_model_option",
});

variants!(model_status: ModelsStatus {
    ModelsStatus::Unknown => "unknown",
    ModelsStatus::Listed => "listed",
    ModelsStatus::NotSupported => "not_supported",
    ModelsStatus::Failed => "failed",
});

variants!(model_error: ModelErrorCode {
    ModelErrorCode::ProgramMissing => "program_missing",
    ModelErrorCode::ProgramLookupFailed => "program_lookup_failed",
    ModelErrorCode::InvalidEnvironment => "invalid_environment",
    ModelErrorCode::InvalidCommand => "invalid_command",
    ModelErrorCode::FolderUnavailable => "folder_unavailable",
    ModelErrorCode::StartFailed => "start_failed",
    ModelErrorCode::TimedOut => "timed_out",
    ModelErrorCode::Failed => "failed",
    ModelErrorCode::Refused => "refused",
    ModelErrorCode::NoModels => "no_models",
    ModelErrorCode::Unreadable => "unreadable",
    ModelErrorCode::OutputTooLarge => "output_too_large",
    ModelErrorCode::TooManyModels => "too_many_models",
    ModelErrorCode::TooManyPages => "too_many_pages",
    ModelErrorCode::RepeatedCursor => "repeated_cursor",
    ModelErrorCode::ProfilePanicked => "profile_panicked",
    ModelErrorCode::CacheUnavailable => "cache_unavailable",
    ModelErrorCode::WorkerFailed => "worker_failed",
});

variants!(mcp_transport: &McpTransportSnapshot {
    McpTransportSnapshot::Stdio { .. } => "stdio",
    McpTransportSnapshot::Http { .. } => "http",
});

variants!(store_kind: SecretBackendKind {
    SecretBackendKind::OsKeychain => "os_keychain",
    SecretBackendKind::PlaintextFile => "plaintext_file",
});

/// The variants that the files have, and the ones they need.
#[derive(Default)]
struct Seen(BTreeMap<&'static str, (BTreeSet<&'static str>, &'static [&'static str])>);

impl Seen {
    fn add<T: Variants>(&mut self, value: T) {
        let key = type_name::<T>().trim_start_matches('&');
        let seen = self
            .0
            .entry(key)
            .or_insert_with(|| (BTreeSet::new(), T::ALL));
        seen.0.insert(value.variant());
    }

    fn mutation(&mut self, mutation: &SettingsMutation) {
        self.add(mutation);
        match mutation {
            SettingsMutation::SetInstanceEnv { value, .. }
            | SettingsMutation::SetInstanceDriverField { value, .. } => self.add(value),
            SettingsMutation::UpsertMcpServer { transport, .. } => self.add(transport),
            _ => {}
        }
    }

    fn snapshot(&mut self, snapshot: &AgentSettingsSnapshot) {
        self.add(snapshot);
        let ready = match snapshot {
            AgentSettingsSnapshot::Ready(ready) => ready,
            AgentSettingsSnapshot::Locked(locked) => return self.add(locked.lock),
        };
        self.add(ready.secret_backend.kind);
        ready.roles.iter().for_each(|it| self.role(it));
        ready.drivers.iter().for_each(|it| self.driver(it));
        ready.instances.iter().for_each(|it| self.instance(it));
        for server in &ready.mcp_servers.servers {
            self.add(&server.transport);
        }
    }

    fn role(&mut self, role: &RoleSnapshot) {
        self.add(&role.default);
        role.problem.into_iter().for_each(|it| self.add(it));
    }

    fn driver(&mut self, driver: &DriverSnapshot) {
        self.add(driver.sign_in);
        self.account(&driver.new_accounts);
        driver.transports.keys().for_each(|it| self.add(*it));
        for field in &driver.fields {
            self.add(&field.control);
            self.add(&field.target);
            if let FieldControlSnapshot::Text { format, .. } = &field.control {
                self.add(format);
            }
        }
    }

    fn account(&mut self, account: &AccountSnapshot) {
        self.add(account);
        if let AccountSnapshot::Blocked { reason, .. } = account {
            self.add(*reason);
        }
    }

    fn instance(&mut self, row: &InstanceSnapshot) {
        self.add(row.state);
        row.sign_in_method.into_iter().for_each(|it| self.add(it));
        row.account.iter().for_each(|it| self.account(it));
        row.environment.iter().for_each(|it| self.add(&it.value));
        row.driver_fields.values().for_each(|it| self.add(it));
        row.errors.iter().for_each(|it| self.add(it.code));
        row.previews.values().for_each(|it| self.preview(it));
        self.models(&row.models);
        for problem in &row.driver_problems {
            self.add(&problem.setting);
            self.add(problem.code);
        }
    }

    fn preview(&mut self, preview: &PreviewSnapshot) {
        self.add(preview);
        match preview {
            PreviewSnapshot::Ready { chips, .. } => {
                chips.iter().for_each(|chip| self.add(&chip.remove));
            }
            PreviewSnapshot::Error { code, .. } => self.add(*code),
        }
    }

    fn models(&mut self, models: &ModelsSnapshot) {
        self.add(models.status);
        models.error.iter().for_each(|it| self.add(it.code));
    }
}

#[test]
fn every_variant_has_an_example() {
    let mut seen = Seen::default();
    // Not from the files, which an update may not have written yet. Another test compares
    // them.
    for (name, Example { kind, text }) in examples() {
        fn read<T: serde::de::DeserializeOwned>(text: &str) -> T {
            serde_json::from_str(text).unwrap()
        }
        match kind {
            Kind::Mutation(_) => {
                let request = MutationRequest::from_json(read(&text)).unwrap();
                let kind = mutation_kind(&request.mutation);
                let file = name.rsplit('/').next().unwrap();
                assert!(file.starts_with(kind), "{name} is an example of {kind}");
                seen.mutation(&request.mutation);
            }
            Kind::Refresh => {}
            Kind::Snapshot => seen.snapshot(&read(&text)),
            Kind::Response => seen.snapshot(&read::<MutationResponse>(&text).snapshot),
            Kind::Error => {
                let error: AgentSettingsError = read(&text);
                let code = error_code(error.code);
                assert_eq!(name, format!("errors/{code}.json"));
                seen.add(error.code);
            }
            Kind::Accounts => {
                let accounts: Vec<AccountSnapshot> = read(&text);
                accounts.iter().for_each(|it| seen.account(it));
            }
            Kind::Instances => {
                let rows: Vec<InstanceSnapshot> = read(&text);
                rows.iter().for_each(|it| seen.instance(it));
            }
            Kind::Roles => {
                let roles: Vec<RoleSnapshot> = read(&text);
                roles.iter().for_each(|it| seen.role(it));
            }
            Kind::Models => {
                let models: Vec<ModelsSnapshot> = read(&text);
                models.iter().for_each(|it| seen.models(it));
            }
            Kind::InstanceErrors => {
                let errors: Vec<InstanceErrorSnapshot> = read(&text);
                errors.iter().for_each(|it| seen.add(it.code));
            }
            Kind::Previews => {
                let previews: Vec<PreviewSnapshot> = read(&text);
                previews.iter().for_each(|it| seen.preview(it));
            }
        }
    }
    for (name, (found, all)) in &seen.0 {
        let all: BTreeSet<_> = all.iter().copied().collect();
        assert_eq!(*found, all, "{name}");
    }
    // A type that the walk never reaches would have no entry.
    assert_eq!(seen.0.len(), 28);
}
