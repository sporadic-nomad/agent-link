//! A driver's own settings, as form fields that any UI can show without knowing the driver.

use std::collections::{BTreeMap, BTreeSet};

use agent_link::agent::AgentProfile;
use agent_link::final_env::check_name;
use serde::Serialize;
use serde_json::Value;

use crate::driver::{Transport, TransportSupport};
use crate::id::is_id;

/// What a text field accepts. Nothing accepts blank text or NUL characters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum TextFormat {
    /// Any text.
    #[default]
    Any,
    /// A whole number, saved as text in plain digits: no sign, spaces or leading zeros.
    Integer {
        /// The lowest number accepted.
        min: u64,
        /// The highest number accepted.
        max: u64,
    },
}

/// One choice in a [select](FieldControl::Select).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SelectOption {
    /// The value that is saved and used.
    pub value: String,
    /// Its name for people.
    pub label: String,
}

impl SelectOption {
    /// A choice that saves `value` and is shown as `label`.
    pub fn new(value: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
        }
    }
}

/// How a field is edited, and which values it can have.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum FieldControl {
    /// Text in this format.
    Text {
        /// What it accepts.
        format: TextFormat,
        /// An example to show while the field is blank.
        placeholder: Option<String>,
    },
    /// Hidden text. It's always a secret.
    Password,
    /// One of a fixed list of choices.
    Select {
        /// At least one choice, each with a different value.
        options: Vec<SelectOption>,
    },
    /// `true` or `false`. `false` adds nothing to a launch.
    Switch,
}

/// Where a launch puts a field's value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum FieldTarget {
    /// The option, then the value as a separate argument. A switch that's on adds only the
    /// option. Never for a secret, because other processes can see arguments.
    Argument {
        /// The option with its dashes, such as `--limit`.
        option: String,
    },
    /// A variable set to the value, or to `1` for a switch that's on.
    Environment {
        /// The variable's name.
        name: String,
    },
}

impl FieldTarget {
    /// An [`Argument`](Self::Argument).
    pub fn argument(option: impl Into<String>) -> Self {
        Self::Argument {
            option: option.into(),
        }
    }

    /// An [`Environment`](Self::Environment) variable.
    pub fn environment(name: impl Into<String>) -> Self {
        Self::Environment { name: name.into() }
    }
}

/// Shows a field only while another one has one of these values. A blank field counts as
/// having its default, if there is one, so a blank switch counts as off.
///
/// **This only affects the form.** Saved values are always used, so a field that has one
/// must stay visible, and then it can be cleared.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct VisibilityRule {
    /// The other field's key. It must be a select or a switch, and rules can't form a loop.
    pub field: String,
    /// The values that show this field. The other field must be able to have each one.
    pub values: Vec<Value>,
}

/// One setting that only some drivers have. **A blank field adds nothing to a launch.**
///
/// While a driver has a field, its target and [`reserved_env`](Self::reserved_env) can't
/// also be set as ordinary arguments or variables, so each setting is in one place.
///
/// Build one with a constructor and the `with_*` methods. The fields are checked when their
/// driver is [registered](crate::DriverRegistry::register).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct FieldDescriptor {
    /// Its ID in saved settings. It must be unique in its driver, and never change.
    pub key: String,
    /// Its name for people.
    pub label: String,
    /// A short explanation.
    pub description: Option<String>,
    /// How it's edited.
    pub control: FieldControl,
    /// Where its value goes.
    pub target: FieldTarget,
    /// What the agent itself does while the field is blank. **It's only shown, never used
    /// in a launch.** A secret can't have one. A switch's is always `false`, and
    /// registration sets it if it's missing.
    pub default: Option<Value>,
    /// When to show it. `None` means always.
    pub visible_when: Option<VisibilityRule>,
    /// Whether its value is kept in the secret store and never returned.
    pub secret: bool,
    /// Whether it chooses where requests go, or as whom, so changing it needs a new
    /// conversation. Registration also sets this if the profile lists the target or a
    /// reserved variable in [`routing_env`](AgentProfile::routing_env).
    pub routing: bool,
    /// Other variables that change the same setting. If one of them can hold a key
    /// ([`api_key_env`](AgentProfile::api_key_env)), the field must be a secret.
    pub reserved_env: Vec<String>,
    /// The launches that can apply it. Registration sets this, and refuses a field that
    /// none can apply. An argument needs a transport with
    /// [extra arguments](TransportSupport::extra_args).
    pub transports: BTreeSet<Transport>,
}

impl FieldDescriptor {
    fn new(
        key: impl Into<String>,
        label: impl Into<String>,
        target: FieldTarget,
        control: FieldControl,
    ) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
            description: None,
            secret: control == FieldControl::Password,
            control,
            target,
            default: None,
            visible_when: None,
            routing: false,
            reserved_env: Vec::new(),
            transports: BTreeSet::new(),
        }
    }

    /// A text field that accepts any text.
    pub fn text(key: impl Into<String>, label: impl Into<String>, target: FieldTarget) -> Self {
        let control = FieldControl::Text {
            format: TextFormat::Any,
            placeholder: None,
        };
        Self::new(key, label, target, control)
    }

    /// A text field that accepts a whole number from `min` to `max`.
    pub fn integer(
        key: impl Into<String>,
        label: impl Into<String>,
        target: FieldTarget,
        min: u64,
        max: u64,
    ) -> Self {
        let control = FieldControl::Text {
            format: TextFormat::Integer { min, max },
            placeholder: None,
        };
        Self::new(key, label, target, control)
    }

    /// A password field, which is always a secret.
    pub fn password(key: impl Into<String>, label: impl Into<String>, target: FieldTarget) -> Self {
        Self::new(key, label, target, FieldControl::Password)
    }

    /// A choice between `options`.
    pub fn select(
        key: impl Into<String>,
        label: impl Into<String>,
        target: FieldTarget,
        options: impl IntoIterator<Item = SelectOption>,
    ) -> Self {
        let options = options.into_iter().collect();
        Self::new(key, label, target, FieldControl::Select { options })
    }

    /// An on/off switch.
    pub fn switch(key: impl Into<String>, label: impl Into<String>, target: FieldTarget) -> Self {
        Self::new(key, label, target, FieldControl::Switch)
    }

    /// Sets [`description`](Self::description).
    #[must_use]
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Sets a text field's placeholder. Other controls have none, so they don't change.
    #[must_use]
    pub fn with_placeholder(mut self, text: impl Into<String>) -> Self {
        if let FieldControl::Text { placeholder, .. } = &mut self.control {
            *placeholder = Some(text.into());
        }
        self
    }

    /// Sets [`default`](Self::default).
    #[must_use]
    pub fn with_default(mut self, default: impl Into<Value>) -> Self {
        self.default = Some(default.into());
        self
    }

    /// Sets [`visible_when`](Self::visible_when).
    #[must_use]
    pub fn visible_when(
        mut self,
        field: impl Into<String>,
        values: impl IntoIterator<Item = impl Into<Value>>,
    ) -> Self {
        self.visible_when = Some(VisibilityRule {
            field: field.into(),
            values: values.into_iter().map(Into::into).collect(),
        });
        self
    }

    /// Makes a text field a [`secret`](Self::secret).
    #[must_use]
    pub fn secret(mut self) -> Self {
        self.secret = true;
        self
    }

    /// Sets [`routing`](Self::routing).
    #[must_use]
    pub fn routing(mut self) -> Self {
        self.routing = true;
        self
    }

    /// Sets [`reserved_env`](Self::reserved_env), replacing any already set.
    #[must_use]
    pub fn reserving_env(mut self, names: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.reserved_env = names.into_iter().map(Into::into).collect();
        self
    }

    /// Whether the field can have this value. **Blank text isn't a value**: a blank field
    /// has nothing saved. This doesn't check the size limits of saved settings.
    pub fn accepts(&self, value: &Value) -> bool {
        match (&self.control, value) {
            (FieldControl::Switch, Value::Bool(_)) => true,
            (FieldControl::Select { options }, Value::String(text)) => {
                options.iter().any(|option| option.value == *text)
            }
            (FieldControl::Password, Value::String(text)) => is_value(text),
            (FieldControl::Text { format, .. }, Value::String(text)) => {
                is_value(text)
                    && match *format {
                        TextFormat::Any => true,
                        // Writing it back finds signs and leading zeros, which `parse` allows.
                        TextFormat::Integer { min, max } => text
                            .parse::<u64>()
                            .is_ok_and(|n| (min..=max).contains(&n) && n.to_string() == *text),
                    }
            }
            _ => false,
        }
    }

    /// Checks everything that doesn't depend on the other fields.
    fn check(
        &self,
        profile: &dyn AgentProfile,
        launch_env: &BTreeSet<String>,
    ) -> Result<(), FieldProblem> {
        if !is_id(&self.key) {
            return Err(FieldProblem::InvalidKey);
        }
        if self.label.trim().is_empty() {
            return Err(FieldProblem::BlankLabel);
        }
        if !self.has_valid_control() {
            return Err(FieldProblem::InvalidControl);
        }
        if !self.has_valid_secrecy(profile) {
            return Err(FieldProblem::InvalidSecret);
        }
        let valid_default = self.default.as_ref().is_none_or(|default| {
            let is_on = self.control == FieldControl::Switch && *default == Value::Bool(true);
            self.accepts(default) && !is_on
        });
        if !valid_default {
            return Err(FieldProblem::InvalidDefault);
        }
        self.check_target(profile, launch_env)
    }

    fn has_valid_control(&self) -> bool {
        match &self.control {
            FieldControl::Text {
                format: TextFormat::Integer { min, max },
                ..
            } => min <= max,
            FieldControl::Select { options } => {
                let values: BTreeSet<_> = options.iter().map(|option| &option.value).collect();
                !options.is_empty()
                    && values.len() == options.len()
                    && options
                        .iter()
                        .all(|option| is_value(&option.value) && !option.label.trim().is_empty())
            }
            FieldControl::Text { .. } | FieldControl::Password | FieldControl::Switch => true,
        }
    }

    fn has_valid_secrecy(&self, profile: &dyn AgentProfile) -> bool {
        // A field changes the same setting as the variables it reserves.
        let sets_a_key = |name| lists(profile.api_key_env(), name);
        if !self.secret && self.env_names().any(sets_a_key) {
            return false;
        }
        match (&self.control, &self.target) {
            (FieldControl::Password, _) if !self.secret => false,
            (FieldControl::Select { .. } | FieldControl::Switch, _) if self.secret => false,
            (_, FieldTarget::Argument { .. }) => !self.secret,
            (_, FieldTarget::Environment { .. }) => !self.secret || self.default.is_none(),
        }
    }

    fn check_target(
        &self,
        profile: &dyn AgentProfile,
        launch_env: &BTreeSet<String>,
    ) -> Result<(), FieldProblem> {
        if self.env_names().any(|name| check_name(name).is_err()) {
            return Err(FieldProblem::InvalidTarget);
        }
        let allowed = match &self.target {
            FieldTarget::Argument { option } if !is_option(option) => {
                return Err(FieldProblem::InvalidTarget);
            }
            FieldTarget::Argument { option } => {
                let accepts = |value: Option<&str>| {
                    let words = [Some(option.as_str()), value];
                    let words: Vec<_> = words.into_iter().flatten().map(String::from).collect();
                    profile.check_user_args(&words).is_ok()
                };
                match &self.control {
                    FieldControl::Switch => accepts(None),
                    FieldControl::Select { options } => options
                        .iter()
                        .all(|option| accepts(Some(option.value.as_str()))),
                    FieldControl::Text {
                        format: TextFormat::Integer { min, .. },
                        ..
                    } => accepts(Some(min.to_string().as_str())),
                    // Any text is possible here, so launches must check the real value.
                    FieldControl::Text { .. } | FieldControl::Password => accepts(Some("value")),
                }
            }
            FieldTarget::Environment { name } => {
                // A launch's own variables replace the host's, so the value would be lost.
                let launch_env: Vec<_> = launch_env.iter().map(String::as_str).collect();
                !name.eq_ignore_ascii_case("PATH")
                    && !lists(HOME_ENV, name)
                    && !lists(&launch_env, name)
                    && !lists(profile.config_dir_env().as_slice(), name)
                    && !lists(profile.login_storage_env(), name)
                    && profile.check_user_env(name).is_ok()
            }
        };
        if allowed {
            Ok(())
        } else {
            Err(FieldProblem::ManagedTarget)
        }
    }

    /// Every variable that belongs to this field.
    pub(crate) fn env_names(&self) -> impl Iterator<Item = &str> {
        let target = match &self.target {
            FieldTarget::Environment { name } => Some(name),
            FieldTarget::Argument { .. } => None,
        };
        target
            .into_iter()
            .chain(&self.reserved_env)
            .map(String::as_str)
    }
}

/// What's wrong with a field. It never holds the host's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum FieldProblem {
    /// The key isn't a valid ID.
    #[error("its key isn't a valid ID")]
    InvalidKey,
    /// The label is blank.
    #[error("its label is blank")]
    BlankLabel,
    /// A select has no choices, repeats one, or has a blank value or label. Or a number's
    /// lowest value is above its highest.
    #[error("its choices or limits aren't valid")]
    InvalidControl,
    /// A password isn't a secret, a select or switch is one, a secret has a default or goes
    /// in an argument, or a variable for a key isn't a secret.
    #[error("what it keeps secret doesn't match its control, default or target")]
    InvalidSecret,
    /// The field can't have this default.
    #[error("its default isn't valid")]
    InvalidDefault,
    /// The option isn't valid, or a shell can't keep one of the variables.
    #[error("its argument or one of its variables isn't valid")]
    InvalidTarget,
    /// The profile refuses the target, the launch always sets it, or the app manages it,
    /// such as `PATH`, the home folder, the config folder and where logins are kept.
    #[error("the app manages its argument or variable")]
    ManagedTarget,
    /// An earlier field has this key.
    #[error("an earlier field has the same key")]
    DuplicateKey,
    /// This field or an earlier one already uses the argument or one of the variables. Case
    /// doesn't matter in variable names, because Windows ignores it.
    #[error("its argument or one of its variables is already used")]
    DuplicateTarget,
    /// No available transport can apply it.
    #[error("no available transport can apply it")]
    NoTransport,
    /// The other field is missing, has no fixed values or can't have one of these. Or there
    /// are no values, one is repeated, or the rules form a loop.
    #[error("its visibility rule isn't valid")]
    InvalidVisibility,
}

/// Checks a driver's fields, then sets what its profile and transports decide. An error
/// comes with the field's index. `launch_env` has the variables that launches always set.
pub(crate) fn prepare(
    profile: &dyn AgentProfile,
    transports: &BTreeMap<Transport, TransportSupport>,
    launch_env: &BTreeSet<String>,
    fields: &mut [FieldDescriptor],
) -> Result<(), (usize, FieldProblem)> {
    let mut keys = BTreeSet::new();
    let mut options = BTreeSet::new();
    let mut names = BTreeSet::new();
    for (at, field) in fields.iter().enumerate() {
        let checked = field.check(profile, launch_env);
        checked.map_err(|problem| (at, problem))?;
        if !keys.insert(&field.key) {
            return Err((at, FieldProblem::DuplicateKey));
        }
        let new_option = match &field.target {
            FieldTarget::Argument { option } => options.insert(option),
            FieldTarget::Environment { .. } => true,
        };
        let mut env_names = field.env_names().map(str::to_ascii_uppercase);
        if !new_option || !env_names.all(|name| names.insert(name)) {
            return Err((at, FieldProblem::DuplicateTarget));
        }
    }
    if let Some(at) = (0..fields.len()).find(|at| !has_valid_visibility(fields, *at)) {
        return Err((at, FieldProblem::InvalidVisibility));
    }
    for (at, field) in fields.iter_mut().enumerate() {
        let sets_routing = |name| lists(profile.routing_env(), name);
        let is_routing = field.env_names().any(sets_routing);
        field.routing |= is_routing;
        if field.control == FieldControl::Switch {
            field.default = Some(Value::Bool(false));
        }
        let is_argument = matches!(field.target, FieldTarget::Argument { .. });
        field.transports = transports
            .iter()
            .filter(|(_, support)| support.extra_args || !is_argument)
            .map(|(transport, _)| *transport)
            .collect();
        if field.transports.is_empty() {
            return Err((at, FieldProblem::NoTransport));
        }
    }
    Ok(())
}

/// Variables that no field can set. Every launch uses one exact `PATH`, and moving the home
/// or app data folders can move logins. Built-in profiles refuse those folders too.
pub(crate) const HOME_ENV: &[&str] = &["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"];

/// Checks one field's rule, and that following the rules from there reaches an end.
fn has_valid_visibility(fields: &[FieldDescriptor], at: usize) -> bool {
    let shown_by = |rule: &VisibilityRule| fields.iter().find(|field| field.key == rule.field);
    let mut current = &fields[at];
    if let Some(rule) = &current.visible_when {
        let values = &rule.values;
        let valid = shown_by(rule).is_some_and(|other| {
            let has_fixed_values = matches!(
                other.control,
                FieldControl::Select { .. } | FieldControl::Switch
            );
            has_fixed_values && values.iter().all(|value| other.accepts(value))
        });
        let repeats = (1..values.len()).any(|i| values[..i].contains(&values[i]));
        if !valid || values.is_empty() || repeats {
            return false;
        }
    }
    // A chain without a loop has fewer steps than there are fields. If it ends at a missing
    // field, that rule's own check fails.
    for _ in 0..fields.len() {
        match current.visible_when.as_ref().and_then(shown_by) {
            Some(next) => current = next,
            None => return true,
        }
    }
    false
}

fn is_value(text: &str) -> bool {
    !text.trim().is_empty() && !text.contains('\0')
}

/// Whether `option` is a name with its dashes and nothing else. A digit can't come first,
/// because some CLIs read `-1` as a number.
fn is_option(option: &str) -> bool {
    let name = option
        .strip_prefix("--")
        .or_else(|| option.strip_prefix('-'));
    name.is_some_and(|name| {
        name.starts_with(|c: char| c.is_ascii_alphabetic())
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    })
}

/// Ignores case on every platform, so that a field isn't valid on only some of them.
fn lists(names: &[&str], name: &str) -> bool {
    names.iter().any(|known| known.eq_ignore_ascii_case(name))
}
