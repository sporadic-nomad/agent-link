//! Applies a launch's environment again after the login shell's startup files have run
//! (feature `agent`). Without this, they can change anything that the launch set or removed.
//!
//! Add a [`FinalEnv`] to a launch with `rpc::RpcSpawn::with_final_env` (feature `rpc`),
//! which every native adapter accepts. **Launches without one haven't changed.** It holds
//! the exact final `PATH` from [`find_program`](crate::program::find_program), and
//! inherited names to remove. When the process starts, the step works out the rest from the
//! complete [`EnvPolicy`], including the launch's own values, tools and adapter changes:
//!
//! - Every variable that the policy sets gets that exact value, even if it isn't UTF-8.
//!   If a name is set twice, the last value is used.
//! - Every variable that the policy removes stays removed. **As always, that wins over a
//!   value.** A value wins only over [`FinalEnv::without_inherited`].
//! - `PATH` is the final one, as it is. It already includes `path_prepend`.
//! - All other variables from startup files stay, apart from the limits below.
//!
//! **Unix login shells:** the login shell uses `exec` to run one fixed `/bin/sh` script
//! through `env`, and the script uses `exec` to start the program. So the process ID, group
//! and cleanup don't change. Values go through temporary variables with random names.
//! **They're never in arguments, where other processes could see them, and the script never
//! prints them.** It removes the temporary variables. It also checks that each value
//! survives, and otherwise stops without starting the program. **This isn't protection
//! against a hostile login shell or startup file**, which can already change what a launch
//! runs.
//!
//! **The program's path and its arguments go through temporary variables too.** The login
//! shell's line then holds only fixed text and names, all ASCII. In locales such as
//! Shift-JIS, Big5, GBK and EUC, Bash and ksh misread a line with other text in it, and can
//! run part of an argument as code. No quoting prevents that. The script reads the
//! variables in the `C` locale, and stops if one is gone.
//!
//! **`SHELLOPTS` is never passed on.** An inherited one is removed before the login shell
//! starts, because its `xtrace` would print values that startup files use. `env` removes one
//! that a startup file exports. If it includes `history`, which an interactive Bash always
//! turns on, the next Bash can cut the user's history file down as it starts.
//!
//! **Windows, or no login shell:** the same final values are set directly, and `SHELLOPTS`
//! is left alone.
//!
//! # Names
//!
//! Before anything starts, a launch fails with an [`EnvNameError`] if a name is invalid or
//! is listed twice in [`FinalEnv`]. With a login shell, it also fails if a name can't be
//! set or removed. Every shell that can be `/bin/sh` manages some names itself, such as
//! `UID` and `RANDOM`. [`check_name`] finds the ones that can't be set, and gives the same
//! answer on every platform. `SHELLOPTS` can't be set, but it can be removed, because
//! `/bin/sh` never gets it. So a lookup and a launch can use the same policy.
//!
//! # Limits
//!
//! - **`/bin/sh` can replace, add or drop variables that it manages**, unless they're
//!   configured. Examples are `PWD`, `OLDPWD`, `SHLVL`, `_` and `IFS` in most shells, `PS1`
//!   and `BASH_VERSION` in Bash, and `OSTYPE` and `TTY` in Zsh. Bash sets an exported
//!   `BASH_EXECUTION_STRING` to the script, which has no values in it, and an exported
//!   `POSIXLY_CORRECT` to `y`. dash and Zsh drop names that aren't only letters, digits and
//!   `_`. Bash drops exported functions that it can't read, such as ones that use newer
//!   syntax than its own version, and prints part of them.
//! - **On macOS, `env` and `/bin/sh` are protected, so `DYLD_` variables from startup files
//!   are lost.** Inherited ones are too, even with a login shell that isn't protected and
//!   would otherwise keep them, such as Homebrew's Bash. Configured ones reach the program.
//! - **Launches without this step still have their arguments in the login shell's line.**
//!   With Bash or ksh as the login shell, and a locale such as Shift-JIS, Big5, GBK or EUC,
//!   an argument that isn't ASCII can then fail the launch, change other arguments, or run
//!   as code. The same goes for a launch line typed into a terminal's shell.
//! - **Startup files can still print values themselves.** One that turns `xtrace` on prints
//!   any value that it uses. A shell can also print a configured locale that it can't use
//!   as it starts. Both happen before the script.

use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::Command;

use crate::env::{EnvPolicy, same_key};
use crate::error::{Error, Result};

const PATH_KEY: &str = "PATH";

/// What a launch needs for the final step, besides its own environment. See the
/// [module docs](self).
///
/// ```
/// use agent_link::agent::ProfileRegistry;
/// use agent_link::final_env::FinalEnv;
///
/// # let found_path = "/usr/bin:/bin";
/// // `found_path` is `path` from `program::find_program`.
/// let profile = ProfileRegistry::builtin().get("claude").expect("a built-in profile");
/// let final_env = FinalEnv::new(found_path)
///     .without_inherited(profile.api_key_env())
///     .without_inherited(profile.login_storage_env());
/// ```
///
/// `Debug` hides `PATH`. The names are checked when the launch is built.
pub struct FinalEnv {
    path: OsString,
    remove: Vec<OsString>,
    #[cfg(unix)]
    pub(crate) exec_failure_marker: Option<String>,
}

/// Hides `path`: it's an environment value, and this can reach a log.
impl std::fmt::Debug for FinalEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FinalEnv")
            .field("path", &"[redacted]")
            .field("remove", &self.remove)
            .finish()
    }
}

/// Why a launch can't use a variable name. Errors never include a value.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum EnvNameError {
    /// Not a name that can be used. With a login shell, and for [`check_name`], that means
    /// ASCII letters, digits and `_`, and no digit first. Otherwise, it can't be empty or
    /// contain `=` or NUL.
    #[error("{name:?} is not a valid environment variable name")]
    Invalid {
        /// The text before any `=`, so that a whole assignment doesn't show its value.
        name: String,
    },
    /// [`FinalEnv`] removes the same name twice, or removes `PATH`, which it sets.
    #[error("the environment variable {name} is listed more than once")]
    Duplicate {
        /// The name.
        name: String,
    },
    /// A shell would reject or change the value, or do something else with it.
    #[error("the environment variable {name} can't be set, because a shell manages it")]
    CannotSet {
        /// The name.
        name: String,
    },
    /// A shell would refuse, or set it again.
    #[error("the environment variable {name} can't be removed, because a shell manages it")]
    CannotRemove {
        /// The name.
        name: String,
    },
}

/// Checks a name that could be configured, before it's saved. The answer is the same on
/// every platform, even where a launch could use the name. The list of names can grow.
///
/// ```
/// use agent_link::final_env::{EnvNameError, check_name};
///
/// assert!(check_name("MY_KEY").is_ok());
/// assert!(matches!(check_name("UID"), Err(EnvNameError::CannotSet { .. })));
/// assert!(matches!(check_name("MY-KEY"), Err(EnvNameError::Invalid { .. })));
/// ```
///
/// # Errors
///
/// [`EnvNameError::Invalid`], or [`EnvNameError::CannotSet`] if a login-shell launch can't
/// keep the exact value.
pub fn check_name(name: &str) -> Result<(), EnvNameError> {
    let name = shell_name(OsStr::new(name))?;
    if CANNOT_SET.contains(&name) {
        return Err(EnvNameError::CannotSet { name: name.into() });
    }
    Ok(())
}

/// Names that a shell can't be trusted to set. The tests compare this list with every
/// installed shell that could be `/bin/sh`.
///
/// - **Managed by a shell:** at least one can't pass on ordinary values, or changes them
///   later. For Bash and dash, the usual choices for `/bin/sh`, any changed value counts.
///   Zsh and ksh also treat some names as numbers, such as `COLUMNS`, but plain numbers get
///   through. Those names aren't listed, because the script stops if a value changes.
/// - **`HISTFILESIZE`:** as soon as it's set, Bash cuts the user's `HISTFILE` down to that
///   size.
/// - **`BASH_XTRACEFD`:** changing it can close the program's own output.
/// - **`IFS`:** Bash 3.2 splits the program's arguments by some values. No shell uses an
///   inherited one, so nothing needs it.
/// - **`REPORTMEMORY` and `REPORTTIME`:** Zsh prints a value that it can't read as a number.
/// - **`ARGV0`:** Zsh starts the next program under this name, and then drops it.
/// - **`UID`, `EUID`, `GID`, `EGID` and `USERNAME`:** Zsh tries to switch to that user or
///   group.
const CANNOT_SET: &[&str] = &[
    "ARGV0",
    "A__z",
    "BASHOPTS",
    "BASHPID",
    "BASH_ALIASES",
    "BASH_ARGC",
    "BASH_ARGV",
    "BASH_CMDS",
    "BASH_COMMAND",
    "BASH_LINENO",
    "BASH_MONOSECONDS",
    "BASH_SOURCE",
    "BASH_SUBSHELL",
    "BASH_VERSINFO",
    "BASH_XTRACEFD",
    "DIRSTACK",
    "EGID",
    "EPOCHREALTIME",
    "EPOCHSECONDS",
    "ERRNO",
    "EUID",
    "FUNCNAME",
    "GID",
    "GROUPS",
    "HISTCMD",
    "HISTFILESIZE",
    "IFS",
    "KSH_VERSION",
    "LINENO",
    "OPTIND",
    "PIPESTATUS",
    "PPID",
    "RANDOM",
    "REPORTMEMORY",
    "REPORTTIME",
    "SECONDS",
    "SHELLOPTS",
    "SHLVL",
    "SRANDOM",
    "TTYIDLE",
    "UID",
    "USERNAME",
    "ZSH_EVAL_CONTEXT",
    "ZSH_SUBSHELL",
    "_",
    "signals",
];

/// Names that at least one shell can't remove: they're read-only, can't be unset, or are set
/// again for each program. Removing `BASH_XTRACEFD` can close the program's own output.
/// Tested in the same way as [`CANNOT_SET`], which includes all of them. A launch still
/// removes `SHELLOPTS`, without the script, because `/bin/sh` never gets it.
#[cfg(any(unix, test))]
const CANNOT_REMOVE: &[&str] = &[
    "A__z",
    "BASHOPTS",
    "BASH_ARGC",
    "BASH_ARGV",
    "BASH_LINENO",
    "BASH_SOURCE",
    "BASH_VERSINFO",
    "BASH_XTRACEFD",
    "EUID",
    "HISTCMD",
    "KSH_VERSION",
    "LINENO",
    "OPTIND",
    "PPID",
    "SHELLOPTS",
    "SHLVL",
    "TTYIDLE",
    "UID",
    "ZSH_EVAL_CONTEXT",
    "ZSH_SUBSHELL",
    "_",
];

fn invalid(name: &OsStr) -> EnvNameError {
    let name = name.to_string_lossy();
    let name = name.split('=').next().unwrap_or_default().to_owned();
    EnvNameError::Invalid { name }
}

/// A name that every shell accepts, and that `eval` can't read as anything else.
fn shell_name(name: &OsStr) -> Result<&str, EnvNameError> {
    name.to_str()
        .filter(|name| !name.starts_with(|c: char| c.is_ascii_digit()) && !name.is_empty())
        .filter(|name| name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
        .ok_or_else(|| invalid(name))
}

/// A name that a process's environment can hold.
fn check_direct_name(name: &OsStr) -> Result<(), EnvNameError> {
    let bytes = name.as_encoded_bytes();
    if bytes.is_empty() || bytes.contains(&b'=') || bytes.contains(&0) {
        return Err(invalid(name));
    }
    Ok(())
}

/// Everything the step does. No name is in both lists.
struct Changes<'a> {
    set: Vec<(&'a OsStr, &'a OsStr)>,
    remove: Vec<&'a OsStr>,
}

impl FinalEnv {
    /// `path` is the process's exact final `PATH`. Use
    /// [`ResolvedProgram::path`](crate::program::ResolvedProgram::path), from a lookup with
    /// the launch's complete environment.
    pub fn new(path: impl Into<OsString>) -> Self {
        Self {
            path: path.into(),
            remove: Vec::new(),
            #[cfg(unix)]
            exec_failure_marker: None,
        }
    }

    /// Also removes these names, whether they're inherited or come from a startup file.
    /// **Unlike [`EnvPolicy::remove`], a value that the policy sets wins.** Startup files
    /// don't get the inherited values either. Can be called more than once, but each name
    /// can be listed only once, and never `PATH`.
    #[must_use]
    pub fn without_inherited(
        mut self,
        names: impl IntoIterator<Item = impl Into<OsString>>,
    ) -> Self {
        self.remove.extend(names.into_iter().map(Into::into));
        self
    }

    /// The command that starts `program` with the final environment. **This is the only way
    /// to use the step, so that every launch and check does the same thing.**
    ///
    /// `policy` must be complete, after every launch, tool and adapter change. On Unix,
    /// `shell` is the login shell, and `None` sets the final values directly, which Windows
    /// always does. The caller adds the working folder, input, output and isolation.
    ///
    /// `program` must be an absolute path, which a lookup returns. A shell would search for
    /// a name again, perhaps in the working folder, and Zsh could run a builtin instead.
    // Used by RPC launches, and by probes of a `ProbeTarget`.
    #[cfg_attr(not(any(feature = "rpc", feature = "probe")), allow(dead_code))]
    pub(crate) fn command<'a>(
        &self,
        shell: Option<&str>,
        program: &Path,
        args: impl IntoIterator<Item = &'a str>,
        policy: &EnvPolicy,
    ) -> Result<Command> {
        Self::check_program(program)?;
        let changes = self.changes(policy)?;
        #[cfg(unix)]
        if let Some(shell) = shell {
            return self.login_shell_command(shell, program, args, policy, &changes);
        }
        #[cfg(not(unix))]
        let _ = shell;
        for name in changes.names() {
            check_direct_name(name)?;
        }
        let mut command = Command::new(program);
        command.args(args);
        policy.apply(&mut command);
        for name in changes.remove {
            command.env_remove(name);
        }
        command.envs(changes.set);
        Ok(command)
    }

    #[cfg_attr(not(any(feature = "rpc", feature = "probe")), allow(dead_code))]
    pub(crate) fn check_program(program: &Path) -> Result<()> {
        if program.is_absolute() {
            return Ok(());
        }
        Err(Error::InvalidInput(
            "the final environment step needs the program's absolute path".into(),
        ))
    }

    /// Resolves the policy first, so that its removals win.
    fn changes<'a>(&'a self, policy: &'a EnvPolicy) -> Result<Changes<'a>, EnvNameError> {
        let path_key = OsStr::new(PATH_KEY);
        for (i, name) in self.remove.iter().enumerate() {
            check_direct_name(name)?;
            let mut earlier = self.remove[..i].iter();
            if same_key(name, path_key) || earlier.any(|other| same_key(name, other)) {
                let name = name.to_string_lossy().into_owned();
                return Err(EnvNameError::Duplicate { name });
            }
        }
        let is_path = |name: &OsStr| same_key(name, path_key);
        let mut set: Vec<_> = policy.resolved_sets();
        set.retain(|(name, _)| !is_path(name));
        set.push((path_key, &self.path));
        let listed = self.remove.iter().filter(|name| !policy.sets(name));
        let remove = policy.remove.iter().filter(|name| !is_path(name));
        let remove = remove.chain(listed).map(OsString::as_os_str).collect();
        Ok(Changes { set, remove })
    }

    #[cfg(unix)]
    #[cfg_attr(not(any(feature = "rpc", feature = "probe")), allow(dead_code))]
    fn login_shell_command<'a>(
        &self,
        shell: &str,
        program: &Path,
        args: impl IntoIterator<Item = &'a str>,
        policy: &EnvPolicy,
        changes: &Changes<'_>,
    ) -> Result<Command> {
        use crate::agent::launch::{
            SHELL_OPTIONS, check_script_text, login_shell_script, random_word, remove_shell_options,
        };

        let program = program.to_str().ok_or_else(|| {
            Error::InvalidInput("a login shell needs a program path in UTF-8".into())
        })?;
        // The program and its arguments, which never go on the login shell's line.
        let mut command_words = vec![program];
        for arg in args {
            command_words.push(arg);
        }
        for word in &command_words {
            check_script_text(word)?;
        }
        // Random, so nothing else uses these names. Fish treats names that end in `PATH` as
        // lists, so none does.
        let prefix = format!("AGENT_LINK_FINAL_{}", random_word());
        let temporary: Vec<String> = (0..changes.set.len())
            .map(|i| format!("{prefix}_{i}"))
            .collect();
        let command_names: Vec<String> = (0..command_words.len())
            .map(|i| format!("{prefix}_ARG_{i}"))
            .collect();
        let locale = format!("{prefix}_LOCALE");
        let mut words = Vec::new();
        for name in &changes.remove {
            let name = shell_name(name)?;
            // `/bin/sh` never gets it, so there's nothing to remove, which Bash would refuse.
            // The login shell doesn't get it either, as with every other listed name.
            if name == SHELL_OPTIONS {
                continue;
            }
            if CANNOT_REMOVE.contains(&name) {
                return Err(EnvNameError::CannotRemove { name: name.into() }.into());
            }
            words.push(name);
        }
        words.push("--");
        for ((name, _), temporary) in changes.set.iter().zip(&temporary) {
            let name = shell_name(name)?;
            check_name(name)?;
            words.extend([name, temporary]);
        }
        let command_text = command_words_text(&command_names);
        let command_names_text = command_names.join(" ");
        words.extend(["--", &locale, &command_text, &command_names_text]);
        let marked = self
            .exec_failure_marker
            .as_ref()
            .map(|marker| PROBE_SCRIPT.replace("AGENT_LINK_EXEC_MARKER", marker));
        let line = login_shell_script(shell, marked.as_deref().unwrap_or(SCRIPT), words)?;
        let (shell, shell_args) = crate::shell::login_shell_argv(shell, &line);

        let mut command = Command::new(shell);
        command.args(shell_args);
        // Startup files get the same environment as without the step, except for an
        // inherited `SHELLOPTS` and the listed names.
        policy.apply(&mut command);
        remove_shell_options(&mut command, policy);
        for name in self.remove.iter().filter(|name| !policy.sets(name)) {
            command.env_remove(name);
        }
        let values = changes.set.iter().map(|(_, value)| value);
        command.envs(temporary.iter().zip(values));
        command.envs(command_names.iter().zip(&command_words));
        Ok(command)
    }
}

impl<'a> Changes<'a> {
    fn names(&self) -> impl Iterator<Item = &'a OsStr> + '_ {
        let set = self.set.iter().map(|(name, _)| *name);
        set.chain(self.remove.iter().copied())
    }
}

/// Arguments: the names to remove, `--`, each final name and its temporary one, `--`, a
/// private name for the locale, the text from [`command_words_text`], and the names of the
/// variables that it reads. **The program and its arguments are in those variables, never
/// in the line**: see [`login_shell_script`](crate::agent::launch::login_shell_script).
///
/// It's one line, because quoting refuses control characters. A working variable could
/// replace one with the same name, so its only one uses the private name, which is random.
/// It uses only reserved words, assignments and special builtins, which functions can't
/// replace in POSIX mode. `eval` only gets names that were checked, and never a value.
///
/// 1. **POSIX mode first, then `set +x`.** If Zsh has `ARGV0`, it starts Bash under another
///    name, and so not in POSIX mode. A function could then replace `set`, but not an
///    assignment. The output is hidden because tracing these two also expands `PS4`, which
///    can hold a value. `BASH_XTRACEFD` can send it to standard output.
/// 2. **`allexport` stays on**, so that the program's `SHELLOPTS` keeps it. But Bash exports
///    its own `POSIXLY_CORRECT` then, so this sets that again without exporting it.
/// 3. **Remove the names,** and stop if a shell refuses. Without `-v`, Bash could remove a
///    function with the same name. Without `POSIXLY_CORRECT`, Bash would leave POSIX mode,
///    so it's set again at once, but not exported. An assignment does that, so no function
///    can run in between.
/// 4. **Set and export each value,** check it, and remove its temporary variable. A startup
///    file can lose a temporary variable, and some shells change some values, so either one
///    stops the launch. Errors from the shell are hidden, because Bash and ksh can print
///    values that they can't use.
///    - The check is on the real variable. Setting it in a subshell first isn't enough: in
///      ksh, whether `LANG` is accepted depends on `LC_ALL`.
///    - The comparison runs in the `C` locale, except for `LC_ALL` itself. In some others,
///      Bash 3.2 can see a change that didn't happen, and ksh can fail to parse the next
///      `eval`. The subshell keeps that locale out of the program's environment.
/// 5. **Leave POSIX mode** if `SHELLOPTS` is exported and `POSIXLY_CORRECT` isn't. Otherwise,
///    every Bash that the program starts would use it. Functions could then replace the
///    commands after this, so those are removed first. This is only for Bash, whose own
///    `SHELLOPTS` lists `posix`. ksh 93u+ can loop forever in `export -p` if a value isn't
///    valid in its locale. The subshell is for another shell that inherited such a
///    `SHELLOPTS`. Other values can look like either name, but that only changes whether
///    this step runs.
/// 6. **Read the program and its arguments, and expand `"$@"`, in the `C` locale.** In some
///    others, Bash joins or changes arguments. `LC_ALL`, then `LC_CTYPE`, then `LANG`
///    decides the locale, so this sets the first one that isn't empty to `C`. One `eval`
///    then sets the arguments from their variables and removes those. It stops if one is
///    gone: the expansion fails, and ksh then only ends the `eval`, so `exit` follows. The
///    words are expanded before the assignment in front of `exec` puts the locale's value
///    back, so nothing that was unset has to be set. The private variable holds the value in
///    between, and isn't exported, even with `allexport`. If `exec` fails, Bash can go on
///    with `execfail`, and `shift` has already removed the program, so `exit` stops it from
///    running an argument.
///
///    If a shell prints something when the variable is set to its own value, it can't use
///    that locale, and an assignment in front of `exec` would print the value. It may still
///    use an earlier locale. So this sets `C`, then sets the value with errors hidden. That
///    fails, and the shell keeps using `C`. Only a usable locale leaves the variable as
///    `C`, which is how the last step knows to put the value back.
///
/// **Steps 1, 2 and 5 also handle a `SHELLOPTS` that never reaches `/bin/sh`:**
/// [`login_shell_script`](crate::agent::launch::login_shell_script) removes it, and fixes the
/// name. They stay as a second layer, and the tests still cover them.
///
/// `: "${2?…}"` prints each error, because `echo` isn't a special builtin. Zsh doesn't
/// expand `$1` inside it, so `eval` adds the checked name. It runs in a subshell, with
/// `exit 1` after it, because in ksh it only ends the `eval`.
#[cfg(unix)]
macro_rules! final_script {
    ($arm:expr,$on_failure:literal,$after_exec:literal) => {
        concat!(
            "{ POSIXLY_CORRECT=${POSIXLY_CORRECT-y}; set +x; } >/dev/null 2>&1; ",
            "case $- in *a*) set +a; unset -v POSIXLY_CORRECT; POSIXLY_CORRECT=y; set -a;; esac; ",
            "while :; do case $1 in --) shift; break;; ",
            "POSIXLY_CORRECT) case $- in *a*) ;; ",
            "*) unset -v POSIXLY_CORRECT; POSIXLY_CORRECT=y;; esac;; ",
            r#"*) unset -v "$1" || "#,
            r#"{ (set -- "$1"; eval ": \"\${2?agent-link: /bin/sh cannot remove $1}\""); "#,
            "exit 1; };; ",
            "esac; shift; done; ",
            "while :; do case $1 in --) shift; break;; esac; ",
            r#"eval "case \${$2+x} in x) ;; *) (exit 1);; esac" || "#,
            r#"{ (set -- "$1"; eval ": \"\${2?agent-link: the value of $1 was lost}\""); "#,
            "exit 1; }; ",
            r#"{ eval "$1=\$$2"; export "$1"; } 2>/dev/null; "#,
            "(case $1 in LC_ALL) ;; *) LC_ALL=C;; esac; ",
            r#"eval "case \$$1 in \"\$$2\") ;; *) exit 1;; esac") || "#,
            r#"{ (set -- "$1"; eval ": \"\${2?agent-link: /bin/sh cannot keep $1}\""); "#,
            "exit 1; }; ",
            r#"unset -v "$2"; shift 2; done; "#,
            "case ${SHELLOPTS-} in *posix*) case $(export -p) in *POSIXLY_CORRECT=*) ;; ",
            "*SHELLOPTS=*) unset -f eval exec exit set shift unset; ",
            "(set +o posix) 2>/dev/null && set +o posix;; esac;; esac; ",
            r#"case $- in *a*) set +a; eval "$1=\${LC_ALL:-\${LC_CTYPE:-\${LANG-}}}"; set -a;; "#,
            r#"*) eval "$1=\${LC_ALL:-\${LC_CTYPE:-\${LANG-}}}";; esac; "#,
            "case ${LC_ALL:+a}${LC_CTYPE:+c}${LANG:+l} in ",
            r#"a*) case $({ LC_ALL=$LC_ALL; } 2>&1) in "") LC_ALL=C;; "#,
            r#"*) eval "LC_ALL=C; { LC_ALL=\$$1; } 2>/dev/null";; esac;; "#,
            r#"c*) case $({ LC_CTYPE=$LC_CTYPE; } 2>&1) in "") LC_CTYPE=C;; "#,
            r#"*) eval "LC_CTYPE=C; { LC_CTYPE=\$$1; } 2>/dev/null";; esac;; "#,
            r#"l) case $({ LANG=$LANG; } 2>&1) in "") LANG=C;; "#,
            r#"*) eval "LANG=C; { LANG=\$$1; } 2>/dev/null";; esac;; "#,
            "esac; ",
            r#"eval "set -- $1 $2; unset -v $3" || exit 1; "#,
            $arm,
            "case ${LC_ALL:+a}${LC_CTYPE:+c}${LANG:+l} in ",
            r#"a*) case $LC_ALL in C) "#,
            r#"eval "shift; LC_ALL=\$$1 exec \"\$@\"; "#,
            $on_failure,
            r#"";; esac;; "#,
            r#"c*) case $LC_CTYPE in C) "#,
            r#"eval "shift; LC_CTYPE=\$$1 exec \"\$@\"; "#,
            $on_failure,
            r#"";; esac;; "#,
            r#"l) case $LANG in C) "#,
            r#"eval "shift; LANG=\$$1 exec \"\$@\"; "#,
            $on_failure,
            r#"";; esac;; "#,
            r#"esac; shift; exec "$@""#,
            $after_exec
        )
    };
}
#[cfg(unix)]
const SCRIPT: &str = final_script!("", "exit 127", "");
// A successful exec discards the trap, even when the program later exits 127.
// Bash needs execfail to return control here. Test for its builtin in a subshell
// so an inherited function remains available to the CLI. Shells that neither
// return nor run EXIT on a failed exec (notably zsh and ksh) stay inconclusive.
#[cfg(unix)]
const PROBE_SCRIPT: &str = final_script!(
    concat!(
        "case $(unset -f type; PATH=/dev/null; type -t shopt 2>/dev/null) in ",
        "builtin) shopt -s execfail;; ",
        "*) case $(unset -f type; PATH=/dev/null; type -t trap 2>/dev/null) in ",
        "function) :;; *) trap '/bin/echo AGENT_LINK_EXEC_MARKER >&2' 0;; esac;; esac; "
    ),
    "/bin/echo AGENT_LINK_EXEC_MARKER >&2; exit 127",
    "; /bin/echo AGENT_LINK_EXEC_MARKER >&2; exit 127"
);

/// What the script evaluates to get the program and its arguments from `names`, and to stop
/// if one is gone. Only names that this module made up go into it.
#[cfg(unix)]
fn command_words_text(names: &[String]) -> String {
    let words = names
        .iter()
        .map(|name| format!("\"${{{name}?agent-link: an argument was lost}}\""));
    words.collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests;
