//! The rules for the whole document. Loads, upgrades and saves all use [`to_json`], so a
//! release never refuses what it saved.
//!
//! **Every rule here can lock saved settings, so each one needs only the document.** Nothing
//! here uses the registered drivers, files, secrets or the app's environment. A driver's own
//! rules are in `driver_check.rs`, and only affect that instance or role.
//!
//! **Any change to a rule here, stricter or looser, needs a new schema version**, with an
//! upgrade step that can do nothing. After a looser rule without one, older releases would
//! lock valid settings as if they were damaged, instead of saying that they're newer.

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Component, Path};

use serde_json::Value;

use crate::id::{InstanceId, MAX_DRIVER_ID, McpServerId, RoleId, account_driver, is_id};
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
    /// An instance as a whole, and not one of its fields.
    WholeInstance(InstanceId),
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
            Self::WholeInstance(id) => write!(f, "the {id} instance"),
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
    /// An instance's ID must be its driver's, or an extra account's for that driver.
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
    /// A variable or header isn't text or a secret.
    #[error("a value must be text")]
    NotText,
    /// The role's instance isn't in the document.
    #[error("its instance doesn't exist")]
    NoInstance,
    /// The MCP server isn't in the document.
    #[error("an MCP server doesn't exist")]
    NoServer,
    /// An MCP server's name isn't one that agents accept.
    #[error("it must have 1 to 64 ASCII letters, digits, _ or -")]
    InvalidServerName,
    /// An MCP server's address isn't an http or https URL with a valid host, or has
    /// spaces, a user name or a fragment.
    #[error("it must be an http or https URL with a host, and no spaces, user or fragment")]
    InvalidUrl,
    /// An MCP server's variable has a name that's reserved for launches.
    #[error("this name is reserved")]
    Reserved,
    /// A header has a control character.
    #[error("it can't have control characters")]
    ControlCharacter,
    /// An MCP server breaks another of `agent-link`'s shared limits.
    #[error("it breaks agent-link's MCP limits")]
    McpLimit,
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
) -> Result<String, InvalidSettings> {
    let invalid = |place, problem| Err(InvalidSettings { place, problem });
    if settings.schema_version != schema_version {
        return invalid(SettingsPlace::Document, Problem::SchemaVersion);
    }
    let instances = settings.instances.len().saturating_sub(left_out.len());
    if instances > MAX_INSTANCES || settings.mcp_servers.len() > MAX_MCP_SERVERS {
        return invalid(SettingsPlace::Document, Problem::TooMany);
    }
    // Including saved roles that the host doesn't have, so that they still work if it adds
    // them again.
    for (role, instance) in &settings.roles {
        if !settings.instances.contains_key(instance) {
            return invalid(SettingsPlace::Role(role.clone()), Problem::NoInstance);
        }
    }
    let mut folders = BTreeSet::new();
    for (id, instance) in &settings.instances {
        let mut checked = check_instance(settings, id, instance);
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
    // Then `agent-link`'s limits for all of them together, without secret values.
    crate::mcp::check_shared(settings, &Default::default())?;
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

fn check_instance(
    settings: &AgentSettings,
    id: &InstanceId,
    instance: &AgentInstanceConfig,
) -> InField {
    let at = |field| move |problem| (field, problem);
    let is_account = is_account(id, &instance.driver_id).map_err(at("driver_id"))?;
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
    if let Some(choice) = &instance.model_choice {
        check_text(&choice.model).map_err(at("model_choice"))?;
        check_optional(&choice.effort).map_err(at("model_choice"))?;
    }
    check_custom_models(instance).map_err(at("custom_models"))?;
    check_optional(&instance.extra_args).map_err(at("extra_args"))?;
    if instance.environment.len() > MAX_ENVIRONMENT {
        return Err(("environment", Problem::TooMany));
    }
    check_environment(&instance.environment).map_err(at("environment"))?;
    for (key, value) in &instance.driver_fields {
        check_field(key, value).map_err(at("driver_fields"))?;
    }
    let mut servers = instance.disabled_mcp_servers.iter();
    if !servers.all(|server| settings.mcp_servers.contains_key(server)) {
        return Err(("disabled_mcp_servers", Problem::NoServer));
    }
    Ok(())
}

/// Whether this is an extra account, and not its driver's built-in instance. The driver
/// doesn't have to be registered.
fn is_account(id: &InstanceId, driver_id: &str) -> Result<bool> {
    if !is_id(driver_id) || driver_id.len() > MAX_DRIVER_ID {
        Err(Problem::InvalidId)
    } else if id.as_str() == driver_id {
        Ok(false)
    } else if account_driver(id.as_str()) == Some(driver_id) {
        Ok(true)
    } else {
        Err(Problem::WrongDriver)
    }
}

/// Checks NUL and the size limit. The text can be blank.
pub(crate) fn check_value(text: &str) -> Result {
    if text.contains('\0') {
        return Err(Problem::Nul);
    }
    if text.len() > MAX_VALUE_BYTES {
        return Err(Problem::TooLarge);
    }
    Ok(())
}

/// Checks text that can't be blank.
pub(crate) fn check_text(text: &str) -> Result {
    if text.trim().is_empty() {
        // NUL isn't whitespace, so this hides no other problem.
        return Err(Problem::Blank);
    }
    check_value(text)
}

pub(crate) fn check_optional(text: &Option<String>) -> Result {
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

/// Checks variables. This doesn't use `check_name` from `agent-link`: its list can grow, and
/// then a name that was saved earlier would lock settings.
fn check_environment(entries: &[NamedValue]) -> Result {
    let mut names = BTreeSet::new();
    for entry in entries {
        if !is_variable(&entry.name) {
            return Err(Problem::InvalidName);
        }
        check_value(&entry.name)?;
        check_text_value(&entry.value)?;
        if !names.insert(variable_key(&entry.name)) {
            return Err(Problem::Duplicate);
        }
    }
    Ok(())
}

/// Whether `name` matches `^[A-Za-z_][A-Za-z0-9_]*$`.
pub(crate) fn is_variable(name: &str) -> bool {
    !name.starts_with(|c: char| c.is_ascii_digit())
        && !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Checks a variable's or header's value.
fn check_text_value(value: &StoredValue) -> Result {
    match value {
        StoredValue::Plain { value } => check_text_json(value),
        StoredValue::Secret { .. } => Ok(()),
    }
}

/// Checks a variable's or header's value, even one that will be a secret.
pub(crate) fn check_text_json(value: &Value) -> Result {
    match value {
        Value::String(text) => check_value(text),
        _ => Err(Problem::NotText),
    }
}

/// Checks one of a driver's fields, whether or not this version knows it.
fn check_field(key: &str, value: &StoredValue) -> Result {
    if !is_id(key) {
        return Err(Problem::InvalidId);
    }
    match value {
        StoredValue::Plain { value } => check_json(value),
        StoredValue::Secret { .. } => Ok(()),
    }
}

/// Checks NUL, nesting and the size limit in any JSON, including its keys. Nothing looks
/// deeper than the nesting limit, so a deeper value can't overflow the stack.
pub(crate) fn check_json(value: &Value) -> Result {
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

/// Checks this document's own rules for one server. `agent-link`'s shared limits for all
/// servers come after these, in `mcp::check_shared`, and must never be copied here.
pub(crate) fn check_server(server: &McpServerConfig) -> InField {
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
            check_environment(environment).map_err(at("environment"))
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
