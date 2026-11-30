//! [`LaunchPlan`]: the argv and env that start an agent, and [`ShellKind`]: how that argv
//! is typed into the PTY's shell as one command line (quoting, line terminator).
//! [`DirectLaunchBuilder`] builds a plan to run without a shell. The checks it shares with
//! RPC launches are here too.

use std::ffi::OsStr;
use std::fmt;
use std::path::{Component, Path};

use super::{AgentProfile, Permissions, TrustPolicy};
use crate::env::EnvPolicy;
use crate::{Error, Result};

/// The shell a launch line is typed into.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ShellKind {
    /// sh, bash and zsh: POSIX single-quote quoting.
    Posix,
    /// fish: single quotes with escapes for backslashes and apostrophes.
    Fish,
    /// Windows `cmd.exe` (under ConPTY): double-quote quoting by the MSVC argv rules.
    Cmd,
}

// Canonical input must also accommodate the terminating newline. Use the POSIX
// minimum (255 including the delimiter) on targets without a known larger PTY limit.
const POSIX_COMMAND_BYTES: usize = if cfg!(any(target_os = "linux", target_os = "android")) {
    4095
} else if cfg!(target_vendor = "apple") {
    1023
} else {
    254
};
const CMD_COMMAND_UNITS: usize = 8191;

impl ShellKind {
    /// The platform's default quoting convention, without looking up the user's shell:
    /// [`Cmd`](Self::Cmd) on Windows and [`Posix`](Self::Posix) elsewhere.
    pub fn native() -> Self {
        if cfg!(windows) {
            ShellKind::Cmd
        } else {
            ShellKind::Posix
        }
    }

    pub(crate) fn for_unix_shell(program: &Path) -> Self {
        if program.file_name() == Some(OsStr::new("fish")) {
            Self::Fish
        } else {
            Self::Posix
        }
    }

    /// What ends a typed line: `"\n"` for Unix shells, `"\r"` for cmd.exe under ConPTY —
    /// the byte a real Enter produces there; a bare LF does not complete a cmd line.
    pub fn line_terminator(self) -> &'static str {
        match self {
            ShellKind::Posix | ShellKind::Fish => "\n",
            ShellKind::Cmd => "\r",
        }
    }

    /// Keys that empty this shell's input line — one line, cursor at its end — without
    /// running anything; the controller types them before every launch line, so text left
    /// there (an unsubmitted paste, a draft) never runs as part of it. `None` when the crate
    /// knows no such keys.
    ///
    /// - `Posix` and `Fish`: a space, then Ctrl-U (`\x15`) once. One press empties a single line in
    ///   readline (bash: `unix-line-discard`), zsh (`kill-whole-line`), fish
    ///   (`backward-kill-line`) and a terminal in canonical mode (sh/dash without a line
    ///   editor: the tty's kill character); the space gives readline something to kill (on
    ///   an empty line it rings the bell). A multi-line buffer needs more presses in zsh and
    ///   fish. Not Ctrl-C: that interrupts whatever owns the foreground and changes `$?` —
    ///   the controller sends one separately, before these keys, only with the shell read
    ///   in front ([`AgentTerminal::launch`](super::AgentTerminal::launch)).
    /// - `Cmd`: `None`. cmd.exe clears its line on Escape, but ConPTY reads ESC followed by
    ///   a printable as Alt+key: an Escape right before the launch line would eat its first
    ///   character and clear nothing.
    pub fn clear_line(self) -> Option<&'static str> {
        match self {
            ShellKind::Posix | ShellKind::Fish => Some(" \u{15}"),
            ShellKind::Cmd => None,
        }
    }

    /// `arg` as one word of a command line typed into this shell.
    ///
    /// - An arg made only of `A-Z a-z 0-9 _ . / : = @ % + , -`, not starting
    ///   with `=` (zsh expands `=cmd`), stays unquoted unless fish can expand it as a job reference.
    ///   An arg with a control character (newline, CR, tab, ESC, NUL, …) is refused
    ///   ([`Error::InvalidInput`]): a line editor would act on it (submit, complete, erase).
    /// - `Posix`: anything else is single-quoted, `'` written as `'\''`.
    /// - `Fish`: anything else is single-quoted, with backslashes and apostrophes escaped.
    /// - `Cmd`: `%`, `^`, `&`, `|`, `<`, `>` and `!` are refused — cmd.exe expands or
    ///   interprets them even inside quotes on an interactive line. Anything else is
    ///   double-quoted: `"` becomes `\"`, backslashes before a `"` or the closing quote are
    ///   doubled.
    ///
    /// **No quoting is safe for text that isn't ASCII if Bash or ksh reads the line in a
    /// locale such as Shift-JIS, Big5, GBK or EUC.** They read the last byte of some UTF-8
    /// characters together with the closing quote, so the rest of the line can run as code.
    /// Zsh and dash don't. A launch with a
    /// [`FinalEnv`](crate::final_env::FinalEnv) keeps its arguments out of the line.
    pub fn quote(self, arg: &str) -> Result<String> {
        self.validate_word(arg)?;
        if is_plain(arg) && !(self == Self::Fish && arg.starts_with('%')) {
            return Ok(arg.to_owned());
        }
        Ok(self.quoted(arg))
    }

    /// [`quote`](Self::quote) that also quotes plain words. Zsh can expand an unquoted
    /// word anywhere in a command as a global alias.
    // Used by the Unix login-shell scripts only.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn quote_always(self, arg: &str) -> Result<String> {
        self.validate_word(arg)?;
        Ok(self.quoted(arg))
    }

    /// `arg` in quotes. Call [`validate_word`](Self::validate_word) first.
    fn quoted(self, arg: &str) -> String {
        match self {
            ShellKind::Posix => format!("'{}'", arg.replace('\'', r"'\''")),
            ShellKind::Fish => format!("'{}'", arg.replace('\\', r"\\").replace('\'', r"\'")),
            ShellKind::Cmd => msvc_quote(arg),
        }
    }

    fn validate_word(self, arg: &str) -> Result<()> {
        if arg.chars().any(char::is_control) {
            return Err(Error::InvalidInput(
                "a typed launch argument cannot carry a control character".into(),
            ));
        }
        if self == ShellKind::Cmd {
            if let Some(c) = arg.chars().find(|c| CMD_SPECIAL.contains(c)) {
                return Err(Error::InvalidInput(format!(
                    "cmd.exe interprets {c:?} in a typed launch argument"
                )));
            }
        }
        Ok(())
    }

    /// The quote-expanded command as the shell receives it after line clearing and
    /// before Enter. The PTY queue separately accounts for every byte of the write.
    fn validate_command_length(self, line: &str) -> Result<()> {
        match self {
            Self::Posix | Self::Fish if line.len() > POSIX_COMMAND_BYTES => {
                Err(Error::InvalidInput(format!(
                    "quoted launch command exceeds the canonical PTY limit of {POSIX_COMMAND_BYTES} bytes before Enter"
                )))
            }
            Self::Cmd if line.encode_utf16().count() > CMD_COMMAND_UNITS => {
                Err(Error::InvalidInput(format!(
                    "quoted launch command exceeds the cmd.exe limit of {CMD_COMMAND_UNITS} UTF-16 code units"
                )))
            }
            _ => Ok(()),
        }
    }
}

/// `words` as one command line for a one-shot `<shell> -c` run (an RPC launch, an install
/// probe), `shell` being a unix shell path such as `$SHELL`. Each word is quoted for
/// that shell (see [`ShellKind::quote`]).
// Used by the unix `rpc` and `probe` paths only.
#[cfg_attr(
    not(all(unix, any(feature = "rpc", feature = "probe"))),
    allow(dead_code)
)]
pub(crate) fn login_shell_command<'a>(
    shell: &str,
    words: impl IntoIterator<Item = &'a str>,
) -> Result<String> {
    let shell = ShellKind::for_unix_shell(Path::new(shell));
    let quoted = words
        .into_iter()
        .map(|word| shell.quote(word))
        .collect::<Result<Vec<_>>>()?;
    Ok(quoted.join(" "))
}

/// A line for a login shell's `-c` that uses `exec` to run a fixed `/bin/sh` script. `args`
/// are the script's `$1` and on. Every argument is quoted, because Zsh can expand a plain
/// one as a global alias.
///
/// **The line only holds ASCII text, and anything else is refused.** In locales such as
/// Shift-JIS, Big5, GBK and EUC, Bash and ksh read the last byte of some UTF-8 characters
/// together with the quote after it, so the rest of the line runs as code. No quoting
/// prevents that. Pass a caller's text in a variable, and let the script read it in the `C`
/// locale. See [`check_script_text`].
///
/// `env` keeps an exported `SHELLOPTS` from `/bin/sh`. If it includes `history`, Bash cuts
/// the user's `HISTFILE` down as it starts, before the script can stop it. An interactive
/// Bash login shell always adds `history` to it. `env` also starts `/bin/sh` under its own
/// name, even if Zsh has `ARGV0`. Callers must also remove an inherited `SHELLOPTS` before
/// the login shell starts, with [`remove_shell_options`].
#[cfg(unix)]
pub(crate) fn login_shell_script<'a>(
    shell: &str,
    script: &'a str,
    args: impl IntoIterator<Item = &'a str>,
) -> Result<String> {
    let shell = ShellKind::for_unix_shell(Path::new(shell));
    let mut line = "exec /usr/bin/env".to_owned();
    let words = ["-u", SHELL_OPTIONS, "/bin/sh", "-c", script, "agent-link"];
    for word in words.into_iter().chain(args) {
        if !word.is_ascii() {
            return Err(Error::InvalidInput(
                "a login shell's line can only hold ASCII text".into(),
            ));
        }
        line.push(' ');
        line.push_str(&shell.quote_always(word)?);
    }
    Ok(line)
}

/// Checks text that a [`login_shell_script`] gets through a variable instead of its line.
/// Control characters are refused there too, as they were when the text was on the line.
#[cfg(unix)]
pub(crate) fn check_script_text(text: &str) -> Result<()> {
    ShellKind::Posix.validate_word(text)
}

/// Options for every Bash that inherits it. [`login_shell_script`] never passes it to
/// `/bin/sh`.
#[cfg(unix)]
pub(crate) const SHELL_OPTIONS: &str = "SHELLOPTS";

/// Removes an inherited `SHELLOPTS` before a login shell starts, unless `policy` sets it.
/// With `xtrace`, the shell would print values that a startup file uses. Use it for
/// everything that runs a [`login_shell_script`], so that they all run startup files in the
/// same way. The grouped probes use it too. RPC launches without a `FinalEnv` don't.
#[cfg(unix)]
pub(crate) fn remove_shell_options(command: &mut std::process::Command, policy: &EnvPolicy) {
    if !policy.sets(OsStr::new(SHELL_OPTIONS)) {
        command.env_remove(SHELL_OPTIONS);
    }
}

/// A random value for one script, which nothing else should contain. It isn't a secret.
#[cfg(unix)]
pub(crate) fn random_word() -> String {
    use std::hash::{BuildHasher, Hasher, RandomState};

    let random = || RandomState::new().build_hasher().finish();
    format!("{:016x}{:016x}", random(), random())
}

/// Characters cmd.exe acts on in an interactive line, quoted or not (`!` only with delayed
/// expansion on, which a user can enable in the registry).
const CMD_SPECIAL: &[char] = &['%', '^', '&', '|', '<', '>', '!'];

/// Uses only characters that can be left bare, subject to shell-specific expansion.
fn is_plain(arg: &str) -> bool {
    !arg.is_empty()
        && !arg.starts_with('=')
        && arg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./:=@%+,-".contains(&b))
}

/// Double-quoted by the MSVC argv rules (what `CommandLineToArgvW` and the C runtime parse).
fn msvc_quote(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0;
    for c in arg.chars() {
        if c == '\\' {
            backslashes += 1;
        } else {
            if c == '"' {
                // The run of backslashes before a quote is doubled, plus one for the quote.
                out.extend(std::iter::repeat_n('\\', backslashes + 1));
            }
            backslashes = 0;
        }
        out.push(c);
    }
    // Backslashes before the closing quote are doubled.
    out.extend(std::iter::repeat_n('\\', backslashes));
    out.push('"');
    out
}

/// A TOML basic string (`"…"`) holding `s`: `\` and `"` escaped, control characters as
/// `\uXXXX` (so the result also passes [`ShellKind::quote`]).
pub(crate) fn toml_basic_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str(r"\\"),
            '"' => out.push_str("\\\""),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The keys of an env list (for `Debug` impls: values can hold tokens).
pub(crate) fn env_keys(env: &[(String, String)]) -> Vec<&str> {
    env.iter().map(|(k, _)| k.as_str()).collect()
}

/// Shared precedence for PTY and RPC launch environments. Removals are applied later
/// by `EnvPolicy`, including when a launch explicitly sets the removed key.
pub(crate) fn merge_launch_env(
    policy: &mut EnvPolicy,
    defaults: &[(String, String)],
    overrides: &[(String, String)],
) {
    for (key, value) in defaults {
        if !policy.sets(OsStr::new(key)) {
            policy.set(key, value);
        }
    }
    for (key, value) in overrides {
        policy.set(key, value);
    }
}

/// The model and optional reasoning effort requested for a profile-built launch.
/// Model IDs may contain spaces, brackets and provider-specific punctuation. The profile
/// defines its effort labels. The CLI determines availability for the account at runtime.
/// [`AgentTerminal::spawn`](super::AgentTerminal::spawn), [`DirectLaunchBuilder`] and
/// [`RpcLaunch::for_profile`](super::RpcLaunch::for_profile) validate both identifiers
/// before calling [`AgentProfile::model_args`] or the profile's RPC launch. Each must be
/// nonblank, must not start with `-` and must not contain a control character. For a
/// launch typed into a shell, [`ShellKind::quote`] must also accept it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct ModelChoice {
    /// Model name or alias, passed as one argument by the supported built-in profiles.
    pub model: String,
    /// Profile-specific effort label. `None` omits a separate effort argument.
    pub effort: Option<String>,
}

impl ModelChoice {
    /// Requests a model without a separate effort argument. The CLI interprets the
    /// model string. For example, Pi can select a thinking level from a `:high` suffix.
    pub fn new(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            effort: None,
        }
    }

    /// Also requests this effort. Spawn fails if the profile cannot map the whole choice.
    #[must_use]
    pub fn with_effort(mut self, effort: impl Into<String>) -> Self {
        self.effort = Some(effort.into());
        self
    }

    fn ids(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.model).chain(&self.effort)
    }

    pub(super) fn validate(&self, shell: ShellKind) -> Result<()> {
        self.validate_ids()?;
        self.ids().try_for_each(|id| shell.validate_word(id))
    }

    /// The rules for every launch, typed into a shell or not.
    fn validate_ids(&self) -> Result<()> {
        if !self.ids().all(|id| is_model_name(id)) {
            return Err(Error::InvalidInput(
                "model and effort identifiers must be nonblank, and cannot start with '-' or \
                 contain a control character"
                    .into(),
            ));
        }
        Ok(())
    }
}

/// Whether a launch accepts this as a model or effort. Model lookups never list any others.
pub(crate) fn is_model_name(name: &str) -> bool {
    !name.trim().is_empty() && !name.starts_with('-') && !name.chars().any(char::is_control)
}

/// Checks that RPC and direct launches share, before the profile builds anything.
pub(super) fn check_overrides(
    profile: &dyn AgentProfile,
    permissions: &Permissions,
    launcher: Option<&str>,
    model: Option<&ModelChoice>,
    extra_args: &[String],
) -> Result<()> {
    launcher.map_or(Ok(()), check_launcher)?;
    model.map_or(Ok(()), ModelChoice::validate_ids)?;
    let Some(first) = extra_args.first() else {
        return Ok(());
    };
    // Some options take every bare word up to the next option, such as Claude's
    // `--allowedTools`. `check_user_args` can't see an option before the extra arguments.
    // Some parsers also take a negative number as a value, so it isn't an option here.
    let has_custom_args =
        matches!(permissions, Permissions::Custom { args, .. } if !args.is_empty());
    let is_option = first
        .strip_prefix('-')
        .and_then(|rest| rest.chars().next())
        .is_some_and(|next| !next.is_ascii_digit() && next != '.');
    if has_custom_args && !is_option {
        return Err(Error::InvalidInput(
            "with custom permission arguments, the first extra argument must be an option, \
             because a bare word or number could change the permissions"
                .into(),
        ));
    }
    profile.check_user_args(extra_args)
}

/// A relative path could run a program from the agent's working folder. The login shell's
/// `exec` would read a leading dash as its own option.
pub(crate) fn check_launcher(program: &str) -> Result<()> {
    let path = Path::new(program);
    let mut parts = path.components();
    let is_name = matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(name)), None) if name == program
    );
    if !(is_name || path.is_absolute())
        || program.trim().is_empty()
        || program.starts_with('-')
        || program.chars().any(char::is_control)
    {
        return Err(Error::InvalidInput(
            "the program must be one executable name or an absolute path".into(),
        ));
    }
    Ok(())
}

/// Checks what a direct launch adds on Windows. Windows runs `.cmd` and `.bat` files
/// through `cmd.exe`, which would run the text after an `&`, and `pty::conpty` doesn't
/// escape arguments for it. Its program search can swap the extension, so a name or a
/// missing `.exe` can start one too. **Only the full path of an existing `.exe` is exempt.**
/// That doesn't cover an `.exe` that starts `cmd.exe` itself, or one that is moved after
/// this check.
///
/// - A `)` can end the block around `%*`, as in pnpm's launcher, so that more text runs.
///   It's refused even in quotes, because unchecked earlier arguments can change them.
/// - `pty::conpty` writes `"` as `\"`, but `cmd.exe` ignores the backslash, so each `"`
///   starts or ends quoting. An odd number would do that to every later argument.
pub(crate) fn check_windows_words<'a>(
    program: &str,
    words: impl IntoIterator<Item = &'a String>,
) -> Result<()> {
    let path = Path::new(program);
    let extension = path.extension();
    let is_exe = extension.is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
        && path.is_absolute()
        && path.is_file();
    for word in words {
        // `pty::conpty` refuses it too, but only when the plan is used.
        if word.contains('\0') {
            return Err(Error::InvalidInput(
                "a direct launch cannot contain a NUL character".into(),
            ));
        }
        let safe_for_batch = ShellKind::Cmd.validate_word(word).is_ok()
            && !word.contains(')')
            && word.matches('"').count() % 2 == 0;
        if !is_exe && !safe_for_batch {
            return Err(Error::InvalidInput(
                "cmd.exe could run part of the program, model, extra arguments or tool \
                 options: remove control characters, % ^ & | < > ! ) and any unpaired \
                 double quote, or use the full path of an existing .exe file"
                    .into(),
            ));
        }
    }
    Ok(())
}

/// Whether `args` contain a standalone `--`, even as an option's value. This only refuses
/// arguments. Use [`split_operands`] to add options.
pub(crate) fn has_end_of_options(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "--")
}

/// Removes and returns everything from [`AgentProfile::options_end`] in the launch's own
/// `args`, so that options can be added before it.
pub(crate) fn split_operands(profile: &dyn AgentProfile, args: &mut Vec<String>) -> Vec<String> {
    // A host profile's index could be past the end, where `split_off` would panic.
    let end = profile.options_end(args).min(args.len());
    args.split_off(end)
}

/// Refuses an extra `--` where the launch's own options or operands can follow it.
pub(super) fn refuse_end_of_options(extra_args: &[String]) -> Result<()> {
    if has_end_of_options(extra_args) {
        return Err(Error::InvalidInput(
            "extra arguments cannot contain -- here: it could hide the launch's own arguments"
                .into(),
        ));
    }
    Ok(())
}

/// How to start an agent: program, args and env. Built by
/// [`AgentProfile::launch`](super::AgentProfile::launch); a host types
/// [`command_line`](Self::command_line) plus [`ShellKind::line_terminator`] into the PTY's
/// shell, and puts the env into the shell's spawn env ([`merge_env_into`](Self::merge_env_into))
/// — a running shell cannot be given env, the agent inherits it from the shell.
#[derive(Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    /// The launcher, e.g. `claude` (looked up on the shell's `PATH`).
    pub program: String,
    /// Arguments after the program, unquoted.
    pub args: Vec<String>,
    /// Variables always set for the agent (over the host's own value for the key).
    pub env: Vec<(String, String)>,
    /// Variables set only when the host's [`EnvPolicy`] does not set the key, so a user's
    /// own value wins.
    pub env_defaults: Vec<(String, String)>,
    /// Prepared tool configuration. Clones share ownership of temporary files.
    #[cfg(feature = "tools")]
    pub tools: Option<crate::tools::ToolAttachment>,
    /// The shell the plan was built for, when its content depends on it
    /// ([`for_shell`](Self::for_shell)).
    shell: Option<ShellKind>,
}

impl LaunchPlan {
    /// `program` with no args and no env.
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            env: Vec::new(),
            env_defaults: Vec::new(),
            #[cfg(feature = "tools")]
            tools: None,
            shell: None,
        }
    }

    /// Binds the plan to `shell`: [`command_line`](Self::command_line) for another shell
    /// is then refused. A profile whose argv depends on the shell (codex leaves its
    /// pre-trust out under cmd.exe) binds its plan, so the line typed matches it.
    pub fn for_shell(mut self, shell: ShellKind) -> Self {
        self.shell = Some(shell);
        self
    }

    /// Appends the permission part: for [`Permissions::Unattended`] `unattended_args` and
    /// `unattended_env_defaults`, for [`Permissions::AgentDefault`] nothing, for
    /// [`Permissions::Custom`] its args and env.
    pub fn with_permissions(
        mut self,
        perms: &Permissions,
        unattended_args: &[&str],
        unattended_env_defaults: &[(&str, &str)],
    ) -> Self {
        match perms {
            Permissions::Unattended => {
                self.args
                    .extend(unattended_args.iter().map(|a| a.to_string()));
                self.env_defaults.extend(
                    unattended_env_defaults
                        .iter()
                        .map(|(k, v)| (k.to_string(), v.to_string())),
                );
            }
            Permissions::AgentDefault => {}
            Permissions::Custom { args, env } => {
                self.args.extend(args.iter().cloned());
                self.env.extend(env.iter().cloned());
            }
        }
        self
    }

    /// Adds `profile`'s own options before any operands in the permission arguments.
    pub(super) fn add_options(
        &mut self,
        profile: &dyn AgentProfile,
        options: impl IntoIterator<Item = String>,
    ) {
        let operands = split_operands(profile, &mut self.args);
        self.args.extend(options);
        self.args.extend(operands);
    }

    /// The program and args as one line for `shell`, each word quoted by
    /// [`ShellKind::quote`] (no line terminator; env is not part of the line).
    /// [`Error::InvalidInput`] for an empty program, a word `quote` refuses, or a plan
    /// bound to another shell ([`for_shell`](Self::for_shell)).
    pub fn command_line(&self, shell: ShellKind) -> Result<String> {
        if let Some(built) = self.shell.filter(|built| *built != shell) {
            return Err(Error::InvalidInput(format!(
                "launch plan for {} was built for {built:?}, not {shell:?}",
                self.program
            )));
        }
        if self.program.is_empty() {
            return Err(Error::InvalidInput(
                "launch plan has an empty program".into(),
            ));
        }
        let mut line = shell.quote(&self.program)?;
        for arg in &self.args {
            line.push(' ');
            line.push_str(&shell.quote(arg)?);
        }
        Ok(line)
    }

    pub(super) fn append_model_args(&mut self, args: Vec<String>) -> Result<()> {
        if has_end_of_options(&self.args) {
            return Err(Error::InvalidInput(
                "cannot append model arguments after an end-of-options marker".into(),
            ));
        }
        self.extend_model_args(args)
    }

    /// Appends a model mapping, which must not be empty. The operands must already be
    /// removed, so any `--` left is an option's value.
    fn extend_model_args(&mut self, args: Vec<String>) -> Result<()> {
        if args.is_empty() {
            return Err(Error::InvalidInput(
                "profile returned no arguments for a model choice".into(),
            ));
        }
        self.args.extend(args);
        Ok(())
    }

    /// The controller stores the terminated line and prepends the shell's clear keys
    /// when writing it. A selected command must fit the shell input line and, with
    /// those keys and the terminator, one PTY write.
    pub(super) fn launch_line(
        &self,
        shell: ShellKind,
        max_write_bytes: Option<usize>,
    ) -> Result<String> {
        let mut line = self.command_line(shell)?;
        let terminator = shell.line_terminator();
        if let Some(limit) = max_write_bytes {
            let size = line
                .len()
                .checked_add(terminator.len())
                .and_then(|n| n.checked_add(shell.clear_line().unwrap_or_default().len()))
                .unwrap_or(usize::MAX);
            if size > limit {
                return Err(Error::InputTooLarge { size, limit });
            }
            shell.validate_command_length(&line)?;
        }
        line.push_str(terminator);
        Ok(line)
    }

    /// Adds the plan's env to `policy`: each [`env_defaults`](Self::env_defaults) entry
    /// unless `policy` already sets the key ([`EnvPolicy::sets`]), then every
    /// [`env`](Self::env) entry (overriding). A key the policy removes stays removed.
    pub fn merge_env_into(&self, policy: &mut EnvPolicy) {
        merge_launch_env(policy, &self.env_defaults, &self.env);
        #[cfg(feature = "tools")]
        if let Some(tools) = &self.tools {
            tools.apply_path(policy);
        }
    }
}

impl fmt::Debug for LaunchPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaunchPlan")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("env_keys", &env_keys(&self.env))
            .field("env_default_keys", &env_keys(&self.env_defaults))
            .field("shell", &self.shell)
            .finish()
    }
}

/// Builds an agent's full command for a terminal that runs it directly, without a shell
/// ([`SpawnMode::Direct`](crate::SpawnMode::Direct)). It starts nothing.
///
/// It starts from [`AgentProfile::launch`], so permissions and trust flags are included.
/// Arguments go in this order: the profile's own, the model, the extra arguments, then
/// tool options. If the profile adds `--`, they all go before it
/// ([`AgentProfile::options_end`]).
///
/// **Spawn with the returned plan's program, arguments and environment, and keep the plan
/// until the agent exits: it owns any temporary tool files.** With
/// [`AgentTerminal`](super::AgentTerminal), use the same profile, permissions and trust in
/// [`AgentSpec`](super::AgentSpec), leave its `model` unset, and don't attach the tools
/// again.
///
/// ```no_run
/// use std::path::Path;
///
/// use agent_link::agent::{
///     AgentSpec, AgentTerminal, DirectLaunchBuilder, ModelChoice, ProfileRegistry,
/// };
/// use agent_link::{PtySize, SpawnSpec};
///
/// let profile = ProfileRegistry::builtin().get("claude").expect("a built-in profile");
/// let cwd = Path::new("/path/to/project");
/// let plan = DirectLaunchBuilder::new(profile.as_ref(), cwd)
///     .with_launcher_override("/opt/claude/bin/claude")
///     .with_model(ModelChoice::new("opus").with_effort("high"))
///     .with_extra_args(["--add-dir", "/path/to/shared"])
///     .build()?;
/// let size = PtySize { rows: 40, cols: 120 };
/// let mut spec = SpawnSpec::direct(&plan.program, &plan.args, cwd, size);
/// plan.merge_env_into(&mut spec.env);
/// let (agent, events) = AgentTerminal::spawn(spec, AgentSpec::new(profile))?;
/// # drop((agent, events, plan));
/// # Ok::<(), agent_link::Error>(())
/// ```
///
/// `Debug` hides the model and extra arguments. **The finished [`LaunchPlan`] shows all of
/// its arguments, so don't log one whose extra arguments may be private.** If a terminal
/// can't start it, the error and log entries don't include them.
pub struct DirectLaunchBuilder<'a> {
    profile: &'a dyn AgentProfile,
    cwd: &'a Path,
    permissions: Permissions,
    trust: TrustPolicy,
    launcher_override: Option<String>,
    model: Option<ModelChoice>,
    extra_args: Vec<String>,
    #[cfg(feature = "tools")]
    tools: Option<&'a crate::tools::AgentTools>,
}

impl<'a> DirectLaunchBuilder<'a> {
    /// `profile`'s launch in `cwd`, with [`Permissions::Unattended`] and
    /// [`TrustPolicy::default`], like [`AgentSpec::new`](super::AgentSpec::new).
    pub fn new(profile: &'a dyn AgentProfile, cwd: &'a Path) -> Self {
        Self {
            profile,
            cwd,
            permissions: Permissions::default(),
            trust: TrustPolicy::default(),
            launcher_override: None,
            model: None,
            extra_args: Vec::new(),
            #[cfg(feature = "tools")]
            tools: None,
        }
    }

    /// Sets the approval posture.
    #[must_use]
    pub fn with_permissions(mut self, permissions: Permissions) -> Self {
        self.permissions = permissions;
        self
    }

    /// Sets the folder-trust policy. Only its flags matter here: give
    /// [`AgentSpec`](super::AgentSpec) the same policy so that it also answers dialogs.
    #[must_use]
    pub fn with_trust(mut self, trust: TrustPolicy) -> Self {
        self.trust = trust;
        self
    }

    /// Sets the program to run instead of the profile's: one executable name or an
    /// absolute path, without arguments.
    #[must_use]
    pub fn with_launcher_override(mut self, program: impl Into<String>) -> Self {
        self.launcher_override = Some(program.into());
        self
    }

    /// Sets the model and optional effort, mapped by [`AgentProfile::model_args`].
    #[must_use]
    pub fn with_model(mut self, model: ModelChoice) -> Self {
        self.model = Some(model);
        self
    }

    /// Sets the operator's own arguments, unquoted and already split, replacing any
    /// already set. They must pass [`AgentProfile::check_user_args`].
    #[must_use]
    pub fn with_extra_args(mut self, args: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.extra_args = args.into_iter().map(Into::into).collect();
        self
    }

    /// Attaches tools. [`build`](Self::build) can then write private temporary files,
    /// which the returned plan owns.
    #[cfg(feature = "tools")]
    #[must_use]
    pub fn with_tools(mut self, tools: &'a crate::tools::AgentTools) -> Self {
        self.tools = Some(tools);
        self
    }

    /// The final program, arguments and environment. With nothing added, this is the
    /// profile's own launch for [`ShellKind::native`], which only decides which flags the
    /// profile can use.
    ///
    /// # Errors
    ///
    /// - [`Error::Unsupported`] if the profile can't apply the model, effort or tools.
    /// - [`Error::InvalidInput`] for an invalid program, model or effort, extra arguments
    ///   that [`AgentProfile::check_user_args`] refuses, or a model or tool setting that
    ///   the launch already has. An extra `--` is refused if tool options or the
    ///   profile's own `--` would follow it. Tools that add options are refused if any
    ///   earlier argument is `--`, even as an option's value. If
    ///   [`Permissions::Custom`] has arguments, the first extra argument must be an option,
    ///   because a bare word or negative number could become another value of the last one.
    /// - [`Error::InvalidInput`], on Windows only, if the program override, model, extra
    ///   arguments or tool options contain a control character, any of `% ^ & | < > ! )`,
    ///   or an odd number of `"` in one argument. Windows runs `.cmd` and `.bat` files
    ///   through `cmd.exe`, and their arguments aren't escaped for it. This doesn't apply
    ///   if the program is the full path of an existing `.exe`, but NUL is always refused.
    ///   **That exception covers only the program that Windows starts, not one that it
    ///   starts itself, such as `cmd.exe`. It's checked only here, so build a new plan for
    ///   each start and use it straight away.** The profile's own arguments and custom
    ///   permission arguments aren't checked. This hasn't been run on Windows.
    /// - [`Error::Io`] if the tool files can't be written.
    pub fn build(self) -> Result<LaunchPlan> {
        self.build_for(cfg!(windows))
    }

    /// [`build`](Self::build), with the Windows check on or off, so that every platform
    /// can test it. The profile's launch is still the one for this platform.
    fn build_for(self, windows: bool) -> Result<LaunchPlan> {
        let launcher = self.launcher_override.as_deref();
        check_overrides(
            self.profile,
            &self.permissions,
            launcher,
            self.model.as_ref(),
            &self.extra_args,
        )?;
        let shell = ShellKind::native();
        let mut plan = self
            .profile
            .launch(&self.permissions, &self.trust, self.cwd, shell);
        let operands = split_operands(self.profile, &mut plan.args);
        if !operands.is_empty() {
            refuse_end_of_options(&self.extra_args)?;
        }
        let own_args = plan.args.len();
        if let Some(choice) = &self.model {
            let args = self.profile.model_args(choice, &plan.args)?;
            plan.extend_model_args(args)?;
        }
        plan.args.extend(self.extra_args);
        // This refuses an earlier `--` if it has to add options.
        #[cfg(feature = "tools")]
        if let Some(tools) = self.tools {
            plan = tools.configure_pty(self.profile, plan)?;
        }
        if windows {
            let launcher = self.launcher_override.as_ref();
            let program = launcher.unwrap_or(&plan.program);
            check_windows_words(program, launcher.into_iter().chain(&plan.args[own_args..]))?;
        }
        plan.args.extend(operands);
        if let Some(program) = self.launcher_override {
            plan.program = program;
        }
        Ok(plan)
    }
}

impl fmt::Debug for DirectLaunchBuilder<'_> {
    // Extra arguments can hold tokens.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = f.debug_struct("DirectLaunchBuilder");
        out.field("profile", &self.profile.id())
            .field("cwd", &self.cwd)
            .field("permissions", &self.permissions)
            .field("trust", &self.trust)
            .field("launcher_override", &self.launcher_override)
            .field("has_model_choice", &self.model.is_some())
            .field("extra_arg_count", &self.extra_args.len());
        #[cfg(feature = "tools")]
        out.field("tools", &self.tools);
        out.finish()
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;

    fn plan(program: &str, args: &[&str]) -> LaunchPlan {
        let mut p = LaunchPlan::new(program);
        p.args = args.iter().map(|a| a.to_string()).collect();
        p
    }

    #[test]
    fn model_and_effort_must_be_identifiers_the_shell_can_carry() {
        for shell in [ShellKind::Posix, ShellKind::Fish, ShellKind::Cmd] {
            for id in [
                "",
                " \u{2003}",
                "-m",
                "--high",
                "foo\0bar",
                "a\rb",
                "a\u{9b}b",
            ] {
                for choice in [
                    ModelChoice::new(id),
                    ModelChoice::new("model").with_effort(id),
                ] {
                    assert!(
                        matches!(choice.validate(shell), Err(Error::InvalidInput(_))),
                        "{id:?}"
                    );
                }
            }
            ModelChoice::new("provider/model:tag [1m]")
                .validate(shell)
                .unwrap();
        }
        for id in ["%PATH%", "a!b", "a&b"] {
            let choice = ModelChoice::new(id);
            choice.validate(ShellKind::Posix).unwrap();
            assert!(matches!(
                choice.validate(ShellKind::Cmd),
                Err(Error::InvalidInput(_))
            ));
        }
    }

    #[test]
    fn identifiers_for_launches_without_a_shell_only_need_to_be_safe_words() {
        for id in ["%PATH%", "a&b", "it's \"quoted\" [1m]"] {
            let choice = ModelChoice::new(id).with_effort(id);
            choice.validate_ids().unwrap();
        }
        for id in ["", " \u{2003}", "-m", "a\0b", "a\nb", "a\u{9b}b"] {
            for choice in [
                ModelChoice::new(id),
                ModelChoice::new("model").with_effort(id),
            ] {
                let error = choice.validate_ids().unwrap_err();
                assert!(matches!(error, Error::InvalidInput(_)), "{id:?}");
            }
        }
    }

    #[test]
    fn quote_always_quotes_plain_words_and_refuses_what_quote_does() {
        for (shell, word, quoted) in [
            (ShellKind::Posix, "agent", "'agent'"),
            (ShellKind::Posix, "it's", r"'it'\''s'"),
            (ShellKind::Fish, "%1", "'%1'"),
            (ShellKind::Cmd, "agent", "\"agent\""),
        ] {
            assert_eq!(shell.quote_always(word).unwrap(), quoted);
        }
        for shell in [ShellKind::Posix, ShellKind::Fish, ShellKind::Cmd] {
            for word in ["a\nb", "a\0b", "\u{1b}"] {
                assert!(shell.quote_always(word).is_err(), "{shell:?} {word:?}");
            }
        }
        assert!(ShellKind::Cmd.quote_always("%PATH%").is_err());
    }

    /// In some locales, Bash and ksh run part of a line that isn't ASCII as code.
    #[cfg(unix)]
    #[test]
    fn a_script_line_holds_only_ascii_text() {
        for shell in ["/bin/bash", "/bin/zsh", "/usr/bin/fish", "/bin/sh"] {
            let line = login_shell_script(shell, "exec \"$@\"", ["NAME_1", "--"]).unwrap();
            assert!(
                line.is_ascii() && line.ends_with(" 'NAME_1' '--'"),
                "{line}"
            );
            for word in ["é", "これ", "a\u{a0}b", "\u{80}"] {
                for (script, args) in [("exec", [word]), (word, ["x"])] {
                    let result = login_shell_script(shell, script, args);
                    assert!(matches!(result, Err(Error::InvalidInput(_))), "{word:?}");
                }
            }
        }
        check_script_text("これは 'テスト' $(x)").unwrap();
        for text in ["a\nb", "\u{1b}", "a\tb", "\u{7f}"] {
            assert!(check_script_text(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn override_programs_are_one_name_or_an_absolute_path() {
        let absolute = std::env::current_exe().unwrap();
        for program in [
            "claude",
            "my agent",
            "agent.exe",
            absolute.to_str().unwrap(),
        ] {
            check_launcher(program).unwrap();
        }
        let refused = [
            "", " ", "\u{2003}", "-l", "--login", ".", "..", "./a", "../a", "a/b", "a/", "a/.",
            "a\nb", "a\0",
        ];
        let on_windows = [r"C:agent", r"\agent", r".\agent", r"bin\agent"];
        let on_windows = on_windows.iter().take(if cfg!(windows) { 4 } else { 0 });
        for program in refused.iter().chain(on_windows) {
            let error = check_launcher(program).unwrap_err();
            assert!(matches!(error, Error::InvalidInput(_)), "{program:?}");
        }
    }

    /// The rule for Windows, tested on every platform with real files.
    #[test]
    fn only_an_existing_exe_path_can_take_text_that_cmd_would_run() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
        let file = |name: &str| {
            std::fs::write(path(name), "").unwrap();
            path(name)
        };
        std::fs::create_dir(path("folder.exe")).unwrap();
        let exes = [file("agent.exe"), file("OTHER.EXE")];
        let others = [
            "agent".to_owned(),
            "agent.exe".to_owned(),
            file("agent.cmd"),
            file("agent.bat"),
            file("agent"),
            file("agent.exe.cmd"),
            path("missing.exe"),
            path("folder.exe"),
        ];
        let check = |program: &str, word: &str| {
            let words = ["--safe".to_owned(), word.to_owned()];
            check_windows_words(program, &words)
        };
        let special = "%^&|<>!\n\r\t\u{1b}".chars();
        for word in special.map(|c| format!("s3cret{c}calc")) {
            for program in &others {
                let error = check(program, &word).unwrap_err();
                assert!(matches!(error, Error::InvalidInput(_)), "{program}");
                let text = error.to_string();
                assert!(text.contains("cmd.exe"), "{text}");
                assert!(!text.contains("s3cret"), "{text}");
            }
            for program in &exes {
                check(program, &word).unwrap();
            }
        }
        for program in others.iter().chain(&exes) {
            for word in [
                "",
                "two words",
                r#"say "hi""#,
                r"C:\a b\",
                "opus[1m]",
                "a=b,c;d",
            ] {
                check(program, word).unwrap();
            }
            // Refused for every program, even an existing `.exe`.
            let error = check(program, "s3cret\0").unwrap_err();
            assert!(matches!(error, Error::InvalidInput(_)), "{program}");
            assert!(!error.to_string().contains("s3cret"), "{error}");
            check_windows_words(program, &[]).unwrap();
        }
    }

    /// pnpm's launcher has `%*` inside `IF … ( … ) ELSE ( … )`. `pty::conpty` writes `"`
    /// as `\"`, but `cmd.exe` ignores the backslash, so each `"` starts or ends quoting.
    #[test]
    fn batch_files_cannot_get_a_block_end_or_an_odd_number_of_quotes() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("agent.exe");
        std::fs::write(&exe, "").unwrap();
        let exe = exe.to_str().unwrap();
        for word in [
            "s3cret)",
            "s3cret\" x) else calc \"",
            r"C:\s3cret(1)",
            r#"a={command="C:\\Program Files (x86)\\s3cret.exe"}"#,
            "s3cret\"",
            "\"s3cret",
            "\"s3cret\"\"",
        ] {
            let words = [word.to_owned()];
            let error = check_windows_words("claude", &words).unwrap_err();
            assert!(matches!(error, Error::InvalidInput(_)), "{word}");
            assert!(error.to_string().contains("cmd.exe"), "{error}");
            assert!(!error.to_string().contains("s3cret"), "{error}");
            check_windows_words(exe, &words).unwrap();
        }
        // Codex's tool options always have quotes, in pairs.
        for word in [
            r#"say "hi""#,
            r#"mcp_servers.app={command="C:\\tools\\s.exe",args=["--x"],enabled=true}"#,
            r#"model_reasoning_effort="high""#,
            "(open",
        ] {
            check_windows_words("claude", &[word.to_owned()]).unwrap();
        }
        // Each word is checked on its own: two odd ones don't make a pair.
        let odd = ["a\"", "b\""].map(String::from);
        check_windows_words("claude", &odd).unwrap_err();
    }

    /// Its own program, and arguments that the Windows rule would refuse if it read them.
    struct Own(String);

    impl AgentProfile for Own {
        fn id(&self) -> &str {
            "own"
        }
        fn dialog(&self, _: &str) -> Option<crate::agent::Dialog> {
            None
        }
        fn input_ready(&self, _: &str) -> bool {
            false
        }
        fn launch(
            &self,
            permissions: &Permissions,
            _: &TrustPolicy,
            _: &Path,
            _: ShellKind,
        ) -> LaunchPlan {
            let mut plan = LaunchPlan::new(&self.0).with_permissions(permissions, &[], &[]);
            plan.args.extend(["own&", "--", "own|"].map(String::from));
            plan
        }
        fn model_args(&self, choice: &ModelChoice, _: &[String]) -> Result<Vec<String>> {
            Ok(vec!["--model".into(), choice.model.clone()])
        }
        #[cfg(feature = "tools")]
        fn mcp_backend(&self, _: crate::tools::ToolTransport) -> Option<crate::tools::McpBackend> {
            Some(crate::tools::McpBackend::Codex)
        }
    }

    /// Runs the Windows branch of the builder on every platform.
    #[test]
    fn the_windows_rule_covers_all_added_text_and_judges_the_program_that_runs() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("agent.exe");
        std::fs::write(&exe, "").unwrap();
        let exe = exe.to_str().unwrap();
        let by_name = Own("agent".into());
        let by_exe = Own(exe.into());
        let cwd = Path::new("/agent-link-test");
        let refused = |builder: DirectLaunchBuilder, case: &str| {
            let error = builder.build_for(true).expect_err(case);
            assert!(matches!(error, Error::InvalidInput(_)), "{case}: {error}");
            assert!(error.to_string().contains("cmd.exe"), "{case}: {error}");
            assert!(!error.to_string().contains("s3cret"), "{case}: {error}");
        };
        let new = |profile| DirectLaunchBuilder::new(profile, cwd);
        let model = || ModelChoice::new("s3cret&calc");

        // The program that will run decides, whichever program the profile names.
        refused(new(&by_name).with_model(model()), "own name");
        let overridden = new(&by_exe).with_launcher_override("agent");
        refused(overridden.with_model(model()), "name override");
        let plan = new(&by_exe).with_model(model()).build_for(true).unwrap();
        assert_eq!(plan.program, exe);
        assert!(plan.args.contains(&"s3cret&calc".to_owned()));
        let overridden = new(&by_name).with_launcher_override(exe);
        let plan = overridden.with_model(model()).build_for(true).unwrap();
        assert_eq!(plan.program, exe);

        // Every kind of added text is checked, alone or after safe text.
        refused(
            new(&by_name).with_launcher_override("s3cret&agent"),
            "program",
        );
        let extra = ["--safe", "s3cret&calc"];
        refused(new(&by_name).with_extra_args(extra), "extra arguments");
        let both = new(&by_name).with_model(ModelChoice::new("safe"));
        refused(both.with_extra_args(extra), "extra arguments after a model");
        let both = new(&by_name).with_model(model());
        refused(both.with_extra_args(["--safe"]), "model before a safe one");
        #[cfg(feature = "tools")]
        {
            let server = crate::tools::McpServer::http("app", "http://127.0.0.1/?s3cret=1&b=2");
            let tools = crate::tools::AgentTools::new().with_mcp(server);
            let builder = || new(&by_name).with_extra_args(["--safe"]);
            refused(builder().with_tools(&tools), "tool options");
            builder().with_tools(&tools).build_for(false).unwrap();
        }

        // The launch's own arguments aren't checked, and other platforms check nothing.
        let custom = Permissions::Custom {
            args: vec!["custom<".into()],
            env: Vec::new(),
        };
        let added = new(&by_name).with_permissions(custom.clone());
        let plan = added.with_extra_args(["--safe"]).build_for(true).unwrap();
        assert_eq!(plan.args, ["custom<", "own&", "--safe", "--", "own|"]);
        let unchanged = new(&by_name).with_permissions(custom);
        let plan = unchanged.build_for(true).unwrap();
        assert_eq!(plan.args, ["custom<", "own&", "--", "own|"]);
        let elsewhere = new(&by_name).with_model(model()).with_extra_args(extra);
        elsewhere.build_for(false).unwrap();
    }

    #[test]
    fn operands_start_at_the_first_marker_and_option_values_do_not_count() {
        for (args, options, operands) in [
            (&[][..], &[][..], &[][..]),
            (&["--a", "b"], &["--a", "b"], &[]),
            (
                &["--a", "--", "b", "--", "c"],
                &["--a"],
                &["--", "b", "--", "c"],
            ),
            (&["--"], &[], &["--"]),
            (&["--a=--", "---", "-- "], &["--a=--", "---", "-- "], &[]),
        ] {
            let mut plan = plan("agent", args);
            assert_eq!(has_end_of_options(&plan.args), !operands.is_empty());
            assert_eq!(
                refuse_end_of_options(&plan.args).is_ok(),
                operands.is_empty()
            );
            let profile = crate::agent::profiles::CursorProfile;
            assert_eq!(split_operands(&profile, &mut plan.args), operands);
            assert_eq!(plan.args, options);
        }
    }

    #[test]
    fn a_model_mapping_needs_words_and_an_open_option_list() {
        let mut base = plan("agent", &["--policy", "custom"]);
        assert!(matches!(
            base.append_model_args(Vec::new()),
            Err(Error::InvalidInput(_))
        ));
        base.args.push("--".into());
        assert!(matches!(
            base.append_model_args(vec!["--model".into(), "opus[1m]".into()]),
            Err(Error::InvalidInput(_))
        ));
        assert_eq!(base.args, ["--policy", "custom", "--"]);
    }

    #[test]
    fn selected_launch_budget_covers_encoded_bytes_clear_keys_and_enter() {
        let p = plan("agent", &["--model", "it's π\\"]);
        for (shell, line, keys) in [
            (
                ShellKind::Posix,
                "agent --model 'it'\\''s π\\'\n",
                " \u{15}",
            ),
            (ShellKind::Fish, "agent --model 'it\\'s π\\\\'\n", " \u{15}"),
            (ShellKind::Cmd, "agent --model \"it's π\\\\\"\r", ""),
        ] {
            let bytes = keys.len() + line.len();
            assert_eq!(p.launch_line(shell, Some(bytes)).unwrap(), line);
            assert!(matches!(
                p.launch_line(shell, Some(bytes - 1)),
                Err(Error::InputTooLarge { size, limit }) if size == bytes && limit == bytes - 1
            ));
        }
    }

    #[test]
    fn selected_launch_checks_the_quoted_shell_line_even_when_the_write_fits() {
        for (shell, limit) in [
            (ShellKind::Posix, POSIX_COMMAND_BYTES),
            (ShellKind::Fish, POSIX_COMMAND_BYTES),
            (ShellKind::Cmd, 8191),
        ] {
            // The base argument needs quoting. The supplementary character costs
            // four UTF-8 bytes on a POSIX tty and two UTF-16 units in cmd.exe.
            let mut p = plan("agent", &[" a🦀", "--model", "chosen", "--effort", "high"]);
            let base = p.command_line(shell).unwrap();
            let size = match shell {
                ShellKind::Posix | ShellKind::Fish => base.len(),
                ShellKind::Cmd => base.encode_utf16().count(),
            };
            p.args[0].push_str(&"x".repeat(limit - size));
            assert!(p.launch_line(shell, Some(1024 * 1024)).is_ok());
            p.args[0].push('x');
            assert!(matches!(
                p.launch_line(shell, Some(1024 * 1024)),
                Err(Error::InvalidInput(_))
            ));
        }
    }

    #[test]
    fn lines_end_with_lf_on_unix_and_cr_in_cmd() {
        assert_eq!(ShellKind::Posix.line_terminator(), "\n");
        assert_eq!(ShellKind::Fish.line_terminator(), "\n");
        assert_eq!(ShellKind::Cmd.line_terminator(), "\r");
        let native = if cfg!(windows) {
            ShellKind::Cmd
        } else {
            ShellKind::Posix
        };
        assert_eq!(ShellKind::native(), native);
    }

    #[test]
    fn a_posix_line_is_cleared_with_one_ctrl_u_and_cmd_has_no_clear() {
        assert_eq!(ShellKind::Posix.clear_line(), Some(" \u{15}"));
        assert_eq!(ShellKind::Fish.clear_line(), Some(" \u{15}"));
        assert_eq!(ShellKind::Cmd.clear_line(), None);
    }

    #[test]
    fn posix_quotes_only_what_needs_it() {
        let q = |a: &str| ShellKind::Posix.quote(a).unwrap();
        assert_eq!(
            q("check_for_update_on_startup=false"),
            "check_for_update_on_startup=false"
        );
        assert_eq!(q("--mode"), "--mode");
        assert_eq!(q("/a/b.c:d@e%f+g,h-i_j"), "/a/b.c:d@e%f+g,h-i_j");
        assert_eq!(q("a b"), "'a b'");
        assert_eq!(q("it's"), r"'it'\''s'");
        assert_eq!(q(""), "''");
        assert_eq!(q("~/x"), "'~/x'");
        assert_eq!(q("$HOME"), "'$HOME'");
        assert_eq!(q("a\"b\\c"), "'a\"b\\c'");
        assert_eq!(q("ü"), "'ü'");
        assert_eq!(q("=cmd"), "'=cmd'", "zsh expands a leading `=`");
        assert_eq!(q("a=b"), "a=b");
    }

    #[test]
    fn cmd_quotes_by_the_msvc_rules() {
        let q = |a: &str| ShellKind::Cmd.quote(a).unwrap();
        assert_eq!(
            q("check_for_update_on_startup=false"),
            "check_for_update_on_startup=false"
        );
        assert_eq!(q("a b"), "\"a b\"");
        assert_eq!(q(""), "\"\"");
        assert_eq!(q("say \"hi\""), r#""say \"hi\"""#);
        assert_eq!(q(r"C:\Program Files\x\"), r#""C:\Program Files\x\\""#);
        assert_eq!(q(r#"a\"b c"#), r#""a\\\"b c""#);
        assert_eq!(q(r"a\b c"), r#""a\b c""#);
    }

    #[test]
    fn cmd_refuses_what_it_would_interpret() {
        for arg in ["100%", "a^b", "a&b", "a|b", "a<b", "a>b", "wow!", "%PATH%"] {
            let err = ShellKind::Cmd.quote(arg).unwrap_err();
            assert!(matches!(err, Error::InvalidInput(_)), "{arg}: {err}");
        }
        // POSIX single quotes keep them literal.
        assert_eq!(ShellKind::Posix.quote("a&b|c").unwrap(), "'a&b|c'");
    }

    #[test]
    fn all_shell_kinds_refuse_control_characters() {
        for arg in [
            "a\nb",
            "a\rb",
            "a\u{0}b",
            "a\tb",
            "a\u{1b}[Ab",
            "\u{7f}",
            "\u{9b}",
        ] {
            for shell in [ShellKind::Posix, ShellKind::Fish, ShellKind::Cmd] {
                let err = shell.quote(arg).unwrap_err();
                assert!(matches!(err, Error::InvalidInput(_)), "{shell:?} {arg:?}");
            }
        }
    }

    #[test]
    fn a_login_shell_command_quotes_each_word_for_the_named_shell() {
        let words = ["my agent", "--flag", r"a\b", "it's", "", "%self"];
        assert_eq!(
            login_shell_command("/bin/zsh", words).unwrap(),
            r"'my agent' --flag 'a\b' 'it'\''s' '' %self"
        );
        assert_eq!(
            login_shell_command("/opt/homebrew/bin/fish", words).unwrap(),
            r"'my agent' --flag 'a\\b' 'it\'s' '' '%self'"
        );
        assert_eq!(
            login_shell_command("/bin/sh", ["claude", "--version"]).unwrap(),
            "claude --version",
            "plain words stay bare"
        );
        for shell in ["/bin/zsh", "/usr/bin/fish"] {
            let err = login_shell_command(shell, ["agent", "a\nb"]).unwrap_err();
            assert!(matches!(err, Error::InvalidInput(_)), "{shell}: {err}");
        }
    }

    #[test]
    fn a_command_line_quotes_every_word() {
        let p = plan("my agent", &["--flag", "two words", ""]);
        assert_eq!(
            p.command_line(ShellKind::Posix).unwrap(),
            "'my agent' --flag 'two words' ''"
        );
        assert_eq!(
            p.command_line(ShellKind::Cmd).unwrap(),
            r#""my agent" --flag "two words" """#
        );
        let err = plan("", &[]).command_line(ShellKind::Posix).unwrap_err();
        assert!(matches!(err, Error::InvalidInput(_)));
        let err = plan("x", &["a\nb"])
            .command_line(ShellKind::Posix)
            .unwrap_err();
        assert!(matches!(err, Error::InvalidInput(_)));
    }

    #[test]
    fn permissions_pick_the_args_and_env() {
        let unattended = LaunchPlan::new("a").with_permissions(
            &Permissions::Unattended,
            &["--yes"],
            &[("K", "v")],
        );
        assert_eq!(unattended.args, ["--yes"]);
        assert_eq!(unattended.env_defaults, [("K".into(), "v".into())]);
        assert!(unattended.env.is_empty());

        let default = LaunchPlan::new("a").with_permissions(
            &Permissions::AgentDefault,
            &["--yes"],
            &[("K", "v")],
        );
        assert!(default.args.is_empty() && default.env.is_empty());
        assert!(default.env_defaults.is_empty());

        let custom = Permissions::Custom {
            args: vec!["--mine".into()],
            env: vec![("M".into(), "1".into())],
        };
        let custom = LaunchPlan::new("a").with_permissions(&custom, &["--yes"], &[("K", "v")]);
        assert_eq!(custom.args, ["--mine"]);
        assert_eq!(custom.env, [("M".into(), "1".into())]);
        assert!(custom.env_defaults.is_empty());
    }

    #[test]
    fn env_defaults_yield_to_the_host_and_env_overrides_it() {
        let mut p = LaunchPlan::new("a");
        p.env_defaults = vec![("DEF".into(), "plan".into()), ("NEW".into(), "plan".into())];
        p.env = vec![("ALWAYS".into(), "plan".into())];
        let mut policy = EnvPolicy::default();
        policy.set("DEF", "user").set("ALWAYS", "user");
        p.merge_env_into(&mut policy);
        let value = |k: &str| {
            policy
                .set
                .iter()
                .rev()
                .find(|(key, _)| key == k)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(value("DEF"), Some(OsString::from("user")));
        assert_eq!(value("NEW"), Some(OsString::from("plan")));
        assert_eq!(value("ALWAYS"), Some(OsString::from("plan")));
    }

    #[test]
    fn toml_strings_escape_quotes_backslashes_and_controls() {
        assert_eq!(toml_basic_string("/tmp/a b"), r#""/tmp/a b""#);
        assert_eq!(toml_basic_string(r#"a"b\c"#), r#""a\"b\\c""#);
        assert_eq!(toml_basic_string("a\nb\tc"), r#""a\u000Ab\u0009c""#);
        assert!(ShellKind::Posix.quote(&toml_basic_string("x\ny")).is_ok());
    }

    #[test]
    fn debug_never_prints_env_values() {
        let mut p = LaunchPlan::new("a");
        p.env = vec![("TOKEN".into(), "secret-1".into())];
        p.env_defaults = vec![("OTHER".into(), "secret-2".into())];
        let shown = format!("{p:?}");
        assert!(
            shown.contains("TOKEN") && shown.contains("OTHER"),
            "{shown}"
        );
        assert!(!shown.contains("secret"), "{shown}");
    }
}
