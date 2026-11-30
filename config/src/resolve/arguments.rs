//! Shared argument checks for settings edits and resolved launches.
use super::*;

pub(crate) fn extra_args(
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
        && !available.all(|(transport, _)| {
            if *transport != Transport::Terminal {
                return false;
            }
            let plan = profile.launch(
                &Default::default(),
                &Default::default(),
                std::path::Path::new("."),
                agent_link::agent::ShellKind::native(),
            );
            profile.options_end(&plan.args) >= plan.args.len()
        })
    {
        return Err(ArgumentProblem::Reserved("--".into()));
    }
    Ok(words)
}

pub(super) fn check_profile(
    driver: &DriverDescriptor,
    profile: &dyn AgentProfile,
    words: &[String],
) -> Result<(), ArgumentProblem> {
    profile.check_user_args(words).map_err(|error| {
        let detail = match error {
            agent_link::Error::ManagedArgument(name) => {
                return ArgumentProblem::Reserved(name.into());
            }
            agent_link::Error::InvalidInput(message) if driver.builtin => message,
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
