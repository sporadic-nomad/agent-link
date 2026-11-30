//! What every model lookup starts, through real login shells (every installed Bash, Zsh and
//! Fish) with isolated homes. The fake agent plays all five agents.

use agent_link::probe::{ModelProbeError, probe_models};

use super::common::models::{Lookup, check_privacy, ids, profile, sample};
use super::common::startup::{SYSTEM_PATH, login_shells};
use super::common::{fake_agent_path, logger};

/// Each agent, and what it prints if that's a list command.
const AGENTS: [(&str, Option<&str>); 5] = [
    ("claude", None),
    ("codex", None),
    ("opencode", Some("opencode-2.4.2.txt")),
    ("pi", Some("pi-1.7.0.txt")),
    ("antigravity", Some("antigravity-1.5.20.txt")),
];

fn lookup(output: Option<&str>) -> Lookup {
    match output {
        Some(name) => Lookup::printing(&sample(name)),
        None => Lookup::new("sample"),
    }
}

#[test]
fn every_lookup_gets_the_final_environment_in_a_private_empty_folder() {
    for shell in login_shells() {
        for (id, output) in AGENTS {
            let what = format!("{} {id}", shell.path);
            let mut lookup = lookup(output).through(&shell);
            let config = "/accounts/it's \"one\" $HOME\nand more";
            lookup
                .env
                .set("AGENT_CONFIG_DIR", config)
                .set("KEPT_KEY", "configured, so it's kept")
                .set("REMOVED_KEY", "s3cret")
                .remove("REMOVED_KEY");
            lookup.without = vec!["INHERITED_KEY", "KEPT_KEY"];
            // Startup files change all of it, and the working folder.
            let mut script = shell.export("PATH", "/made-up/startup:/usr/bin:/bin");
            for name in [
                "AGENT_CONFIG_DIR",
                "INHERITED_KEY",
                "KEPT_KEY",
                "REMOVED_KEY",
            ] {
                script += &shell.export(name, "from the startup file");
            }
            script += &shell.export("OTHER_VALUE", "kept");
            lookup.home.startup(&shell, &script);

            // This also checks the folder, the cleanup and the privacy rules.
            let (result, report) = lookup.run(id);
            assert!(!ids(&result.unwrap()).is_empty(), "{what}");
            assert_eq!(report.args[0], fake_agent_path().to_str().unwrap());
            assert_eq!(report.var("PATH"), Some(SYSTEM_PATH), "{what}");
            assert_eq!(report.var("AGENT_CONFIG_DIR"), Some(config), "{what}");
            let kept = report.var("KEPT_KEY");
            assert_eq!(kept, Some("configured, so it's kept"), "{what}");
            assert_eq!(report.var("INHERITED_KEY"), None, "{what}");
            assert_eq!(report.var("REMOVED_KEY"), None, "{what}");
            assert_eq!(report.var("OTHER_VALUE"), Some("kept"), "{what}");
            let private = |name: &&String| name.starts_with("AGENT_LINK_FINAL");
            assert_eq!(report.vars.keys().find(private), None, "{what}");
            let ids = (report.group, report.session);
            assert_eq!(ids, (report.pid, report.pid), "{what}");
        }
    }
}

#[test]
fn lookups_turn_off_updates_unless_the_policy_decides() {
    const NAME: &str = "AGY_CLI_DISABLE_AUTO_UPDATE";
    let run = |change: fn(&mut Lookup)| {
        let mut lookup = lookup(Some("antigravity-1.5.20.txt"));
        change(&mut lookup);
        let (result, report) = lookup.run("antigravity");
        assert!(result.is_ok());
        report.var(NAME).map(str::to_owned)
    };
    assert_eq!(run(|_| ()).as_deref(), Some("true"));
    let set = run(|lookup| {
        lookup.env.set(NAME, "false");
    });
    assert_eq!(set.as_deref(), Some("false"));
    let removed = run(|lookup| {
        lookup.env.remove(NAME);
    });
    assert_eq!(removed, None);
}

/// Startup files print before the agent does. Their text can hold account details, so it's
/// never read as a model, and the lookup fails instead.
#[test]
fn startup_output_is_never_part_of_a_list() {
    logger::install();
    for shell in login_shells() {
        for (id, output) in AGENTS {
            let lookup = lookup(output).through(&shell);
            let text = shell.word("Identity added: /made-up/key (person@example.com)");
            lookup.home.startup(&shell, &format!("echo {text}\n"));
            let result = probe_models(&*profile(id), &lookup.target(), &lookup.options);
            check_privacy(&result);
            let error = result.err();
            assert_eq!(
                error,
                Some(ModelProbeError::Unreadable),
                "{id} {}",
                shell.path
            );
        }
    }
}
