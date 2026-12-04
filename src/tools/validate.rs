//! Shared rules for every backend, and the typed problems that the public checks return.
//! Attachments run the same checks and turn a problem into `Error::InvalidInput` with the
//! same text, so a host's pure check and a real launch never disagree.
use super::*;

/// The most bytes in an MCP server's name. Names use ASCII letters, digits, `_` and `-`.
pub const MAX_MCP_NAME_BYTES: usize = 64;
/// The most process arguments of one stdio MCP server.
pub const MAX_MCP_ARGS: usize = 128;
/// The most environment variables, or HTTP headers, of one MCP server. The same limit
/// applies to [`AgentTools::with_env`].
pub const MAX_NAMED_VALUES: usize = 64;
/// Tool environment names can't start with this, in any case. Codex launches use it for
/// HTTP header values.
pub const RESERVED_ENV_PREFIX: &str = "AGENT_LINK_MCP_";

/// Why tools break a rule that every backend shares. It holds no value, and its text is
/// fixed. The text is the one that attachments use in [`Error::InvalidInput`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ToolsProblem {
    /// The MCP server, by its position among the added servers, counting from 0. `None` for
    /// CLI tools, [`AgentTools::with_env`] and the whole set.
    pub server: Option<usize>,
    /// Which part breaks the rule.
    pub part: ToolPart,
    /// Which rule it breaks.
    pub rule: ToolRule,
    message: &'static str,
}

impl fmt::Display for ToolsProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message)
    }
}

impl std::error::Error for ToolsProblem {}

impl From<ToolsProblem> for Error {
    fn from(problem: ToolsProblem) -> Self {
        Error::InvalidInput(problem.message.into())
    }
}

/// The part of the tools that a [`ToolsProblem`] is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ToolPart {
    /// All of them together: how many there are, their total size, or a server's options
    /// for the other transport.
    Tools,
    /// A CLI tool.
    Cli,
    /// A server's environment, or the one from [`AgentTools::with_env`].
    Environment,
    /// A server's name.
    Name,
    /// A stdio server's program.
    Executable,
    /// An HTTP server's address.
    Url,
    /// A stdio server's arguments.
    Args,
    /// An HTTP server's headers.
    Headers,
}

/// The rule that a [`ToolsProblem`] breaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ToolRule {
    /// Over a count limit.
    TooMany,
    /// Over [`MAX_CONFIGURATION_BYTES`] in total.
    TooLarge,
    /// Text has a NUL character.
    Nul,
    /// A name, path or address doesn't have the required form.
    Invalid,
    /// A name is used twice. Environment names and headers ignore case.
    Duplicate,
    /// An environment name starts with [`RESERVED_ENV_PREFIX`].
    Reserved,
    /// A header value has a control character other than a tab.
    ControlCharacter,
    /// A CLI tool's description is blank.
    Blank,
    /// A stdio server has headers, or an HTTP server has arguments or an environment.
    WrongTransport,
}

pub(super) type Checked<T = ()> = std::result::Result<T, ToolsProblem>;

fn problem(
    server: Option<usize>,
    part: ToolPart,
    rule: ToolRule,
    message: &'static str,
) -> ToolsProblem {
    ToolsProblem {
        server,
        part,
        rule,
        message,
    }
}

impl McpServer {
    /// Checks this server alone against the rules that every backend shares, as an
    /// attachment would. It creates no files and starts nothing. A problem's `server` is
    /// `Some(0)`. Use [`AgentTools::check`] for a group, and
    /// [`AgentTools::check_backend`] for one backend's own rules.
    pub fn check(&self) -> std::result::Result<(), ToolsProblem> {
        let mut budget = Budget(0);
        self.validate(0, &mut budget, &mut BTreeSet::new())
    }

    /// `names` are the earlier servers' names. This one's is added.
    fn validate<'a>(
        &'a self,
        index: usize,
        budget: &mut Budget,
        names: &mut BTreeSet<&'a str>,
    ) -> Checked {
        let at = Some(index);
        if self.name.is_empty()
            || self.name.len() > MAX_MCP_NAME_BYTES
            || !self
                .name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        {
            return Err(problem(
                at,
                ToolPart::Name,
                ToolRule::Invalid,
                "MCP server name must contain 1..64 ASCII letters, digits, underscores or hyphens",
            ));
        }
        if !names.insert(&self.name) {
            return Err(problem(
                at,
                ToolPart::Name,
                ToolRule::Duplicate,
                "duplicate MCP server name",
            ));
        }
        budget.text(&self.name, at, ToolPart::Name)?;
        if self.args.len() > MAX_MCP_ARGS {
            return Err(problem(
                at,
                ToolPart::Args,
                ToolRule::TooMany,
                "too many MCP process arguments",
            ));
        }
        for arg in &self.args {
            budget.text(arg, at, ToolPart::Args)?;
        }
        pairs(&self.env, false, at, budget)?;
        pairs(&self.headers, true, at, budget)?;
        match &self.connection {
            Connection::Stdio(executable) => {
                budget.text(
                    path(executable, at, ToolPart::Executable)?,
                    at,
                    ToolPart::Executable,
                )?;
                if !self.headers.is_empty() {
                    return Err(problem(
                        at,
                        ToolPart::Tools,
                        ToolRule::WrongTransport,
                        "stdio MCP does not accept HTTP headers",
                    ));
                }
            }
            Connection::Http(url) => {
                budget.text(url, at, ToolPart::Url)?;
                http_url(url, at)?;
                if !self.env.is_empty() || !self.args.is_empty() {
                    return Err(problem(
                        at,
                        ToolPart::Tools,
                        ToolRule::WrongTransport,
                        "HTTP MCP does not accept process arguments or environment",
                    ));
                }
            }
        }
        Ok(())
    }
}

impl AgentTools {
    /// Checks every tool against the rules that every backend shares, as an attachment
    /// would: names, duplicate names, paths, addresses, counts and the total size. It
    /// creates no files, starts nothing and reads no environment. A host can use it to
    /// refuse settings before they're saved.
    pub fn check(&self) -> std::result::Result<(), ToolsProblem> {
        self.validate_shared()
    }

    pub(super) fn validate(&self) -> Result<()> {
        self.validate_shared().map_err(Error::from)
    }

    fn validate_shared(&self) -> Checked {
        if self.cli.len().saturating_add(self.servers.len()) > MAX_TOOLS {
            return Err(problem(
                None,
                ToolPart::Tools,
                ToolRule::TooMany,
                "too many application tools (maximum 64)",
            ));
        }
        let mut budget = Budget(0);
        pairs(&self.env, false, None, &mut budget)?;
        let mut cli_paths = BTreeSet::new();
        for cli in &self.cli {
            let executable = path(&cli.executable, None, ToolPart::Cli)?;
            if cli.executable.parent().is_some_and(|parent| {
                // EnvPolicy prepends the original directory verbatim. In particular,
                // Windows join_paths succeeds for semicolons by adding quotes, which
                // would be lost here. Require the encoded value to be unchanged.
                !std::env::join_paths(std::iter::once(parent))
                    .is_ok_and(|encoded| encoded == parent.as_os_str())
            }) {
                return Err(problem(
                    None,
                    ToolPart::Cli,
                    ToolRule::Invalid,
                    "CLI parent directory cannot be prepended to PATH without escaping",
                ));
            }
            budget.text(executable, None, ToolPart::Cli)?;
            budget.text(&cli.description, None, ToolPart::Cli)?;
            if cli.description.trim().is_empty() {
                return Err(problem(
                    None,
                    ToolPart::Cli,
                    ToolRule::Blank,
                    "CLI description must not be empty",
                ));
            }
            if !cli_paths.insert(executable) {
                return Err(problem(
                    None,
                    ToolPart::Cli,
                    ToolRule::Duplicate,
                    "duplicate CLI executable",
                ));
            }
        }
        let mut names = BTreeSet::new();
        for (index, server) in self.servers.iter().enumerate() {
            server.validate(index, &mut budget, &mut names)?;
        }
        Ok(())
    }
}

fn http_url(value: &str, at: Option<usize>) -> Checked {
    let rest = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"));
    // Keep restrictions on the original input: WHATWG parsing can discard whitespace,
    // repair a missing authority or erase empty userinfo. Backslashes in the authority
    // are also repaired to slashes, so do not let them bypass host validation.
    let allowed = rest.is_some_and(|s| {
        let authority = s.split(['/', '?']).next().unwrap_or("");
        !authority.is_empty() && !authority.contains(['@', '\\'])
    }) && !value.chars().any(|c| c.is_whitespace() || c.is_control())
        && !value.contains('#');
    // Validate host syntax (including bracketed IPv6) and a u16 port without DNS or
    // network access. Retain the original URL for rendering rather than normalizing it.
    if !allowed || !url::Url::parse(value).is_ok_and(|parsed| parsed.has_host()) {
        return Err(problem(
            at,
            ToolPart::Url,
            ToolRule::Invalid,
            "MCP URL must be an absolute http(s) URL with a valid host and port, without userinfo, whitespace or a fragment",
        ));
    }
    Ok(())
}

pub(super) fn path(path: &Path, at: Option<usize>, part: ToolPart) -> Checked<&str> {
    let invalid = |message| problem(at, part, ToolRule::Invalid, message);
    if !path.is_absolute() || path.file_name().is_none() {
        return Err(invalid("tool executable must be an absolute file path"));
    }
    let text = path
        .to_str()
        .ok_or_else(|| invalid("tool executable must be valid UTF-8"))?;
    if text.chars().any(char::is_control) {
        return Err(invalid("tool executable contains a control character"));
    }
    Ok(text)
}

/// Bytes of every name and value so far, against [`MAX_CONFIGURATION_BYTES`].
struct Budget(usize);
impl Budget {
    fn text(&mut self, value: &str, at: Option<usize>, part: ToolPart) -> Checked {
        self.0 = self.0.saturating_add(value.len());
        if self.0 > MAX_CONFIGURATION_BYTES {
            return Err(problem(
                at,
                ToolPart::Tools,
                ToolRule::TooLarge,
                "application tool configuration exceeds 64 KiB",
            ));
        }
        if value.contains('\0') {
            return Err(problem(
                at,
                part,
                ToolRule::Nul,
                "application tool configuration contains NUL",
            ));
        }
        Ok(())
    }
}

fn pairs(
    values: &[(String, String)],
    headers: bool,
    at: Option<usize>,
    budget: &mut Budget,
) -> Checked {
    let part = if headers {
        ToolPart::Headers
    } else {
        ToolPart::Environment
    };
    let fail = |rule, message| Err(problem(at, part, rule, message));
    if values.len() > MAX_NAMED_VALUES {
        return fail(
            ToolRule::TooMany,
            "too many tool environment variables or headers",
        );
    }
    let mut seen = BTreeSet::new();
    for (key, value) in values {
        budget.text(key, at, part)?;
        budget.text(value, at, part)?;
        let valid = if headers {
            key.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
        } else {
            key.bytes()
                .enumerate()
                .all(|(i, b)| b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit()))
        };
        if key.is_empty() || !valid {
            return fail(
                ToolRule::Invalid,
                "invalid tool environment variable or HTTP header name",
            );
        }
        if !headers && key.to_ascii_uppercase().starts_with(RESERVED_ENV_PREFIX) {
            return fail(
                ToolRule::Reserved,
                "tool environment uses a reserved prefix",
            );
        }
        if !seen.insert(key.to_ascii_uppercase()) {
            return fail(
                ToolRule::Duplicate,
                "duplicate tool environment variable or HTTP header",
            );
        }
        if headers && value.chars().any(|c| c.is_control() && c != '\t') {
            return fail(
                ToolRule::ControlCharacter,
                "HTTP header value contains a control character",
            );
        }
    }
    Ok(())
}
