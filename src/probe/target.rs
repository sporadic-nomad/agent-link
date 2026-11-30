//! What [`probe_profile_detailed`](super::probe_profile_detailed) checks.

use std::ffi::OsString;

use crate::env::EnvPolicy;
use crate::final_env::FinalEnv;
use crate::program::{ProgramError, ResolvedProgram};

/// One instance to check: a program lookup's result, and the instance's environment. Use
/// the same ones for its launches, so that they start the same program with the same
/// environment.
///
/// Holds configured values, so it can't be cloned or serialised, and `Debug` hides them.
/// Like [`FinalEnv`], `Debug` shows names as they were given.
#[derive(Debug)]
#[non_exhaustive]
pub struct ProbeTarget {
    /// The result of [`find_program`](crate::program::find_program), **including a
    /// failure**: [`ProgramError::NotFound`] is the only one that means missing. Look the
    /// program up with this environment, and with the same shell and working folder as the
    /// check.
    pub program: Result<ResolvedProgram, ProgramError>,
    /// The complete environment, after
    /// [`RpcLaunch::merge_env_into`](crate::agent::RpcLaunch::merge_env_into) or
    /// [`LaunchPlan::merge_env_into`](crate::agent::LaunchPlan::merge_env_into). Both checks
    /// also set [`no_update_env`](crate::agent::AgentProfile::no_update_env), unless this
    /// sets or removes a name. `PATH` always comes from the lookup.
    pub env: EnvPolicy,
    /// More names to remove, unless `env` sets them, as in [`FinalEnv::without_inherited`].
    pub without_inherited: Vec<OsString>,
}

impl ProbeTarget {
    /// The target with no more names to remove.
    pub fn new(program: Result<ResolvedProgram, ProgramError>, env: EnvPolicy) -> Self {
        Self {
            program,
            env,
            without_inherited: Vec::new(),
        }
    }

    /// Adds to [`without_inherited`](Self#structfield.without_inherited). Names can't be
    /// repeated, even across calls, or include `PATH`: the check then starts nothing.
    #[must_use]
    pub fn without_inherited(
        mut self,
        names: impl IntoIterator<Item = impl Into<OsString>>,
    ) -> Self {
        self.without_inherited
            .extend(names.into_iter().map(Into::into));
        self
    }

    /// The final step for `found`, which is this target's program.
    pub(super) fn final_env(&self, found: &ResolvedProgram) -> FinalEnv {
        FinalEnv::new(&found.path).without_inherited(&self.without_inherited)
    }
}
