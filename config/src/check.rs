//! The rules for the whole document. Loads, upgrades and saves all use [`to_json`], so a
//! release never refuses what it saved, if its drivers are the same.
//!
//! **Every rule here can lock saved settings.** Each one needs only the document and the
//! registered drivers, and never files, secrets or the app's environment. Rules that depend
//! on lists that can grow are in `driver_check.rs`.
//!
//! **Any change to a rule here, stricter or looser, needs a new schema version**, with an
//! upgrade step that can do nothing. After a looser rule without one, older releases would
//! lock valid settings as if they were damaged, instead of saying that they're newer.

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Component, Path};

use serde_json::Value;

use crate::driver::{DriverRegistry, Transport};
use crate::field::FieldDescriptor;
use crate::id::{InstanceId, MAX_DRIVER_ID, McpServerId, RoleId, is_id};
use crate::instance::{AgentInstanceConfig, NamedValue, StoredValue};
use crate::settings::{AgentSettings, McpServerConfig, McpTransport};

/// The most bytes in the saved document, as JSON.
pub const MAX_DOCUMENT_BYTES: usize = 1024 * 1024;

/// The most bytes in one piece of text. Any other value is measured as JSON without spaces.
pub const MAX_VALUE_BYTES: usize = 32 * 1024;

/// The most lists and objects that can be inside each other in one value. Documents that
/// are nested too deeply can't be read, so this leaves room for the rest of the document.
pub const MAX_VALUE_DEPTH: usize = 100;

/// The most instances in a document, including built-in ones.
pub const MAX_INSTANCES: usize = 100;

/// The most variables that one instance can set.
pub const MAX_ENVIRONMENT: usize = 100;

/// The most MCP servers in a document.
pub const MAX_MCP_SERVERS: usize = 64;

/// Why a document can't be used. It holds only valid IDs, and never a value.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{place}: {problem}")]
pub struct InvalidSettings {
    /// Where the problem is.
    pub place: SettingsPlace,
    /// What it is.
    pub problem: SettingsProblem,
}

/// Where a problem is. Fields have the names that they're saved with.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SettingsPlace {
    /// The document as a whole.
    Document,
    /// A role's instance.
    Role(RoleId),
    /// A field of an instance.
    Instance {
        /// The instance.
        id: InstanceId,
        /// The field.
        field: &'static str,
    },
    /// A field of an MCP server or its transport.
    McpServer {
        /// The server.
        id: McpServerId,
        /// The field.
        field: &'static str,
    },
}

impl fmt::Display for SettingsPlace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Document => f.write_str("the settings"),
            Self::Role(id) => write!(f, "the {id} role"),
            Self::Instance { id, field } => write!(f, "{field} of the {id} instance"),
            Self::McpServer { id, field } => write!(f, "{field} of the {id} MCP server"),
        }
    }
}

/// What's wrong. It never holds a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SettingsProblem {
    /// The document doesn't have the current schema version.
    #[error("the schema version isn't the current one")]
    SchemaVersion,
    /// The document or a value is over its size limit.
    #[error("it's too large")]
    TooLarge,
    /// A value has too many lists or objects inside each other.
    #[error("it's nested too deeply")]
    TooDeep,
    /// There are too many instances, MCP servers or variables.
    #[error("there are too many")]
    TooMany,
    /// An extra account has no config folder.
    #[error("it's required")]
    Missing,
    /// Optional text is blank instead of missing, or required text is blank.
    #[error("it can't be blank")]
    Blank,
    /// There's a NUL character.
    #[error("it can't contain NUL")]
    Nul,
    /// A header is on more than one line.
    #[error("it can't have more than one line")]
    LineBreak,
    /// A variable's name or a custom model is repeated.
    #[error("one is repeated")]
    Duplicate,
    /// A driver ID or a field's key isn't valid.
    #[error("an ID isn't valid")]
    InvalidId,
    /// An instance's ID must be its driver's, or an extra account's for that driver. An
    /// extra account can't have a registered driver's ID.
    #[error("the instance's ID doesn't match its driver")]
    WrongDriver,
    /// A variable's name isn't valid.
    #[error("a name must start with a letter or _, and contain only letters, digits and _")]
    InvalidName,
    /// A color isn't `#` and six hex digits.
    #[error("it must be # and six hex digits")]
    InvalidColor,
    /// A program has arguments, or isn't a name or an absolute path.
    #[error("it must be one executable name or an absolute path, without arguments")]
    InvalidProgram,
    /// A config folder isn't an absolute path, or is a filesystem root.
    #[error("it must be an absolute path to a folder that isn't a filesystem root")]
    InvalidFolder,
    /// Another instance of the same driver has this config folder.
    #[error("another instance of this agent uses the same folder")]
    SharedFolder,
    /// The app sets this variable itself.
    #[error("the app manages one of the variables")]
    ManagedVariable,
    /// A config folder was chosen, but the agent has no way to use it.
    #[error("this agent's config folder can't be chosen")]
    NoConfigDir,
    /// A variable or header isn't text or a secret.
    #[error("a value must be text")]
    NotText,
    /// A driver's field can't have this value.
    #[error("a field can't have this value")]
    NotAccepted,
    /// A secret field has a plain value.
    #[error("a secret can't be saved as a plain value")]
    PlainSecret,
    /// A field that isn't a secret has one.
    #[error("this field can't be a secret")]
    NotSecret,
    /// There's no such model option.
    #[error("there's no such model option")]
    UnknownOption,
    /// There's a model option, but no model.
    #[error("an option needs a model")]
    NeedsModel,
    /// The role's instance isn't in the document.
    #[error("its instance doesn't exist")]
    NoInstance,
    /// The role's instance can't run app sessions.
    #[error("its instance can't run app sessions")]
    NoAppSessions,
    /// The MCP server isn't in the document.
    #[error("an MCP server doesn't exist")]
    NoServer,
}

use SettingsProblem as Problem;

type Result<T = (), E = Problem> = std::result::Result<T, E>;

/// A problem in one of the fields of an instance or server.
type InField<T = ()> = Result<T, (&'static str, Problem)>;

/// Checks the whole document and returns the text to save. **Nothing else may create it.**
///
/// Not every registered driver needs an instance here, because a load adds missing ones
/// after this check. The text leaves out the instances in `left_out`, which must be
/// unchanged ones that the load added, and that no saved role uses.
pub(crate) fn to_json(
    settings: &AgentSettings,
    left_out: &BTreeSet<&InstanceId>,
    schema_version: u32,
    drivers: &DriverRegistry,
) -> Result<String, InvalidSettings> {
    let invalid = |place, problem| Err(InvalidSettings { place, problem });
    if settings.schema_version != schema_version {
        return invalid(SettingsPlace::Document, Problem::SchemaVersion);
    }
    let instances = settings.instances.len().saturating_sub(left_out.len());
    if instances > MAX_INSTANCES || settings.mcp_servers.len() > MAX_MCP_SERVERS {
        return invalid(SettingsPlace::Document, Problem::TooMany);
    }
    for (role, instance) in &settings.roles {
        if let Err(problem) = check_role(settings, instance, drivers) {
            return invalid(SettingsPlace::Role(role.clone()), problem);
        }
    }
    let mut folders = BTreeSet::new();
    for (id, instance) in &settings.instances {
        let mut checked = check_instance(settings, id, instance, drivers);
        // As paths, so a `/` at the end makes no difference. Changes also compare the real
        // folders.
        let folder = instance.config_dir.as_deref().map(Path::new);
        let is_new = folder.is_none_or(|folder| folders.insert((&instance.driver_id, folder)));
        if checked.is_ok() && !is_new {
            checked = Err(("config_dir", Problem::SharedFolder));
        }
        if let Err((field, problem)) = checked {
            let id = id.clone();
            return invalid(SettingsPlace::Instance { id, field }, problem);
        }
    }
    for (id, server) in &settings.mcp_servers {
        if let Err((field, problem)) = check_server(server) {
            let id = id.clone();
            return invalid(SettingsPlace::McpServer { id, field }, problem);
        }
    }
    // Only now is it safe to copy the settings. Before the checks, a value that's nested
    // too deeply could overflow the stack.
    let json = if left_out.is_empty() {
        serde_json::to_string(settings)
    } else {
        let mut saved = settings.clone();
        saved.instances.retain(|id, _| !left_out.contains(id));
        serde_json::to_string(&saved)
    };
    let json = json.expect("every key is text");
    if json.len() > MAX_DOCUMENT_BYTES {
        return invalid(SettingsPlace::Document, Problem::TooLarge);
    }
    Ok(json)
}

/// Checks a saved role, even if the host doesn't have it, so that it still works if the
/// host adds it again. A disabled instance or unknown driver is only a problem at launch.
fn check_role(settings: &AgentSettings, id: &InstanceId, drivers: &DriverRegistry) -> Result {
    let instance = settings.instances.get(id).ok_or(Problem::NoInstance)?;
    match instance.driver(drivers) {
        Some(driver) if driver.transport(Transport::AppSession).is_none() => {
            Err(Problem::NoAppSessions)
        }
        _ => Ok(()),
    }
}

fn check_instance(
    settings: &AgentSettings,
    id: &InstanceId,
    instance: &AgentInstanceConfig,
    drivers: &DriverRegistry,
) -> InField {
    let at = |field| move |problem| (field, problem);
    let driver = instance.driver(drivers);
    let is_account = is_account(id, &instance.driver_id, drivers).map_err(at("driver_id"))?;
    check_optional(&instance.display_name).map_err(at("display_name"))?;
    if let Some(color) = &instance.accent_color {
        check_color(color).map_err(at("accent_color"))?;
    }
    if let Some(program) = &instance.program {
        check_program(program).map_err(at("program"))?;
    }
    match &instance.config_dir {
        Some(folder) => check_folder(folder).map_err(at("config_dir"))?,
        None if is_account => return Err(("config_dir", Problem::Missing)),
        None => {}
    }
    check_optional(&instance.model).map_err(at("model"))?;
    check_model_options(instance).map_err(at("model_options"))?;
    check_custom_models(instance).map_err(at("custom_models"))?;
    check_optional(&instance.extra_args).map_err(at("extra_args"))?;
    if instance.environment.len() > MAX_ENVIRONMENT {
        return Err(("environment", Problem::TooMany));
    }
    let config_dir_env = driver.and_then(|driver| driver.config_dir_env.as_deref());
    check_environment(&instance.environment, config_dir_env).map_err(at("environment"))?;
    for (key, value) in &instance.driver_fields {
        let field = driver.and_then(|driver| driver.fields.iter().find(|it| it.key == *key));
        check_field(key, value, field).map_err(at("driver_fields"))?;
    }
    let mut servers = instance.disabled_mcp_servers.iter();
    if !servers.all(|server| settings.mcp_servers.contains_key(server)) {
        return Err(("disabled_mcp_servers", Problem::NoServer));
    }
    Ok(())
}

/// Whether this is an extra account, and not its driver's built-in instance. An account's
/// ID is its driver's ID, `_`, and 16 hex digits.
fn is_account(id: &InstanceId, driver_id: &str, drivers: &DriverRegistry) -> Result<bool> {
    if !is_id(driver_id) || driver_id.len() > MAX_DRIVER_ID {
        return Err(Problem::InvalidId);
    }
    if id.as_str() == driver_id {
        return Ok(false);
    }
    let rest = id.as_str().strip_prefix(driver_id);
    let has_account_id = rest
        .and_then(|rest| rest.strip_prefix('_'))
        .is_some_and(|hex| {
            hex.len() == 16 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        });
    // If a driver had this ID, its built-in instance would need it.
    if has_account_id && drivers.get(id.as_str()).is_none() {
        Ok(true)
    } else {
        Err(Problem::WrongDriver)
    }
}

/// Checks NUL and the size limit. The text can be blank.
fn check_value(text: &str) -> Result {
    if text.contains('\0') {
        return Err(Problem::Nul);
    }
    if text.len() > MAX_VALUE_BYTES {
        return Err(Problem::TooLarge);
    }
    Ok(())
}

/// Checks text that can't be blank.
fn check_text(text: &str) -> Result {
    if text.trim().is_empty() {
        // NUL isn't whitespace, so this hides no other problem.
        return Err(Problem::Blank);
    }
    check_value(text)
}

fn check_optional(text: &Option<String>) -> Result {
    text.as_deref().map_or(Ok(()), check_text)
}

/// The UI puts a color in its styles, so nothing else is allowed.
fn check_color(color: &str) -> Result {
    let digits = color.strip_prefix('#');
    let is_color = digits
        .is_some_and(|digits| digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit()));
    if is_color {
        Ok(())
    } else {
        Err(Problem::InvalidColor)
    }
}

/// The same rule as for launches in `agent-link`, with two more: a name can't have spaces,
/// because the rest would look like arguments, and a path can't end in a root or `..`. In a
/// path, any spaces are part of it, and launches never split it.
fn check_program(program: &str) -> Result {
    check_text(program)?;
    let path = Path::new(program);
    let mut parts = path.components();
    let is_name = matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(name)), None) if name == program
    ) && !program.contains(char::is_whitespace);
    let is_path = path.is_absolute() && path.file_name().is_some();
    let is_valid =
        (is_name || is_path) && !program.starts_with('-') && !program.contains(char::is_control);
    if is_valid {
        Ok(())
    } else {
        Err(Problem::InvalidProgram)
    }
}

/// Saved text never starts with `~`, because that's expanded first. Changes also look at
/// the folder itself.
fn check_folder(folder: &str) -> Result {
    check_text(folder)?;
    let path = Path::new(folder);
    if path.is_absolute() && path.parent().is_some() {
        Ok(())
    } else {
        Err(Problem::InvalidFolder)
    }
}

fn check_model_options(instance: &AgentInstanceConfig) -> Result {
    for (option, value) in &instance.model_options {
        if option != "effort" {
            return Err(Problem::UnknownOption);
        }
        check_text(value)?;
    }
    if instance.model.is_none() && !instance.model_options.is_empty() {
        return Err(Problem::NeedsModel);
    }
    Ok(())
}

fn check_custom_models(instance: &AgentInstanceConfig) -> Result {
    let mut models = BTreeSet::new();
    for model in &instance.custom_models {
        check_text(model)?;
        if !models.insert(model) {
            return Err(Problem::Duplicate);
        }
    }
    Ok(())
}

/// Two names are the same variable if they have the same key. As in `agent-link`'s
/// `EnvPolicy`, only Windows ignores case.
pub(crate) fn variable_key(name: &str) -> String {
    if cfg!(windows) {
        name.to_ascii_uppercase()
    } else {
        name.to_owned()
    }
}

/// Checks variables. `managed` is one that the app sets.
///
/// This doesn't use `check_name` from `agent-link` or the rules in `driver_check.rs`: their
/// lists can grow, and then a name that was saved earlier would lock settings.
fn check_environment(entries: &[NamedValue], managed: Option<&str>) -> Result {
    let managed = managed.map(variable_key);
    let mut names = BTreeSet::new();
    for entry in entries {
        if !is_variable(&entry.name) {
            return Err(Problem::InvalidName);
        }
        check_value(&entry.name)?;
        check_text_value(&entry.value)?;
        let name = variable_key(&entry.name);
        if managed.as_ref() == Some(&name) {
            return Err(Problem::ManagedVariable);
        }
        if !names.insert(name) {
            return Err(Problem::Duplicate);
        }
    }
    Ok(())
}

/// Whether `name` matches `^[A-Za-z_][A-Za-z0-9_]*$`.
fn is_variable(name: &str) -> bool {
    !name.starts_with(|c: char| c.is_ascii_digit())
        && !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Checks a variable's or header's value.
fn check_text_value(value: &StoredValue) -> Result {
    match value {
        StoredValue::Plain {
            value: Value::String(text),
        } => check_value(text),
        StoredValue::Plain { .. } => Err(Problem::NotText),
        StoredValue::Secret { .. } => Ok(()),
    }
}

/// Checks one of a driver's fields. `field` is `None` if this version doesn't know it or its
/// driver, and then it can have any value.
fn check_field(key: &str, value: &StoredValue, field: Option<&FieldDescriptor>) -> Result {
    if !is_id(key) {
        return Err(Problem::InvalidId);
    }
    match (value, field) {
        (StoredValue::Secret { .. }, Some(field)) if !field.secret => Err(Problem::NotSecret),
        (StoredValue::Secret { .. }, _) => Ok(()),
        (StoredValue::Plain { .. }, Some(field)) if field.secret => Err(Problem::PlainSecret),
        (StoredValue::Plain { value }, Some(field)) if !field.accepts(value) => {
            Err(Problem::NotAccepted)
        }
        (StoredValue::Plain { value }, _) => check_json(value),
    }
}

/// Checks NUL, nesting and the size limit in any JSON, including its keys. Nothing looks
/// deeper than the nesting limit, so a deeper value can't overflow the stack.
fn check_json(value: &Value) -> Result {
    /// `levels` is how many more lists and objects can be inside each other.
    fn check_inside(value: &Value, levels: usize) -> Result {
        let deeper = || levels.checked_sub(1).ok_or(Problem::TooDeep);
        match value {
            Value::String(text) if text.contains('\0') => Err(Problem::Nul),
            Value::Array(items) => {
                let levels = deeper()?;
                items.iter().try_for_each(|item| check_inside(item, levels))
            }
            Value::Object(map) => {
                let levels = deeper()?;
                map.iter().try_for_each(|(key, value)| {
                    if key.contains('\0') {
                        return Err(Problem::Nul);
                    }
                    check_inside(value, levels)
                })
            }
            _ => Ok(()),
        }
    }
    if let Value::String(text) = value {
        return check_value(text);
    }
    check_inside(value, MAX_VALUE_DEPTH)?;
    if value.to_string().len() > MAX_VALUE_BYTES {
        return Err(Problem::TooLarge);
    }
    Ok(())
}

/// Checks only this document's rules. `agent-link` has its own limits for MCP servers,
/// which must not be copied here.
fn check_server(server: &McpServerConfig) -> InField {
    let at = |field| move |problem| (field, problem);
    check_text(&server.display_name).map_err(at("display_name"))?;
    match &server.transport {
        McpTransport::Stdio {
            executable,
            args,
            environment,
        } => {
            check_text(executable).map_err(at("executable"))?;
            let mut args = args.iter();
            args.try_for_each(|arg| check_value(arg))
                .map_err(at("args"))?;
            check_environment(environment, None).map_err(at("environment"))
        }
        McpTransport::Http { url, headers } => {
            check_text(url).map_err(at("url"))?;
            let mut headers = headers.iter();
            headers.try_for_each(check_header).map_err(at("headers"))
        }
    }
}

fn check_header(header: &NamedValue) -> Result {
    check_text(&header.name)?;
    check_text_value(&header.value)?;
    let value = match &header.value {
        StoredValue::Plain { value } => value.as_str(),
        StoredValue::Secret { .. } => None,
    };
    let mut lines = value.into_iter().chain([header.name.as_str()]);
    if lines.any(|text| text.contains(['\r', '\n'])) {
        return Err(Problem::LineBreak);
    }
    Ok(())
}
