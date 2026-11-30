//! Model lookups with the fake agent as the program (`tests/support/fake_agent/models_peer.rs`).
//! [`Lookup::run`] checks the same things after every lookup: the program's process has
//! ended, its private folder was empty and is gone, and nothing shows the made-up secrets.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use agent_link::agent::{AgentProfile, ProfileRegistry};
use agent_link::env::EnvPolicy;
use agent_link::probe::{
    ModelList, ModelProbeError, ModelProbeOptions, ModelSource, ProbeTarget, probe_models,
};
use agent_link::program::{ProgramOptions, find_program};

use super::startup::{Home, Report, Shell};
use super::{fake_agent_path, logger};

/// The fake agent prints these in every scene. None of them may be shown or kept.
pub const SECRETS: [&str; 3] = ["person@example.com", "example-max-plan", "s3cret"];

/// Starting a shell can take a long time on a busy computer.
pub const WAIT: Duration = Duration::from_secs(60);

/// Linux's usual `/tmp` isn't safe. `src/probe/models/tests.rs` has the same text.
const NO_SAFE_FOLDER: &str = "model lookup tests need a temp folder that other users can't \
                              change: set TMPDIR to one (see CONTRIBUTING.md)";

fn profile(id: &str) -> std::sync::Arc<dyn AgentProfile> {
    ProfileRegistry::builtin().get(id).expect(id)
}

/// One model as `(id, label, efforts, default effort, is default)`. `Debug` hides names, so
/// failed assertions need this.
pub type Row = (
    String,
    Option<String>,
    Option<Vec<String>>,
    Option<String>,
    bool,
);

pub fn rows(list: &ModelList) -> Vec<Row> {
    assert_eq!(list.source, ModelSource::Cli);
    let row = |model: &agent_link::probe::ModelInfo| {
        let model = model.clone();
        let effort = model.default_effort;
        (
            model.id,
            model.label,
            model.efforts,
            effort,
            model.is_default,
        )
    };
    list.models.iter().map(row).collect()
}

pub fn ids(list: &ModelList) -> Vec<String> {
    rows(list).into_iter().map(|row| row.0).collect()
}

/// Looks for the secrets in everything that a lookup returns or logs.
pub fn check_privacy(result: &Result<ModelList, ModelProbeError>) {
    let mut shown = logger::lines();
    shown.extend([format!("{result:?}"), format!("{result:#?}")]);
    match result {
        Ok(list) => {
            // Not even the names of models, which can show an account's plan.
            for model in &list.models {
                shown.push(format!("{model:?}"));
            }
            for text in &shown {
                assert!(!text.contains("made-up"), "a name is in {text}");
            }
        }
        Err(error) => shown.push(error.to_string()),
    }
    #[cfg(feature = "serde")]
    shown.push(match result {
        Ok(list) => serde_json::to_string(list).unwrap(),
        Err(error) => serde_json::to_string(error).unwrap(),
    });
    for text in shown {
        for secret in SECRETS {
            assert!(!text.contains(secret), "{secret} is in {text}");
        }
    }
}

pub struct Lookup {
    pub home: Home,
    pub env: EnvPolicy,
    pub options: ModelProbeOptions,
    /// Names that the target removes.
    pub without: Vec<&'static str>,
}

impl Lookup {
    /// Uses `/bin/sh`, which runs no startup files.
    pub fn new(scene: &str) -> Self {
        let home = Home::new();
        let mut env = home.env();
        env.set("AGENT_LINK_TEST_MODELS", scene)
            .set("AGENT_LINK_TEST_REPORT", home.path("process-report"))
            .set("AGENT_LINK_TEST_OUTPUT", home.path("output"));
        let mut options = ModelProbeOptions::default();
        options.shell = Some("/bin/sh".into());
        options.timeout = WAIT;
        Self {
            home,
            env,
            options,
            without: Vec::new(),
        }
    }

    /// Prints `text` for a list command.
    pub fn printing(text: &str) -> Self {
        let lookup = Self::new("print");
        std::fs::write(lookup.home.path("output"), text).unwrap();
        lookup
    }

    pub fn through(mut self, shell: &Shell) -> Self {
        self.options.shell = Some(shell.path.clone());
        self
    }

    /// The program lookup that goes with it: the same environment and shell.
    pub fn target(&self) -> ProbeTarget {
        let mut options = ProgramOptions::default();
        options.timeout = WAIT;
        options.shell.clone_from(&self.options.shell);
        options.cwd = Some(self.home.dir().into());
        let program = fake_agent_path();
        let found = find_program(&[program.to_str().unwrap()], &self.env, &options);
        assert!(found.is_ok(), "{found:?}");
        ProbeTarget::new(found, self.env.clone()).without_inherited(self.without.clone())
    }

    /// Only the lookup. **Every test uses this instead of `probe_models`.** Without a safe
    /// temp folder, nothing starts, so it fails here instead of waiting for a report.
    pub fn probe(&self, id: &str, target: &ProbeTarget) -> Result<ModelList, ModelProbeError> {
        let result = probe_models(&*profile(id), target, &self.options);
        let unavailable = Some(&ModelProbeError::FolderUnavailable);
        assert_ne!(result.as_ref().err(), unavailable, "{NO_SAFE_FOLDER}");
        result
    }

    pub fn run(&self, id: &str) -> (Result<ModelList, ModelProbeError>, Report) {
        logger::install();
        let target = self.target();
        let result = self.probe(id, &target);
        let report = self.home.report();
        check_privacy(&result);
        for secret in SECRETS {
            assert!(!format!("{target:?} {:?}", self.options).contains(secret));
        }
        assert!(gone(report.pid), "{id}: the agent is still running");
        assert_ne!(report.cwd, self.home.dir().canonicalize().unwrap(), "{id}");
        assert_eq!(report.cwd_permissions, "700", "{id}");
        assert_eq!(report.cwd_entries, [""; 0], "{id}");
        assert!(!report.cwd.exists(), "{id}: the private folder is left");
        (result, report)
    }

    /// The names of everything that the agent was sent, in order. Starts again each time.
    pub fn input(&self) -> Vec<String> {
        let path = self.home.path("process-report/input");
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let _ = std::fs::remove_file(path);
        text.lines().map(str::to_owned).collect()
    }

    /// Runs the `silent` scene until the limit is long enough for the agent to get that far,
    /// and checks that nothing is left running.
    pub fn times_out(&mut self, id: &str) {
        let started = self.home.path("process-report/started");
        let reported = self.home.path("process-report/ids");
        // A busy computer may need the longer ones.
        for seconds in [2, 10, 40] {
            self.options.timeout = Duration::from_secs(seconds);
            let target = self.target();
            let begun = Instant::now();
            let result = self.probe(id, &target);
            let took = begun.elapsed();
            check_privacy(&result);
            assert_eq!(result.unwrap_err(), ModelProbeError::TimedOut, "{id}");
            assert!(took >= self.options.timeout, "{id}: {took:?}");
            assert!(took < self.options.timeout + WAIT, "{id}: {took:?}");
            let Ok(pid) = std::fs::read_to_string(&started) else {
                let _ = std::fs::remove_file(&reported);
                continue;
            };
            wait_until_gone(pid.trim().parse().unwrap());
            let report = self.home.report();
            assert!(gone(report.pid), "{id}: the agent is still running");
            assert!(!report.cwd.exists(), "{id}: the private folder is left");
            return;
        }
        panic!("{id}: the agent never got that far");
    }
}

/// `pid` no longer names a process.
pub fn gone(pid: u32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    let gone = unsafe { libc::kill(pid as libc::pid_t, 0) } != 0;
    gone && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

pub fn wait_until_gone(pid: u32) {
    let deadline = Instant::now() + WAIT;
    while !gone(pid) {
        assert!(Instant::now() < deadline, "{pid} is still running");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A made-up sample in `tests/fixtures/model-lookup/`.
pub fn sample(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/model-lookup");
    std::fs::read_to_string(path.join(name)).expect(name)
}
