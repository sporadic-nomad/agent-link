//! Checks of the operator's own arguments and variables, shared by the built-in profiles.
//!
//! [`ArgRules`] lists what one CLI must not be given and how it reads its command line.
//! The scanner follows those reading rules, because **skipping a word as another option's
//! value is safe only if the CLI skips it too**. Where that isn't known, it doesn't skip.
//! Errors contain only text from these tables, so they can't repeat what the operator typed.

use crate::{Error, Result};

/// How a CLI reads words that start with a dash.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Syntax {
    /// `--name value`, `--name=value`, `-n value`, `-nvalue`, `-n=value`, and one-letter
    /// switches joined in one word (`-vc`).
    Joined,
    /// Pi: a short option can have several letters (`-xt`), and nothing is joined.
    Whole,
    /// Go's `flag` package: one or two dashes mean the same, and nothing is joined.
    Go,
}

/// Which word after an option the CLI takes as the value the option needs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum NextWord {
    /// Any word. If it starts with a dash, the CLI can stop with an error instead.
    Any,
    /// Only a word that doesn't start with a dash. A dashed word is always an option.
    NotDashed,
    /// Not checked, so no word is skipped.
    Unknown,
}

/// What one CLI's extra arguments must not contain. Options include their dashes.
pub(super) struct ArgRules {
    pub(super) agent: &'static str,
    pub(super) syntax: Syntax,
    /// Options refused in every spelling, with or without a value.
    pub(super) refused: &'static [&'static str],
    /// Refused options that the CLI also looks for outside its normal parser, in every
    /// word, including the values of other options.
    pub(super) refused_anywhere: &'static [&'static str],
    /// Accepted options that always need a value. List one only if that is known: the word
    /// after it isn't checked. Options whose value is optional don't belong here.
    pub(super) value_options: &'static [&'static [&'static str]],
    pub(super) next_word: NextWord,
    /// Words that run a different command instead of the session the host manages.
    pub(super) subcommands: &'static [&'static str],
    /// What any other bare word sets, if the host manages that.
    pub(super) refused_operand: Option<&'static str>,
    pub(super) config: Option<&'static ConfigRules>,
}

/// Options that set config keys. Their values are checked too, and they always need one.
pub(super) struct ConfigRules {
    /// Options that take `key=value`.
    pub(super) set: &'static [&'static str],
    /// Options that take the name of a key under `features`.
    pub(super) features: &'static [&'static str],
    /// The only keys accepted, each with every key below it. There are too many others to
    /// list, some have old names, and they change between versions.
    pub(super) safe: &'static [&'static str],
    /// Keys refused by name, even below a safe one. Each includes every key below it and
    /// the tables above it, because setting a table sets its keys. A final `*` matches the
    /// rest of a top-level name.
    pub(super) refused: &'static [&'static str],
}

impl ArgRules {
    pub(super) fn check(&self, args: &[String]) -> Result<()> {
        // `--` never ends the checks: an option that isn't listed here could take it as a
        // value, and the CLI would then still read the options after it.
        for word in args {
            let name = word.split_once('=').map_or(word.as_str(), |(name, _)| name);
            if let Some(refused) = find(self.refused_anywhere, name) {
                return self.refuse(refused);
            }
        }
        let mut words = args.iter().map(String::as_str).peekable();
        while let Some(word) = words.next() {
            if word == "--" {
                continue;
            }
            if word == "-" || !word.starts_with('-') {
                // Some parsers still run a subcommand named after `--`. A word that could
                // be an unknown option's value is checked too.
                if let Some(conflict) = find(self.subcommands, word).or(self.refused_operand) {
                    return self.refuse(conflict);
                }
            } else if let Some((option, joined)) = self.option(word, words.peek().copied())? {
                let skips = match (self.next_word, words.peek()) {
                    (NextWord::Unknown, next) => next.is_none(),
                    (NextWord::NotDashed, Some(next)) => !next.starts_with('-'),
                    (NextWord::NotDashed | NextWord::Any, _) => true,
                };
                if joined.is_none() && !skips {
                    // The CLI may not take that word as the value, so check it too.
                    continue;
                }
                // Without its value, the option could take the host's next argument.
                let Some(value) = joined.or_else(|| words.next()) else {
                    return Err(Error::InvalidInput(format!(
                        "{} extra argument {option} needs a value",
                        self.agent
                    )));
                };
                self.check_value(option, value)?;
            }
        }
        Ok(())
    }

    /// Refuses `word` if it sets a refused option. Otherwise returns the option in it that
    /// is known to need a value, if there is one, with any value joined to it. `next` is
    /// the word after it.
    fn option<'a>(
        &self,
        word: &'a str,
        next: Option<&str>,
    ) -> Result<Option<(&'static str, Option<&'a str>)>> {
        let (name, value) = match word.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (word, None),
        };
        if self.syntax != Syntax::Joined || word.starts_with("--") {
            if let Some(refused) = self.find_option(self.refused, name) {
                return self.refuse(refused);
            }
            return Ok(self.needs_value(name).map(|option| (option, value)));
        }
        for (at, letter) in word.char_indices().skip(1).take_while(|(_, c)| *c != '=') {
            let name = format!("-{letter}");
            if let Some(refused) = self.find_option(self.refused, &name) {
                return self.refuse(refused);
            }
            if let Some(option) = self.needs_value(&name) {
                let rest = &word[at + letter.len_utf8()..];
                let value = rest.strip_prefix('=').unwrap_or(rest);
                let joined = (!rest.is_empty()).then_some(value);
                if at == 1 {
                    return Ok(Some((option, joined)));
                }
                // This may be part of an earlier letter's value, as `n` is in Claude's
                // `-dn`. Check the value it could have, but don't skip anything.
                if let Some(value) = joined.or(next) {
                    self.check_value(option, value)?;
                }
            }
        }
        Ok(None)
    }

    /// [`AgentProfile::options_end`](crate::agent::AgentProfile::options_end) for a CLI
    /// whose listed options take any next word as their value, even `--`.
    pub(super) fn options_end(&self, args: &[String]) -> usize {
        let mut at = 0;
        while let Some(word) = args.get(at).filter(|word| *word != "--") {
            // `needs_value` ignores dashes for Go, but a word without one is never an option.
            let takes_next = self.next_word == NextWord::Any
                && word.starts_with('-')
                && self.needs_value(word).is_some();
            at += if takes_next { 2 } else { 1 };
        }
        at.min(args.len())
    }

    fn needs_value(&self, name: &str) -> Option<&'static str> {
        let config = self.config.map_or([&[][..]; 2], |c| [c.set, c.features]);
        let lists = self.value_options.iter().copied().chain(config);
        lists
            .into_iter()
            .find_map(|options| self.find_option(options, name))
    }

    fn find_option(&self, options: &[&'static str], name: &str) -> Option<&'static str> {
        if self.syntax != Syntax::Go {
            return find(options, name);
        }
        let bare = |option: &str| option.trim_start_matches('-').to_owned();
        let name = bare(name);
        options.iter().copied().find(|option| bare(option) == name)
    }

    fn check_value(&self, option: &str, value: &str) -> Result<()> {
        let Some(config) = self.config else {
            return Ok(());
        };
        let key = if config.set.contains(&option) {
            value
                .split_once('=')
                .map_or(value, |(key, _)| key)
                .to_owned()
        } else if config.features.contains(&option) {
            format!("features.{value}")
        } else {
            return Ok(());
        };
        // Codex doesn't read quotes in a key. Ignoring them here only refuses more.
        let key: Vec<&str> = key
            .split('.')
            .map(|part| part.trim().trim_matches(['"', '\'']))
            .collect();
        let overlaps = |refused: &&str| match refused.strip_suffix('*') {
            Some(start) => key[0].starts_with(start),
            None => refused.split('.').zip(&key).all(|(a, b)| a == *b),
        };
        let is_safe = |safe: &&str| {
            let mut parts = key.iter();
            safe.split('.').all(|part| parts.next() == Some(&part))
        };
        match config.refused.iter().copied().find(overlaps) {
            Some(refused) => self.refuse(&format!("{option} {refused}")),
            None if config.safe.iter().any(is_safe) => Ok(()),
            None if key[0] == "features" => self.refuse(&format!("{option} features.*")),
            None => self.refuse(&format!("{option} with a key that isn't known to be safe")),
        }
    }

    /// `conflict` must come from the tables, never from the arguments.
    fn refuse<T>(&self, conflict: &str) -> Result<T> {
        Err(Error::InvalidInput(format!(
            "{} extra arguments cannot use {conflict}: it changes access, routing or \
             something the host manages",
            self.agent
        )))
    }
}

fn find(names: &[&'static str], name: &str) -> Option<&'static str> {
    names.iter().copied().find(|known| *known == name)
}

/// Every built-in's default config and login folders are in one of these, so moving one
/// moves them. They aren't login storage variables, because removing them would break
/// other programs.
const HOME_ENV: &[&str] = &["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"];

/// Refuses the config folder variable, the home folder and `managed` variables.
pub(super) fn check_env(
    agent: &str,
    name: &str,
    config_dir: Option<&'static str>,
    managed: &[&'static str],
) -> Result<()> {
    let same = |known: &&str| {
        // As in `EnvPolicy`: only Windows ignores case in variable names.
        if cfg!(windows) {
            known.eq_ignore_ascii_case(name)
        } else {
            *known == name
        }
    };
    let mut refused = config_dir.iter().chain(HOME_ENV).chain(managed).copied();
    match refused.find(same) {
        Some(known) => Err(Error::InvalidInput(format!(
            "the {agent} environment cannot set {known}: it changes access or something the \
             host manages"
        ))),
        None => Ok(()),
    }
}

/// A variable list followed by the AWS SDK's standard credential variables.
macro_rules! with_aws_keys {
    ($($name:literal),* $(,)?) => {
        &[
            $($name,)*
            "AWS_ACCESS_KEY_ID",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_SESSION_TOKEN",
            "AWS_BEARER_TOKEN_BEDROCK",
            "AWS_WEB_IDENTITY_TOKEN_FILE",
            "AWS_CONTAINER_AUTHORIZATION_TOKEN",
            "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE",
        ]
    };
}

/// A variable list followed by the AWS SDK's account, region, source and endpoint choices.
macro_rules! with_aws_routing {
    ($($name:literal),* $(,)?) => {
        &[
            $($name,)*
            "AWS_PROFILE",
            "AWS_REGION",
            "AWS_DEFAULT_REGION",
            "AWS_CONFIG_FILE",
            "AWS_SHARED_CREDENTIALS_FILE",
            "AWS_ROLE_ARN",
            "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
            "AWS_CONTAINER_CREDENTIALS_FULL_URI",
            "AWS_EC2_METADATA_SERVICE_ENDPOINT",
            "AWS_ENDPOINT_URL",
            "AWS_ENDPOINT_URL_BEDROCK",
            "AWS_ENDPOINT_URL_BEDROCK_RUNTIME",
            "AWS_ENDPOINT_URL_STS",
            "AWS_ENDPOINT_URL_SSO",
            "AWS_ENDPOINT_URL_SSO_OIDC",
            "AWS_ENDPOINT_URL_SIGNIN",
            "AWS_DEFAULT_PROFILE",
            "AWS_ACCOUNT_ID",
            "AWS_ROLE_SESSION_NAME",
            "AWS_LOGIN_CACHE_DIRECTORY",
            "AWS_IGNORE_CONFIGURED_ENDPOINT_URLS",
            "AWS_USE_FIPS_ENDPOINT",
            "AWS_USE_DUALSTACK_ENDPOINT",
        ]
    };
}

pub(super) use {with_aws_keys, with_aws_routing};
