//! Shared argument checks for settings edits and resolved launches.
use super::*;

pub(super) fn extra_args(
    driver: &DriverDescriptor,
    profile: &dyn AgentProfile,
    text: Option<&str>,
    requested: Option<Transport>,
) -> Result<Vec<String>, ArgumentProblem> {
    let words = split_words(text.unwrap_or_default())?;
    if words.is_empty() {
        return Ok(words);
    }
    for field in &driver.fields {
        if let FieldTarget::Argument { option } = &field.target {
            if words.iter().any(|word| {
                word == option
                    || word.strip_prefix(option).is_some_and(|tail| {
                        tail.starts_with('=') || (option.len() == 2 && !option.starts_with("--"))
                    })
            }) {
                return Err(ArgumentProblem::Reserved(option.clone()));
            }
        }
    }
    check_profile(driver, profile, &words)?;
    let mut available = driver
        .transports
        .iter()
        .filter(|(transport, support)| {
            support.extra_args && requested.is_none_or(|t| t == **transport)
        })
        .peekable();
    if available.peek().is_none() {
        return Err(ArgumentProblem::Unsupported);
    }
    // RPC and terminals with trailing operands must still be able to append options.
    // A saved separator must work on every transport that takes extra arguments.
    if words.iter().any(|word| word == "--")
        && !available.all(|(transport, _)| allows_separator(profile, *transport))
    {
        return Err(ArgumentProblem::Reserved("--".into()));
    }
    Ok(words)
}

/// RPC owns the end of its options. Terminals can accept a separator only when
/// the profile has no operands to keep after the operator's arguments.
fn allows_separator(profile: &dyn AgentProfile, transport: Transport) -> bool {
    if transport != Transport::Terminal {
        return false;
    }
    let plan = profile.launch(
        &agent_link::agent::Permissions::Unattended,
        &Default::default(),
        std::path::Path::new("."),
        agent_link::agent::ShellKind::native(),
    );
    profile.options_end(&plan.args) >= plan.args.len()
}

/// Check the changed line against the fields that each argument-taking transport uses.
pub(crate) fn check_extra_args_edit(
    driver: &DriverDescriptor,
    profile: &dyn AgentProfile,
    instance: &AgentInstanceConfig,
    text: Option<&str>,
) -> Result<(), ArgumentProblem> {
    let extra = extra_args(driver, profile, text, None)?;
    if extra.is_empty() {
        return Ok(());
    }
    for (&transport, support) in &driver.transports {
        if !support.extra_args {
            continue;
        }
        // A pre-existing field error must remain independently repairable.
        if let Ok(fields) = field_args(driver, profile, instance, transport) {
            check_combined(driver, profile, &fields, &extra)?;
        }
    }
    Ok(())
}

/// Check a changed argument field together with the saved extra arguments on each
/// transport that takes both. Only a conflict that needs this field is refused, so saved
/// extra arguments, fields or combinations that are already invalid stay independently
/// repairable.
pub(crate) fn check_field_edit(
    driver: &DriverDescriptor,
    profile: &dyn AgentProfile,
    instance: &AgentInstanceConfig,
    key: &str,
) -> Result<(), ArgumentProblem> {
    let mut fields = driver.fields.iter();
    let Some(field) = fields.find(|field| field.key == key) else {
        return Ok(());
    };
    if !matches!(field.target, FieldTarget::Argument { .. }) {
        return Ok(());
    }
    let Ok(extra) = extra_args(driver, profile, instance.extra_args.as_deref(), None) else {
        return Ok(());
    };
    if extra.is_empty() || active_field(instance, key).is_none() {
        return Ok(());
    }
    let mut without = instance.clone();
    without.driver_fields.remove(key);
    for (&transport, support) in &driver.transports {
        if !support.extra_args || !field.transports.contains(&transport) {
            continue;
        }
        // Resolution reports a field-only error by its key.
        let Ok(words) = field_args(driver, profile, instance, transport) else {
            continue;
        };
        let Err(problem) = check_combined(driver, profile, &words, &extra) else {
            continue;
        };
        let others = field_args(driver, profile, &without, transport);
        if others.is_ok_and(|others| check_combined(driver, profile, &others, &extra).is_ok()) {
            return Err(problem);
        }
    }
    Ok(())
}

/// Build registered argument fields in launch order and check their actual values.
pub(super) fn field_args(
    driver: &DriverDescriptor,
    profile: &dyn AgentProfile,
    instance: &AgentInstanceConfig,
    transport: Transport,
) -> Result<Vec<String>, ResolveError> {
    let mut words = Vec::new();
    let mut keys = Vec::new();
    for field in &driver.fields {
        let FieldTarget::Argument { option } = &field.target else {
            continue;
        };
        if !field.transports.contains(&transport) {
            continue;
        }
        let Some(StoredValue::Plain { value }) = active_field(instance, &field.key) else {
            continue;
        };
        // Resolution has already rejected invalid saved fields. During an edit,
        // they do not supply arguments or prevent repair of another setting.
        if !field.accepts(value) {
            continue;
        }
        let refused = || ResolveError::Field(field.key.clone());
        if value.as_str() == Some("--") && !allows_separator(profile, transport) {
            return Err(refused());
        }
        keys.push(&field.key);
        let start = words.len();
        words.push(option.clone());
        words.extend(value.as_str().map(String::from));
        profile
            .check_user_args(&words[start..])
            .map_err(|_| refused())?;
    }
    if keys.len() > 1 && profile.check_user_args(&words).is_err() {
        return Err(ResolveError::FieldCombination(
            keys.into_iter().cloned().collect(),
        ));
    }
    Ok(words)
}

pub(super) fn check_combined(
    driver: &DriverDescriptor,
    profile: &dyn AgentProfile,
    fields: &[String],
    extra: &[String],
) -> Result<(), ArgumentProblem> {
    if fields.is_empty() || extra.is_empty() {
        return Ok(());
    }
    let mut words = fields.to_vec();
    words.extend_from_slice(extra);
    check_profile(driver, profile, &words)
}

fn check_profile(
    driver: &DriverDescriptor,
    profile: &dyn AgentProfile,
    words: &[String],
) -> Result<(), ArgumentProblem> {
    profile.check_user_args(words).map_err(|error| {
        let detail = match error {
            agent_link::Error::ManagedArgument(name) => {
                return ArgumentProblem::Reserved(name.into());
            }
            agent_link::Error::InvalidInput(message) if driver.audited_argument_errors => message,
            _ => "the registered agent refuses these arguments".into(),
        };
        ArgumentProblem::Conflict(detail)
    })
}

/// Split an argv setting with POSIX quoting and escaping. This is data: a hash
/// is literal in every position and there are no expansions or shell commands.
fn split_words(text: &str) -> Result<Vec<String>, ArgumentProblem> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if q == c => quote = None,
            (None, '\'' | '"') => {
                started = true;
                quote = Some(c);
            }
            (None, ' ' | '\t' | '\n') => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            (None | Some('"'), '\\') => match chars.peek().copied() {
                Some('\n') => {
                    chars.next();
                }
                Some(next) if quote.is_none() || matches!(next, '$' | '`' | '"' | '\\') => {
                    chars.next();
                    word.push(next);
                    started = true;
                }
                _ => {
                    word.push('\\');
                    started = true;
                }
            },
            _ => {
                word.push(c);
                started = true;
            }
        }
    }
    if quote.is_some() {
        return Err(ArgumentProblem::Quoting);
    }
    if started {
        words.push(word);
    }
    Ok(words)
}
