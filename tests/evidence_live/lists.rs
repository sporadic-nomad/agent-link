//! Model lookups through the OpenCode, Pi and Antigravity list commands.

use std::path::Path;
use std::time::Instant;

use serde_json::json;

use super::formats::{Table, report_format};
use super::output::{Check, Label, Stop, say, yes};
use super::run::{
    Agent, CLOSE, COMMAND, Output, Run, appears, child_env, live, private_folder, real,
};

/// The output of a list command that succeeded.
fn list_command(run: &Run, cwd: &Path, args: &[&str]) -> Check<Output> {
    let output = run.command(cwd, args, &child_env(run.agent))?;
    run.finish_process()?;
    if output.success {
        Ok(output)
    } else {
        Err(Stop(Label::Failed))
    }
}

pub(super) fn opencode_model_lookup() {
    let limit = COMMAND + CLOSE;
    live("opencode_model_lookup", Agent::OpenCode, limit, |run| {
        let folder = private_folder()?;
        // Without `--standalone`, this command can start the shared background service.
        let list = list_command(run, &real(&folder)?, &["models", "--standalone"])?;
        report_format(Table::Slash.fits(&list.stdout))
    });
}

/// Whether a lookup in an empty folder starts a plugin from the folder above it, and whether
/// [`PROJECT_OFF`] stops that. The plugin only creates a marker file.
pub(super) fn opencode_parent_plugin() {
    let limit = 2 * (COMMAND + CLOSE);
    live("opencode_parent_plugin", Agent::OpenCode, limit, |run| {
        for (off, row) in [
            (false, "parent-plugin-without-option"),
            (true, "parent-plugin-with-project-disable"),
        ] {
            let folder = private_folder()?;
            let parent = real(&folder)?;
            let (cwd, marker) = (parent.join("empty"), parent.join("plugin-started"));
            let plugins = parent.join(".opencode/plugin");
            let code = format!(
                "import {{ writeFileSync }} from \"node:fs\";\n\
                 writeFileSync({}, \"\");\n\
                 export default async function () {{ return {{}}; }}\n",
                json!(marker)
            );
            std::fs::create_dir(&cwd)
                .and_then(|()| std::fs::create_dir_all(&plugins))
                .and_then(|()| std::fs::write(plugins.join("evidence.js"), code))
                .map_err(|_| Stop(Label::FileWrite))?;
            let mut env = child_env(run.agent);
            if off {
                env.set(PROJECT_OFF, "1");
            }
            let output = run.command(&cwd, &["models", "--standalone"], &env)?;
            run.finish_process()?;
            // The command has ended, so nothing it starts can create the marker later.
            say(row, appears(&marker, Instant::now()));
            if !output.success {
                return Err(Stop(Label::Failed));
            }
            if off {
                report_format(Table::Slash.fits(&output.stdout))?;
            }
        }
        Ok(())
    });
}

/// In 2.4.2's code, this turns off the search for config in the folders above. OpenCode's
/// docs weren't checked.
const PROJECT_OFF: &str = "OPENCODE_CONFIG_PROJECT_DISABLE";

pub(super) fn pi_model_lookup() {
    live("pi_model_lookup", Agent::Pi, 2 * (COMMAND + CLOSE), |run| {
        // A project extension shows whether `--no-extensions` works. `--approve` trusts
        // the private folder for this command only and saves nothing.
        for (isolated, row) in [
            (false, "extension-without-option"),
            (true, "extension-with-no-extensions"),
        ] {
            let folder = private_folder()?;
            let cwd = real(&folder)?;
            let (extensions, marker) = (cwd.join(".pi/extensions"), cwd.join("extension-started"));
            let code = format!(
                "import {{ writeFileSync }} from \"node:fs\";\n\
                 writeFileSync({}, \"\");\nexport default function () {{}}\n",
                json!(marker)
            );
            std::fs::create_dir_all(&extensions)
                .and_then(|()| std::fs::write(extensions.join("evidence.js"), code))
                .map_err(|_| Stop(Label::FileWrite))?;
            let mut args = vec!["--list-models", "--approve"];
            if isolated {
                args.extend(["--no-extensions", "--no-mcp", "--no-session"]);
            }
            let list = list_command(run, &cwd, &args)?;
            // The command has ended, so nothing it starts can create the marker later.
            say(row, appears(&marker, Instant::now()));
            if isolated {
                report_format(Table::Padded.fits(&list.stdout))?;
            }
        }
        Ok(())
    });
}

pub(super) fn antigravity_model_lookup() {
    let (name, limit) = ("antigravity_model_lookup", COMMAND + CLOSE);
    live(name, Agent::Antigravity, limit, |run| {
        let folder = private_folder()?;
        let list = list_command(run, &real(&folder)?, &["models"])?;
        // Whether a lookup that works can also write to stderr.
        say("stderr-empty", yes(list.stderr.trim().is_empty()));
        report_format(Table::Tab.fits(&list.stdout))
    });
}
