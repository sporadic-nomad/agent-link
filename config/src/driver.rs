//! What each agent supports. Everything that a profile knows comes from the profile, and
//! [`Driver`] adds only what it can't say.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use agent_link::agent::{
    AgentProfile, DirectLaunchBuilder, ModelChoice, RpcLaunchOptions, SeparationEvidence, profiles,
};
use serde::Serialize;

use crate::field::{self, FieldDescriptor, FieldProblem, FieldTarget};
use crate::id::{MAX_DRIVER_ID, account_driver, is_id};

/// An operating system and architecture. Account support depends on both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Platform {
    os: &'static str,
    arch: &'static str,
}

impl Platform {
    /// The names are the ones in [`std::env::consts`], such as `macos` and `aarch64`.
    pub const fn new(os: &'static str, arch: &'static str) -> Self {
        Self { os, arch }
    }

    /// The platform that this program was built for.
    pub const fn current() -> Self {
        Self::new(std::env::consts::OS, std::env::consts::ARCH)
    }
}

/// How the host runs an agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Transport {
    /// The app talks to the agent over stdio.
    AppSession,
    /// The operator uses the agent in a terminal.
    Terminal,
}

/// What launches on one transport can apply. **Offer nothing else there**, even if a model
/// lookup lists it. Hosts can always choose the program.
///
/// **This doesn't mean that the CLI was seen to use a choice.** For built-ins, the options
/// come from each CLI's help or source, and tests check only the arguments. The exception
/// is the model and effort in new Codex app session threads, which were tested live
/// (0.172.0).
///
/// **Accepting a choice may not be enough.** For example, the model and effort in a Codex
/// app session launch apply only to new threads. A resumed thread keeps its saved ones
/// (0.172.0), so the host must also send them in its thread parameters, which hasn't been
/// tested live.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct TransportSupport {
    /// Whether the model can be chosen.
    pub model: bool,
    /// The efforts that can be chosen with a model, in the order they were listed. The
    /// model itself may support fewer.
    pub efforts: Vec<String>,
    /// Whether the operator's extra arguments can be added. Terminals always allow them.
    /// App sessions need
    /// [`RpcOverrides::extra_args`](agent_link::agent::RpcOverrides::extra_args).
    /// Registration tries no extra arguments, so check the real ones before each launch.
    pub extra_args: bool,
    /// Whether MCP servers can be attached: whether the profile has an MCP mapping
    /// ([`AgentProfile::mcp_backend`]) for this transport. Among the built-ins, that's
    /// Claude, Codex and Pi everywhere, and OpenCode only in app sessions.
    pub mcp: bool,
}

/// How an operator signs in to an agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SignInSupport {
    /// There's no known command.
    None,
    /// A complete command.
    Command,
    /// A command that needs the name of a provider.
    NeedsProvider,
}

/// Everything a settings UI needs to know about one agent. It has no secrets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct DriverDescriptor {
    #[serde(skip)]
    pub(crate) version_line: Option<crate::version::VersionLine>,
    // Only built-in argument diagnostics are audited for display.
    #[serde(skip)]
    pub(crate) audited_argument_errors: bool,
    /// The profile's ID, which is also the ID of the driver's built-in instance.
    pub id: String,
    /// The agent's name for people.
    pub display_name: String,
    /// The agent's home page.
    pub homepage: Option<String>,
    /// The programs to look for, in order, unless the operator chooses one.
    pub launchers: Vec<String>,
    /// The variable that moves the config folder. Without one, the folder can't be chosen.
    pub config_dir_env: Option<String>,
    /// What each available transport supports. A missing one isn't available.
    pub transports: BTreeMap<Transport, TransportSupport>,
    /// How to sign in.
    pub sign_in: SignInSupport,
    /// Whether a real test on this platform kept separate logins. **Extra accounts need
    /// this, but it isn't enough**: the installed CLI's version must be allowed too.
    pub accounts: bool,
    /// Whether the agent hasn't been tested, so the UI should say so. That's if the host says
    /// so, or if the profile's
    /// [`compatibility`](AgentProfile::compatibility) has no evidence. Evidence covers only
    /// what it records, so `false` doesn't mean that everything was tested.
    pub untested: bool,
    /// The driver's own settings, in the order to show them.
    pub fields: Vec<FieldDescriptor>,
}

impl DriverDescriptor {
    /// Whether a model can be saved for at least one transport.
    pub(crate) fn offers_model(&self) -> bool {
        self.transports.values().any(|launch| launch.model)
    }

    /// Whether an effort can be saved for at least one transport.
    pub(crate) fn offers_effort(&self, effort: &str) -> bool {
        self.transports
            .values()
            .any(|launch| launch.efforts.iter().any(|e| e == effort))
    }

    /// What `transport` supports, or `None` if it isn't available.
    pub fn transport(&self, transport: Transport) -> Option<&TransportSupport> {
        self.transports.get(&transport)
    }
}

/// An agent to [register](DriverRegistry::register): its profile, and what the profile
/// can't say. By default, it has no fields, offers the profile's efforts, has a terminal
/// and is untested only if the profile has no evidence.
#[derive(Clone)]
pub struct Driver {
    version_line: Option<crate::version::VersionLine>,
    profile: Arc<dyn AgentProfile>,
    fields: Vec<FieldDescriptor>,
    /// `None` means the ones that the profile lists.
    efforts: Option<Vec<String>>,
    audited_argument_errors: bool,
    sample_model: String,
    terminal: bool,
    terminal_model: bool,
    untested: bool,
}

impl Driver {
    /// A driver for `profile`.
    pub fn new(profile: Arc<dyn AgentProfile>) -> Self {
        Self {
            profile,
            fields: Vec::new(),
            version_line: None,
            efforts: None,
            audited_argument_errors: false,
            sample_model: "model".into(),
            terminal: true,
            terminal_model: true,
            untested: false,
        }
    }

    /// Match a whole version line with these literal boundaries around three dotted numbers.
    #[must_use]
    pub fn with_version_line(mut self, prefix: &'static str, suffix: &'static str) -> Self {
        self.version_line = Some(crate::version::VersionLine::Number { prefix, suffix });
        self
    }

    /// Adds a field after the others.
    #[must_use]
    pub fn with_field(mut self, field: FieldDescriptor) -> Self {
        self.fields.push(field);
        self
    }

    /// Sets the efforts to offer, instead of [`AgentProfile::efforts`]. Each transport
    /// leaves out repeated ones and any that its launches refuse. **List only tested
    /// efforts**, because a profile may accept any name.
    #[must_use]
    pub fn with_efforts(mut self, efforts: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.efforts = Some(efforts.into_iter().map(Into::into).collect());
        self
    }

    /// Sets the model name that registration tries, to find out whether launches accept a
    /// model and each effort. Use this if the profile refuses the default, `model`, for
    /// example because it needs `provider/model`. Nothing is started.
    #[must_use]
    pub fn with_sample_model(mut self, model: impl Into<String>) -> Self {
        self.sample_model = model.into();
        self
    }

    /// Doesn't offer terminals, for an agent that only runs over stdio. A profile's default
    /// [`launch`](AgentProfile::launch) always works, so it can't say this itself.
    #[must_use]
    pub fn without_terminal(mut self) -> Self {
        self.terminal = false;
        self
    }

    /// Doesn't offer a model in terminals, for a profile whose model arguments haven't been
    /// tested there.
    #[must_use]
    pub fn without_terminal_model(mut self) -> Self {
        self.terminal_model = false;
        self
    }

    /// Marks the agent as untested, whatever evidence its profile has.
    #[must_use]
    pub fn untested(mut self) -> Self {
        self.untested = true;
        self
    }

    /// Adds this crate's choices to a built-in profile.
    fn builtin(profile: Arc<dyn AgentProfile>) -> Self {
        let id = profile.id().to_owned();
        let mut driver = Self::new(profile);
        use crate::version::VersionLine;
        driver = match id.as_str() {
            "claude" => driver.with_version_line("", " (Claude Code)"),
            "codex" => driver.with_version_line("codex-cli ", ""),
            "opencode" => {
                driver.version_line = Some(VersionLine::OpenCode);
                driver
            }
            "pi" | "antigravity" => driver.with_version_line("", ""),
            "cursor" => {
                driver.version_line = Some(VersionLine::CursorBuild);
                driver
            }
            _ => driver,
        };
        match id.as_str() {
            "claude" => driver.with_field(
                FieldDescriptor::integer(
                    "auto_compact_window",
                    "Auto-compact after",
                    FieldTarget::argument("--autocompact"),
                    100_000,
                    1_000_000,
                )
                .with_description(
                    "Compact after 100,000 to 1,000,000 tokens. Leave blank to use Claude's default.",
                )
                .with_placeholder("e.g. 300000")
                .reserving_env(["CLAUDE_CODE_AUTO_COMPACT_WINDOW"]),
            ),
            "cursor" => driver.untested().with_field(
                FieldDescriptor::password(
                    "api_key",
                    "API key",
                    FieldTarget::environment("CURSOR_API_KEY"),
                )
                .with_description("Leave blank to use Cursor's own sign-in."),
            ),
            // The profile's `-m` comes from 1.18.21's help. In 2.4.2's help, only the `mini`
            // and `run` subcommands have it, and terminals use neither.
            "opencode" => driver.without_terminal_model(),
            _ => driver,
        }
    }

    /// Asks the same builders that make real launches, with full access. They start nothing.
    /// Also returns every variable that those launches always set, whatever the host sets.
    fn transports(&self) -> (BTreeMap<Transport, TransportSupport>, BTreeSet<String>) {
        let profile = &*self.profile;
        let overrides = profile.rpc_overrides();
        let app_session = |model: Option<ModelChoice>| {
            // Launches always choose the program, so this needs `overrides.launcher`.
            let mut options = RpcLaunchOptions::default().with_launcher_override("program");
            options.model = model;
            let launch = crate::resolve::rpc_launch(profile, &options).ok()?;
            Some(launch.env)
        };
        let terminal = |model: Option<ModelChoice>| {
            if !self.terminal || (model.is_some() && !self.terminal_model) {
                return None;
            }
            let mut builder = DirectLaunchBuilder::new(profile, Path::new("."));
            if let Some(model) = model {
                builder = builder.with_model(model);
            }
            Some(builder.build().ok()?.env)
        };
        let mut launch_env = BTreeSet::new();
        let app_session = self.support(app_session, overrides.extra_args, &mut launch_env);
        let terminal = self.support(terminal, true, &mut launch_env);
        let transports = [
            (Transport::AppSession, app_session),
            (Transport::Terminal, terminal),
        ]
        .into_iter()
        .filter_map(|(transport, support)| {
            let mut support = support?;
            support.mcp = crate::mcp::backend(profile, transport).is_some();
            Some((transport, support))
        })
        .collect();
        (transports, launch_env)
    }

    /// `build` returns the variables that a launch with this model and effort always sets,
    /// or `None` if it can't be built. Their names are added to `launch_env`.
    fn support(
        &self,
        build: impl Fn(Option<ModelChoice>) -> Option<Vec<(String, String)>>,
        extra_args: bool,
        launch_env: &mut BTreeSet<String>,
    ) -> Option<TransportSupport> {
        let mut builds = |model| {
            let env = build(model);
            let built = env.is_some();
            launch_env.extend(env.into_iter().flatten().map(|(name, _)| name));
            built
        };
        if !builds(None) {
            return None;
        }
        let choice = || ModelChoice::new(&self.sample_model);
        let model = builds(Some(choice()));
        let listed = || self.profile.efforts().iter().map(ToString::to_string);
        let mut efforts = self.efforts.clone().unwrap_or_else(|| listed().collect());
        let mut seen = BTreeSet::new();
        efforts.retain(|effort| {
            model && seen.insert(effort.clone()) && builds(Some(choice().with_effort(effort)))
        });
        Some(TransportSupport {
            model,
            efforts,
            extra_args,
            // `transports` sets it for each one.
            mcp: false,
        })
    }

    fn describe(&self, platform: Platform) -> Result<DriverDescriptor, DriverError> {
        let profile = &*self.profile;
        let id = profile.id();
        if !is_id(id) || id.len() > MAX_DRIVER_ID || account_driver(id).is_some() {
            return Err(DriverError::InvalidId);
        }
        let (transports, launch_env) = self.transports();
        let mut fields = self.fields.clone();
        field::prepare(profile, &transports, &launch_env, &mut fields).map_err(
            |(at, problem)| DriverError::Field {
                driver: id.to_owned(),
                position: at + 1,
                problem,
            },
        )?;
        let launchers = match profile.launchers() {
            [] => vec![id.to_owned()],
            launchers => launchers.iter().map(ToString::to_string).collect(),
        };
        let sign_in = match profile.sign_in_command() {
            None => SignInSupport::None,
            Some(command) if command.needs_provider() => SignInSupport::NeedsProvider,
            Some(_) => SignInSupport::Command,
        };
        let passed_here = profile.separation_evidence().iter().any(|evidence| {
            matches!(evidence, SeparationEvidence::Passed { os, arch, .. }
                if Platform::new(os, arch) == platform)
        });
        Ok(DriverDescriptor {
            audited_argument_errors: self.audited_argument_errors,
            version_line: self.version_line,
            id: id.to_owned(),
            display_name: profile.display_name().to_owned(),
            homepage: profile.homepage().map(String::from),
            launchers,
            config_dir_env: profile.config_dir_env().map(String::from),
            transports,
            sign_in,
            accounts: passed_here && profile.config_dir_env().is_some(),
            untested: self.untested || profile.compatibility().evidence.is_empty(),
            fields,
        })
    }
}

/// Why a driver can't be registered. The only host text it holds is a valid driver ID.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum DriverError {
    /// The ID isn't valid, it's too long for extra accounts, or it looks like an extra
    /// account's.
    #[error(
        "a driver ID must start with a-z, contain only a-z, 0-9, _ and -, have at most \
         {MAX_DRIVER_ID} characters, and not end in _ and 16 hex digits"
    )]
    InvalidId,
    /// A driver with this ID is already registered. Replacing it could change which agent
    /// saved settings run.
    #[error("driver {0} is already registered")]
    Duplicate(String),
    /// One of its fields isn't valid.
    #[error("field {position} of driver {driver} isn't valid: {problem}")]
    Field {
        /// The driver's ID.
        driver: String,
        /// Which field it is, counting from 1.
        position: usize,
        /// What's wrong with it.
        problem: FieldProblem,
    },
}

/// Every agent the host offers, in order: the built-ins, then the host's own.
#[derive(Clone)]
pub struct DriverRegistry {
    platform: Platform,
    drivers: Vec<(Arc<dyn AgentProfile>, DriverDescriptor)>,
}

impl DriverRegistry {
    /// The six built-in drivers, on the current platform.
    pub fn builtin() -> Self {
        Self::builtin_on(Platform::current())
    }

    /// The built-in drivers, with account support for `platform`. Tests can use this to get
    /// the same result everywhere.
    pub fn builtin_on(platform: Platform) -> Self {
        Self::builtin_wrapped(platform, |profile| profile)
    }

    /// The built-in drivers, with each profile passed through `wrap` first. The driver keeps
    /// the built-in version line and fields for the wrapped profile's ID. Live validation
    /// tests use this to give a profile facts it doesn't have yet, such as separation
    /// evidence. `wrap` must keep each profile's ID. Settings errors use fixed text
    /// for free-form argument errors from replacement profiles.
    pub fn builtin_wrapped(
        platform: Platform,
        mut wrap: impl FnMut(Arc<dyn AgentProfile>) -> Arc<dyn AgentProfile>,
    ) -> Self {
        let mut registry = Self {
            platform,
            drivers: Vec::new(),
        };
        for profile in profiles::builtin() {
            let id = profile.id().to_owned();
            let wrapped = wrap(Arc::clone(&profile));
            assert_eq!(
                wrapped.id(),
                id,
                "a wrapped built-in profile changed its ID"
            );
            let audited_argument_errors = Arc::ptr_eq(&profile, &wrapped);
            let mut driver = Driver::builtin(wrapped);
            driver.audited_argument_errors = audited_argument_errors;
            registry
                .register(driver)
                .expect("the tests register every built-in driver");
        }
        registry
    }

    /// Adds a driver after the others. If it isn't valid, nothing changes. This calls the
    /// profile's launch methods, but starts nothing.
    pub fn register(&mut self, driver: Driver) -> Result<(), DriverError> {
        let descriptor = driver.describe(self.platform)?;
        if self.get(&descriptor.id).is_some() {
            return Err(DriverError::Duplicate(descriptor.id));
        }
        self.drivers.push((driver.profile, descriptor));
        Ok(())
    }

    /// The driver with this ID.
    pub fn get(&self, id: &str) -> Option<&DriverDescriptor> {
        self.descriptors().find(|driver| driver.id == id)
    }

    /// The profile of the driver with this ID.
    pub fn profile(&self, id: &str) -> Option<&Arc<dyn AgentProfile>> {
        let mut drivers = self.drivers.iter();
        drivers
            .find(|(_, driver)| driver.id == id)
            .map(|(profile, _)| profile)
    }

    /// Every driver, in order.
    pub fn descriptors(&self) -> impl Iterator<Item = &DriverDescriptor> {
        self.drivers.iter().map(|(_, driver)| driver)
    }

    /// Every driver and its profile, in order.
    pub(crate) fn profiles(
        &self,
    ) -> impl Iterator<Item = (&DriverDescriptor, &Arc<dyn AgentProfile>)> {
        self.drivers
            .iter()
            .map(|(profile, driver)| (driver, profile))
    }

    /// The platform that account support is for.
    pub(crate) fn platform(&self) -> Platform {
        self.platform
    }
}

impl fmt::Debug for DriverRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ids: Vec<_> = self.descriptors().map(|driver| &driver.id).collect();
        f.debug_struct("DriverRegistry")
            .field("platform", &self.platform)
            .field("ids", &ids)
            .finish()
    }
}
