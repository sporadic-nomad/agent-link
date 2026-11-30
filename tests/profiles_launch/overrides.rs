//! Program, model and extra-argument overrides: the checked RPC builder and the direct
//! terminal builder. Expected argv follows one order: the profile's own arguments, then
//! the model, then the extra arguments, all before a `--` the profile adds.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use agent_link::Error;
use agent_link::agent::profiles::ClaudeProfile;
use agent_link::agent::{
    AgentProfile, Dialog, DirectLaunchBuilder, LaunchPlan, ModelChoice, Permissions, PreTrust,
    RpcLaunch, RpcLaunchOptions, RpcOverrides, ShellKind, TrustPolicy,
};

use super::{CWD, IDS, Scripted, always, custom, kv, plan, profile, trust};

/// Stands for anything private in an argument. No error or `Debug` output may repeat it.
const PRIVATE: &str = "s3cret";

/// An absolute program. The space shows that it's never split into arguments.
const PROGRAM: &str = if cfg!(windows) {
    r"C:\agents dir\agent.exe"
} else {
    "/opt/agents dir/agent"
};

const CLAUDE_RPC: &[&str] = &[
    "--print",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
    "--include-partial-messages",
    "--replay-user-messages",
    "--permission-mode",
    "bypassPermissions",
];
const CODEX_RPC: &[&str] = &[
    "app-server",
    "-c",
    r#"approval_policy="never""#,
    "-c",
    r#"sandbox_mode="danger-full-access""#,
];
const PI_RPC: &[&str] = &["--mode", "rpc"];
const OPENCODE_RPC: &[&str] = &["acp"];
const ANTIGRAVITY_RPC: &[&str] = &["acp", "--dangerously-skip-permissions"];

/// An extra option with a value that passes each built-in's `check_user_args`. That says
/// nothing about the CLI: `codex app-server`, for one, doesn't list `--add-dir`.
fn safe_extra(id: &str) -> [&'static str; 2] {
    match id {
        "claude" | "codex" => ["--add-dir", "/extra dir"],
        "pi" => ["--skill", "/extra dir"],
        "opencode" => ["--log-level", "DEBUG"],
        "antigravity" => ["--log-file", "/extra dir"],
        _ => ["--plugin-dir", "/extra dir"],
    }
}

fn rpc(id: &str, options: &RpcLaunchOptions) -> agent_link::Result<RpcLaunch> {
    RpcLaunch::for_profile(profile(id).as_ref(), options)
}

fn rpc_args(id: &str, options: &RpcLaunchOptions) -> Vec<String> {
    rpc(id, options)
        .unwrap_or_else(|e| panic!("{id} {options:?}: {e}"))
        .args
}

fn direct(id: &str, edit: impl FnOnce(DirectLaunchBuilder) -> DirectLaunchBuilder) -> LaunchPlan {
    let profile = profile(id);
    edit(DirectLaunchBuilder::new(profile.as_ref(), Path::new(CWD)))
        .build()
        .unwrap_or_else(|e| panic!("{id}: {e}"))
}

fn concat(parts: &[&[&str]]) -> Vec<String> {
    parts.concat().into_iter().map(String::from).collect()
}

fn assert_unsupported<T: std::fmt::Debug>(result: agent_link::Result<T>, context: &str) {
    assert!(
        matches!(result, Err(Error::Unsupported(_))),
        "{context}: {result:?}"
    );
}

/// The result is `InvalidInput`, names `conflict` and never repeats [`PRIVATE`].
fn assert_invalid<T>(result: agent_link::Result<T>, conflict: &str, context: &str) {
    let error = match result {
        Err(error @ Error::InvalidInput(_)) => error,
        Err(other) => panic!("{context}: {other:?}"),
        Ok(_) => panic!("{context}: accepted"),
    };
    for text in [error.to_string(), format!("{error:?}")] {
        assert!(text.contains(conflict), "{context}: {text}");
        assert!(!text.contains(PRIVATE), "{context}: {text}");
    }
}

#[test]
fn default_options_build_the_same_rpc_launches_as_before() {
    let defaults = RpcLaunchOptions::default();
    assert_eq!(defaults.launcher_override, None);
    assert_eq!(defaults.model, None);
    assert!(defaults.extra_args.is_empty());
    for (id, launcher, args) in [
        ("claude", "claude", CLAUDE_RPC),
        ("codex", "codex", CODEX_RPC),
        ("pi", "pi", PI_RPC),
        ("opencode", "opencode", OPENCODE_RPC),
        ("antigravity", "agy", ANTIGRAVITY_RPC),
    ] {
        let launch = rpc(id, &defaults).unwrap();
        assert_eq!(launch.launcher, launcher);
        assert_eq!(launch.args, args, "{id}");
        for (resume, probe) in [(false, false), (true, false), (false, true), (true, true)] {
            let options = defaults.clone().with_resume(resume).with_probe(probe);
            assert_eq!(
                rpc(id, &options).unwrap(),
                profile(id).rpc_launch(resume, probe).unwrap(),
                "{id} resume={resume} probe={probe}"
            );
        }
    }
    assert_unsupported(rpc("cursor", &defaults), "cursor");
}

#[test]
fn profiles_report_each_rpc_override_separately_and_none_by_default() {
    let none = RpcOverrides::default();
    assert!(!none.launcher && !none.model && !none.extra_args);
    assert_eq!(Scripted.rpc_overrides(), none);
    let some = |model| {
        none.with_launcher(true)
            .with_model(model)
            .with_extra_args(true)
    };
    for (id, expected) in [
        ("claude", some(true)),
        ("codex", some(true)),
        ("pi", some(true)),
        ("opencode", some(false)),
        ("antigravity", some(false)),
        ("cursor", none),
    ] {
        assert_eq!(profile(id).rpc_overrides(), expected, "{id}");
    }
}

#[test]
fn rpc_launches_apply_the_model_effort_extra_arguments_and_program_in_order() {
    let model = ModelChoice::new("provider/model:tag [1m]");
    let claude = ["--model", "provider/model:tag [1m]"];
    let codex = ["-c", r#"model="provider/model:tag [1m]""#];
    for (id, base, model_words, effort_words) in [
        ("claude", CLAUDE_RPC, claude, ["--effort", "high"]),
        ("pi", PI_RPC, claude, ["--thinking", "high"]),
        (
            "codex",
            CODEX_RPC,
            codex,
            ["-c", r#"model_reasoning_effort="high""#],
        ),
    ] {
        let extra = safe_extra(id);
        let options = RpcLaunchOptions::default();
        assert_eq!(
            rpc_args(id, &options.clone().with_model(model.clone())),
            concat(&[base, &model_words]),
            "{id}"
        );
        let both = options.with_model(model.clone().with_effort("high"));
        assert_eq!(
            rpc_args(id, &both),
            concat(&[base, &model_words, &effort_words]),
            "{id}"
        );
        let all = both.with_extra_args(extra).with_launcher_override(PROGRAM);
        let launch = rpc(id, &all).unwrap();
        assert_eq!(launch.launcher, PROGRAM);
        assert_eq!(
            launch.args,
            concat(&[base, &model_words, &effort_words, &extra]),
            "{id}"
        );
        assert!(launch.env.is_empty() && launch.env_defaults.is_empty());
        // Calling a built-in directly applies the same choices.
        assert_eq!(profile(id).rpc_launch_with_options(&all).unwrap(), launch);
    }
}

#[test]
fn acp_agents_take_a_program_and_extra_arguments_and_keep_full_access() {
    let permission = kv("OPENCODE_PERMISSION", r#"{"*":"allow"}"#);
    for (id, base, env_defaults) in [
        ("opencode", OPENCODE_RPC, vec![permission]),
        ("antigravity", ANTIGRAVITY_RPC, always("antigravity")),
    ] {
        let extra = safe_extra(id);
        let options = RpcLaunchOptions::default()
            .with_launcher_override("renamed-agent")
            .with_extra_args(extra);
        let launch = rpc(id, &options).unwrap();
        assert_eq!(launch.launcher, "renamed-agent");
        assert_eq!(launch.args, concat(&[base, &extra]), "{id}");
        assert_eq!(launch.env_defaults, env_defaults, "{id}");
        assert!(launch.env.is_empty(), "{id}");
    }
}

#[test]
fn rpc_session_flags_and_every_permission_choice_stay_before_the_overrides() {
    let options = RpcLaunchOptions::default()
        .with_model(ModelChoice::new("m").with_effort("low"))
        .with_permissions(custom());
    let claude = |flags: &[&str]| {
        let added = ["--model", "m", "--effort", "low"];
        concat(&[&CLAUDE_RPC[..8], &["--mine"], flags, &added])
    };
    let pi = |flags: &[&str]| {
        let added = ["--model", "m", "--thinking", "low"];
        concat(&[PI_RPC, &["--mine"], flags, &added])
    };
    for (resume, probe, claude_flags, pi_flags) in [
        (false, false, &[][..], &[][..]),
        (true, false, &["--continue"], &["--continue"]),
        (false, true, &[], &["--no-session"]),
    ] {
        let options = options.clone().with_resume(resume).with_probe(probe);
        assert_eq!(rpc_args("claude", &options), claude(claude_flags));
        assert_eq!(rpc_args("pi", &options), pi(pi_flags));
        assert_eq!(
            rpc("claude", &options).unwrap().env,
            [kv("MINE", "1")],
            "custom environment"
        );
    }
    assert_eq!(
        rpc_args(
            "codex",
            &options.with_permissions(Permissions::AgentDefault)
        ),
        [
            "app-server",
            "-c",
            r#"model="m""#,
            "-c",
            r#"model_reasoning_effort="low""#
        ]
    );
}

#[test]
fn codex_app_sessions_get_every_model_name_as_a_toml_string() {
    for (model, expected) in [
        ("5.1", r#"model="5.1""#),
        ("2026-11-29", r#"model="2026-11-29""#),
        ("true", r#"model="true""#),
        ("[1m]", r#"model="[1m]""#),
        ("{a=1}", r#"model="{a=1}""#),
        ("a=b", r#"model="a=b""#),
        ("it's", r#"model="it's""#),
        (r#"say "hi""#, r#"model="say \"hi\"""#),
        (r"back\slash", r#"model="back\\slash""#),
        (
            r#"x" # sandbox_mode="read-only"#,
            r#"model="x\" # sandbox_mode=\"read-only""#,
        ),
    ] {
        let options = RpcLaunchOptions::default().with_model(ModelChoice::new(model));
        assert_eq!(
            rpc_args("codex", &options),
            concat(&[CODEX_RPC, &["-c", expected]]),
            "{model}"
        );
    }
}

#[test]
fn unsupported_choices_are_refused_before_anything_is_built() {
    let model = ModelChoice::new("m");
    let with_model = |choice: &ModelChoice| RpcLaunchOptions::default().with_model(choice.clone());
    for id in ["opencode", "antigravity", "cursor"] {
        for choice in [model.clone(), model.clone().with_effort("high")] {
            let options = with_model(&choice);
            assert_unsupported(rpc(id, &options), id);
            let called_directly = profile(id).rpc_launch_with_options(&options);
            assert_unsupported(called_directly, id);
        }
    }
    let cursor = RpcLaunchOptions::default();
    assert_unsupported(
        rpc("cursor", &cursor.clone().with_launcher_override(PROGRAM)),
        "cursor program",
    );
    assert_unsupported(
        rpc("cursor", &cursor.with_extra_args(safe_extra("cursor"))),
        "cursor extra arguments",
    );
    for (id, effort) in [
        ("claude", "minimal"),
        ("codex", "off"),
        ("codex", r#"high""#),
        ("pi", "ultra"),
    ] {
        let choice = model.clone().with_effort(effort);
        assert_unsupported(rpc(id, &with_model(&choice)), id);
    }
}

#[test]
fn efforts_need_a_model_and_identifiers_must_be_safe_words() {
    for id in ["claude", "codex", "pi"] {
        for choice in [
            ModelChoice::new("").with_effort("high"),
            ModelChoice::new(" ").with_effort("high"),
            ModelChoice::new("m").with_effort(""),
            ModelChoice::new("--s3cret"),
            ModelChoice::new("s3cret\nx"),
        ] {
            let options = RpcLaunchOptions::default().with_model(choice.clone());
            assert_invalid(rpc(id, &options), "model", id);
            let called_directly = profile(id).rpc_launch_with_options(&options);
            assert_invalid(called_directly, "model", id);
            let profile = profile(id);
            let builder = DirectLaunchBuilder::new(profile.as_ref(), Path::new(CWD));
            assert_invalid(builder.with_model(choice).build(), "model", id);
        }
    }
}

#[test]
fn a_program_is_one_name_or_absolute_path() {
    for program in [
        "",
        " ",
        "-c",
        ".",
        "..",
        "./s3cret",
        "bin/s3cret",
        "s3cret/",
        "s3cret\nx",
        "s3cret\0",
    ] {
        let options = RpcLaunchOptions::default().with_launcher_override(program);
        assert_invalid(rpc("claude", &options), "program", program);
        let profile = profile("claude");
        let builder = DirectLaunchBuilder::new(profile.as_ref(), Path::new(CWD));
        let built = builder.with_launcher_override(program).build();
        assert_invalid(built, "program", program);
    }
    for program in ["claude", "claude-2", "my agent", PROGRAM] {
        let options = RpcLaunchOptions::default().with_launcher_override(program);
        assert_eq!(rpc("claude", &options).unwrap().launcher, program);
        let plan = direct("claude", |b| b.with_launcher_override(program));
        assert_eq!(plan.program, program);
    }
}

#[test]
fn conflicting_extra_arguments_are_refused_by_name_in_both_launches() {
    for (id, args, conflict) in [
        ("claude", &["--model", PRIVATE][..], "--model"),
        ("claude", &["--effort=s3cret"], "--effort"),
        ("claude", &["--permission-mode=s3cret"], "--permission-mode"),
        ("claude", &["--resume=s3cret"], "--resume"),
        ("claude", &["--", "--mcp-config", PRIVATE], "--mcp-config"),
        ("claude", &["--add-dir"], "--add-dir"),
        ("codex", &["-c", "model=s3cret"], "-c model"),
        ("codex", &["-capproval_policy=s3cret"], "approval_policy"),
        ("codex", &["-ms3cret"], "-m"),
        ("opencode", &["--model", PRIVATE], "--model"),
        ("pi", &["--provider", PRIVATE], "--provider"),
        ("pi", &["--thinking", PRIVATE], "--thinking"),
        ("antigravity", &["-model=s3cret"], "--model"),
    ] {
        let context = format!("{id} {args:?}");
        let options = RpcLaunchOptions::default().with_extra_args(args.iter().copied());
        assert_invalid(rpc(id, &options), conflict, &context);
        let profile = profile(id);
        let called_directly = profile.rpc_launch_with_options(&options);
        assert_invalid(called_directly, conflict, &context);
        let builder = DirectLaunchBuilder::new(profile.as_ref(), Path::new(CWD));
        let built = builder.with_extra_args(args.iter().copied()).build();
        assert_invalid(built, conflict, &context);
    }
}

#[test]
fn a_model_that_the_permission_arguments_already_set_is_refused() {
    for (id, args) in [
        ("claude", &["--model", PRIVATE][..]),
        ("claude", &["--model=s3cret"]),
        ("codex", &["-c", "model=s3cret"]),
        ("codex", &["--config=model = 's3cret'"]),
        ("pi", &["--model", PRIVATE]),
    ] {
        let permissions = Permissions::Custom {
            args: args.iter().map(|arg| (*arg).into()).collect(),
            env: Vec::new(),
        };
        let choice = ModelChoice::new("m");
        let options = RpcLaunchOptions::default()
            .with_permissions(permissions.clone())
            .with_model(choice.clone());
        assert_invalid(rpc(id, &options), "model", id);
        let profile = profile(id);
        let built = DirectLaunchBuilder::new(profile.as_ref(), Path::new(CWD))
            .with_permissions(permissions)
            .with_model(choice)
            .build();
        assert_invalid(built, "model", id);
    }
}

/// Launches whose own arguments end with operands after `--`.
fn with_operands() -> Permissions {
    Permissions::Custom {
        args: ["--mine", "--", "--model", "operand"]
            .map(Into::into)
            .into(),
        env: Vec::new(),
    }
}

#[test]
fn every_option_goes_before_a_marker_in_the_launch_itself() {
    let options = RpcLaunchOptions::default()
        .with_permissions(with_operands())
        .with_resume(true)
        .with_model(ModelChoice::new("m"));
    for (id, base, added) in [
        (
            "claude",
            &CLAUDE_RPC[..8],
            &["--continue", "--model", "m"][..],
        ),
        ("pi", PI_RPC, &["--continue", "--model", "m"]),
        ("codex", &CODEX_RPC[..1], &["-c", r#"model="m""#]),
    ] {
        let extra = safe_extra(id);
        let options = options.clone().with_extra_args(extra);
        let tail = ["--", "--model", "operand"];
        assert_eq!(
            rpc_args(id, &options),
            concat(&[base, &["--mine"], added, &extra, &tail]),
            "{id}"
        );
    }
    let plan = direct("claude", |b| {
        b.with_permissions(with_operands())
            .with_model(ModelChoice::new("m").with_effort("max"))
            .with_extra_args(safe_extra("claude"))
    });
    assert_eq!(
        plan.args,
        concat(&[
            &["--mine", "--model", "m", "--effort", "max"],
            &safe_extra("claude"),
            &["--", "--model", "operand"],
        ])
    );
}

/// The profile adds these after custom permission arguments, so without this they would
/// become operands, and some CLIs would then refuse to start.
#[test]
fn a_profiles_own_flags_go_before_a_marker_in_custom_arguments() {
    for (id, always, pre_trust) in [
        (
            "codex",
            &["-c", "check_for_update_on_startup=false"][..],
            &[
                "-c",
                r#"projects={"/agent-link-test/a b"={trust_level="trusted"}}"#,
            ][..],
        ),
        ("pi", &[], &["--approve"]),
        ("cursor", &[], &["--trust"]),
    ] {
        let tail = ["--", "--model", "operand"];
        for (trusts, flags) in [(PreTrust::Off, &[][..]), (PreTrust::FlagsOnly, pre_trust)] {
            let own = concat(&[&["--mine"], always, flags]);
            let own: Vec<&str> = own.iter().map(String::as_str).collect();
            let launch = plan(id, &with_operands(), trusts, ShellKind::Posix);
            assert_eq!(launch.args, concat(&[&own, &tail]), "{id} {trusts:?}");

            // Windows leaves out the Codex flag.
            if cfg!(windows) && id == "codex" && trusts == PreTrust::FlagsOnly {
                continue;
            }
            let extra = safe_extra(id);
            let direct = direct(id, |b| {
                b.with_permissions(with_operands())
                    .with_trust(trust(trusts))
                    .with_extra_args(extra)
            });
            assert_eq!(
                direct.args,
                concat(&[&own, &extra, &tail]),
                "{id} {trusts:?}"
            );
        }
    }

    // Pi's `--append-system-prompt` takes the first `--`, so only the second is a marker.
    let args = custom_args(&["--append-system-prompt", "--", "--", "operand"]);
    let launch = plan("pi", &args, PreTrust::FlagsOnly, ShellKind::Posix);
    assert_eq!(
        launch.args,
        ["--append-system-prompt", "--", "--approve", "--", "operand"]
    );
}

fn custom_args(args: &[&str]) -> Permissions {
    Permissions::Custom {
        args: args.iter().map(|arg| (*arg).into()).collect(),
        env: Vec::new(),
    }
}

/// Whatever the custom arguments contain, these are the launches from before the overrides.
#[test]
fn rpc_launches_without_overrides_keep_their_exact_arguments() {
    for args in [
        &["--mine", "--", "operand"][..],
        &["--append-system-prompt", "--", "--permission-mode", "plan"],
        &["--unlisted", "--", "--permission-mode", "plan"],
    ] {
        let options = RpcLaunchOptions::default().with_permissions(custom_args(args));
        let resumed = options.clone().with_resume(true);
        assert_eq!(
            rpc_args("claude", &resumed),
            concat(&[&CLAUDE_RPC[..8], args, &["--continue"]])
        );
        assert_eq!(
            rpc_args("pi", &resumed),
            concat(&[PI_RPC, args, &["--continue"]])
        );
        let probe = options.clone().with_probe(true);
        assert_eq!(
            rpc_args("pi", &probe),
            concat(&[PI_RPC, args, &["--no-session"]])
        );
        let program = options.with_launcher_override(PROGRAM);
        assert_eq!(
            rpc_args("codex", &program),
            concat(&[&["app-server"], args])
        );
    }
}

/// Splitting there would give the option another value and turn the restriction after it
/// into an operand.
#[test]
fn a_marker_that_is_an_options_value_does_not_end_the_options() {
    for (id, base, args) in [
        (
            "claude",
            &CLAUDE_RPC[..8],
            &["--append-system-prompt", "--", "--permission-mode", "plan"][..],
        ),
        (
            "claude",
            &CLAUDE_RPC[..8],
            &["-n", "--", "--disallowedTools", "Bash"],
        ),
        (
            "pi",
            PI_RPC,
            &["--append-system-prompt", "--", "--no-tools"],
        ),
        (
            "antigravity",
            &ANTIGRAVITY_RPC[..1],
            &["-log-file", "--", "--sandbox"],
        ),
    ] {
        let extra = safe_extra(id);
        let options = RpcLaunchOptions::default()
            .with_permissions(custom_args(args))
            .with_extra_args(extra);
        assert_eq!(
            rpc_args(id, &options),
            concat(&[base, args, &extra]),
            "{id}"
        );
        let plan = direct(id, |b| {
            b.with_permissions(custom_args(args)).with_extra_args(extra)
        });
        assert_eq!(plan.args, concat(&[args, &extra]), "{id}");

        // A real marker after that value still ends the options.
        let both = [args, &["--", "operand"]].concat();
        let options = options.with_permissions(custom_args(&both));
        let tail = ["--", "operand"];
        assert_eq!(
            rpc_args(id, &options),
            concat(&[base, args, &extra, &tail]),
            "{id}"
        );
    }
    // Joined values and values at the end don't use up another word.
    let options = RpcLaunchOptions::default().with_extra_args(safe_extra("claude"));
    for args in [
        &["--name=x", "--", "operand"][..],
        &["-nx", "--", "operand"],
    ] {
        assert_eq!(
            rpc_args(
                "claude",
                &options.clone().with_permissions(custom_args(args))
            ),
            concat(&[
                &CLAUDE_RPC[..8],
                &args[..1],
                &safe_extra("claude"),
                &args[1..]
            ])
        );
    }
    assert_eq!(profile("claude").options_end(&["--name".into()]), 1);
    let dangling = options.with_permissions(custom_args(&["--name"]));
    assert_eq!(
        rpc_args("claude", &dangling),
        concat(&[&CLAUDE_RPC[..8], &["--name"], &safe_extra("claude")])
    );
}

/// Go's `flag` package reads only words with a dash as options, so this `i` is a value.
#[test]
fn a_bare_value_named_like_an_option_does_not_hide_the_marker() {
    let args = ["--project", "i", "--", "note"];
    let extra = safe_extra("antigravity");
    let options = RpcLaunchOptions::default()
        .with_permissions(custom_args(&args))
        .with_extra_args(extra);
    let expected = concat(&[&args[..2], &extra, &args[2..]]);
    assert_eq!(rpc_args("antigravity", &options)[0], "acp");
    assert_eq!(rpc_args("antigravity", &options)[1..], expected);
    let plan = direct("antigravity", |b| {
        b.with_permissions(custom_args(&args))
            .with_extra_args(extra)
    });
    assert_eq!(plan.args, expected);
    let antigravity = profile("antigravity");
    let built = DirectLaunchBuilder::new(antigravity.as_ref(), Path::new(CWD))
        .with_permissions(custom_args(&args))
        .with_extra_args(["--", PRIVATE])
        .build();
    assert_invalid(built, "--", "the launch has its own marker");
}

/// Claude 2.1.332's `--help` lists `--allowedTools <tools...>`, `--tools <tools...>` and
/// `--mcp-config <configs...>`. Each takes bare words until the next option. Pi gives an
/// unknown option the next bare word.
#[test]
fn a_bare_extra_word_cannot_extend_custom_permission_arguments() {
    for (id, args) in [
        ("claude", &["--allowedTools", "Read"][..]),
        ("claude", &["--tools", "Read"]),
        ("claude", &["--mcp-config", "/host.json"]),
        ("claude", &["--tools", "Read", "--", "operand"]),
        ("pi", &["--read-only"]),
    ] {
        let custom = custom_args(args);
        // Some parsers read a negative number as a value, so it may not end the list.
        for word in [PRIVATE, "", "-", "-1", "-12", "-.5", "-5e3"] {
            let context = format!("{id} {args:?} {word:?}");
            let extra = [word, "--verbose"];
            let options = RpcLaunchOptions::default()
                .with_permissions(custom.clone())
                .with_extra_args(extra);
            let conflict = "first extra argument";
            assert_invalid(rpc(id, &options), conflict, &context);
            let profile = profile(id);
            let called_directly = profile.rpc_launch_with_options(&options);
            assert_invalid(called_directly, conflict, &context);
            let built = DirectLaunchBuilder::new(profile.as_ref(), Path::new(CWD))
                .with_permissions(custom.clone())
                .with_extra_args(extra)
                .build();
            assert_invalid(built, conflict, &context);
        }
    }

    // An option first, or no custom arguments to extend.
    let only_env = Permissions::Custom {
        args: Vec::new(),
        env: vec![kv("MINE", "1")],
    };
    for (permissions, extra) in [
        (custom_args(&["--tools", "Read"]), ["--add-dir", "word"]),
        (custom_args(&["--tools", "Read"]), ["-n", "word"]),
        (custom_args(&["--tools", "Read"]), ["--", "word"]),
        (only_env, ["word", "--verbose"]),
        (Permissions::AgentDefault, ["word", "--verbose"]),
        (Permissions::Unattended, ["word", "--verbose"]),
    ] {
        let plan = direct("claude", |b| {
            b.with_permissions(permissions.clone())
                .with_extra_args(extra)
        });
        assert_eq!(plan.args[plan.args.len() - 2..], extra, "{permissions:?}");
    }
}

/// A host profile for a CLI whose `--text` takes any word. `end` replaces its own answer.
struct Operands {
    end: Option<usize>,
    model: Vec<String>,
}

impl AgentProfile for Operands {
    fn id(&self) -> &str {
        "operands"
    }
    fn dialog(&self, _: &str) -> Option<Dialog> {
        None
    }
    fn input_ready(&self, _: &str) -> bool {
        false
    }
    fn launch(&self, _: &Permissions, _: &TrustPolicy, _: &Path, _: ShellKind) -> LaunchPlan {
        let mut plan = LaunchPlan::new("operands");
        plan.args = ["--text", "--", "--safe", "--", "x"].map(Into::into).into();
        plan
    }
    fn options_end(&self, args: &[String]) -> usize {
        assert_eq!(args.len(), 5, "the launch's own arguments");
        self.end.unwrap_or(3)
    }
    fn model_args(&self, _: &ModelChoice, _: &[String]) -> agent_link::Result<Vec<String>> {
        Ok(self.model.clone())
    }
}

#[test]
fn a_host_profile_can_say_where_its_options_end() {
    let build = |end| {
        let profile = Operands {
            end,
            model: Vec::new(),
        };
        DirectLaunchBuilder::new(&profile, Path::new(CWD))
            .with_extra_args(["--extra"])
            .build()
            .unwrap()
            .args
    };
    let expected = ["--text", "--", "--safe", "--extra", "--", "x"];
    assert_eq!(build(None), expected);
    // An index past the end means that there are no operands.
    let expected = ["--text", "--", "--safe", "--", "x", "--extra"];
    assert_eq!(build(Some(99)), expected);

    // By default, the first `--` ends the options.
    let args = |words: &[&str]| {
        words
            .iter()
            .map(|word| word.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(Scripted.options_end(&args(&["--a", "--", "b", "--"])), 1);
    assert_eq!(Scripted.options_end(&args(&["--a", "b"])), 2);
    assert_eq!(Scripted.options_end(&[]), 0);
}

#[test]
fn a_direct_launch_never_drops_a_model_that_maps_to_nothing() {
    let profile = Operands {
        end: Some(0),
        model: Vec::new(),
    };
    let built = DirectLaunchBuilder::new(&profile, Path::new(CWD))
        .with_model(ModelChoice::new("m"))
        .build();
    assert_invalid(built, "model", "empty mapping");
}

/// The builder has already removed the real operands, so any other `--` is a value.
#[test]
fn a_direct_launch_adds_a_model_after_a_value_of_two_dashes() {
    let args = ["--append-system-prompt", "--"];
    for id in ["claude", "pi"] {
        let choice = ModelChoice::new("m");
        let expected = concat(&[&args, &["--model", "m"]]);
        let plan = direct(id, |b| {
            b.with_permissions(custom_args(&args))
                .with_model(choice.clone())
        });
        assert_eq!(plan.args, expected, "{id}");
        let options = RpcLaunchOptions::default()
            .with_permissions(custom_args(&args))
            .with_model(choice);
        assert!(rpc_args(id, &options).ends_with(&expected), "{id}");
    }
    let host = |model: &[&str]| Operands {
        end: None,
        model: model.iter().map(|word| word.to_string()).collect(),
    };
    let build = |host: &Operands| {
        DirectLaunchBuilder::new(host, Path::new(CWD))
            .with_model(ModelChoice::new("m"))
            .build()
    };
    assert_eq!(
        build(&host(&["--use", "m"])).unwrap().args,
        ["--text", "--", "--safe", "--use", "m", "--", "x"]
    );
    assert_invalid(build(&host(&[])), "model", "empty mapping");
}

/// `codex app-server` takes `-c`, so this is an extra argument that it can really use.
#[test]
fn extra_codex_config_follows_the_managed_values() {
    let extra = ["-c", r#"history.persistence="none""#];
    let options = RpcLaunchOptions::default()
        .with_model(ModelChoice::new("m"))
        .with_extra_args(extra);
    assert_eq!(
        rpc_args("codex", &options),
        concat(&[CODEX_RPC, &["-c", r#"model="m""#], &extra])
    );
}

#[test]
fn an_extra_marker_is_refused_where_options_or_operands_can_follow() {
    // Adapters and tools can add options to any RPC launch after it is built.
    for id in ["claude", "codex", "pi", "opencode", "antigravity"] {
        let options = RpcLaunchOptions::default().with_extra_args(["--"]);
        assert_invalid(rpc(id, &options), "--", id);
        let called_directly = profile(id).rpc_launch_with_options(&options);
        assert_invalid(called_directly, "--", id);
    }
    // Nothing follows in a direct launch, unless the launch has its own marker.
    let plan = direct("claude", |b| {
        b.with_model(ModelChoice::new("m"))
            .with_extra_args(["--", "first message"])
    });
    let full_access = ["--permission-mode", "bypassPermissions"];
    assert_eq!(
        plan.args,
        concat(&[&full_access, &["--model", "m", "--", "first message"]])
    );
    let profile = profile("claude");
    let built = DirectLaunchBuilder::new(profile.as_ref(), Path::new(CWD))
        .with_permissions(with_operands())
        .with_extra_args(["--", PRIVATE])
        .build();
    assert_invalid(built, "--", "the launch has its own marker");
}

#[test]
fn an_unchanged_direct_launch_is_the_profiles_own() {
    for id in IDS {
        for pre_trust in [PreTrust::Off, PreTrust::FlagsOnly] {
            for permissions in [Permissions::Unattended, Permissions::AgentDefault, custom()] {
                let trust = trust(pre_trust);
                let expected =
                    profile(id).launch(&permissions, &trust, Path::new(CWD), ShellKind::native());
                let plan = direct(id, |b| b.with_permissions(permissions).with_trust(trust));
                assert_eq!(plan, expected, "{id} {pre_trust:?}");
            }
        }
        let expected = profile(id).launch(
            &Permissions::Unattended,
            &TrustPolicy::default(),
            Path::new(CWD),
            ShellKind::native(),
        );
        assert_eq!(direct(id, |b| b), expected, "{id} defaults");
    }
}

#[test]
fn direct_launches_combine_access_trust_model_extra_arguments_and_program() {
    // Codex leaves its trust argument out on Windows.
    let codex_trust = [
        "-c",
        r#"projects={"/agent-link-test/a b"={trust_level="trusted"}}"#,
    ];
    let codex_base = concat(&[
        &[
            "--dangerously-bypass-approvals-and-sandbox",
            "-c",
            "check_for_update_on_startup=false",
        ],
        if cfg!(windows) { &[] } else { &codex_trust },
    ]);
    let codex_base: Vec<&str> = codex_base.iter().map(String::as_str).collect();
    let permission = kv("OPENCODE_PERMISSION", r#"{"*":"allow"}"#);
    for (id, base, effort, model_words, env_defaults) in [
        (
            "claude",
            &["--permission-mode", "bypassPermissions"][..],
            Some("max"),
            &["--model", "a b", "--effort", "max"][..],
            vec![],
        ),
        (
            "codex",
            &codex_base,
            Some("ultra"),
            &["-m", "a b", "-c", "model_reasoning_effort=ultra"],
            vec![],
        ),
        (
            "pi",
            &["--approve"],
            Some("off"),
            &["--model", "a b", "--thinking", "off"],
            vec![],
        ),
        ("opencode", &[], None, &["-m", "a b"], vec![permission]),
    ] {
        let extra = safe_extra(id);
        let mut choice = ModelChoice::new("a b");
        choice.effort = effort.map(String::from);
        let plan = direct(id, |b| {
            b.with_trust(TrustPolicy::unattended())
                .with_launcher_override(PROGRAM)
                .with_model(choice)
                .with_extra_args(extra)
        });
        assert_eq!(plan.program, PROGRAM);
        assert_eq!(plan.args, concat(&[base, model_words, &extra]), "{id}");
        assert_eq!(plan.env_defaults, env_defaults, "{id}");
        assert!(plan.env.is_empty(), "{id}");
    }
    // Cursor and Antigravity can't choose a model here, but take everything else.
    for (id, base) in [
        ("cursor", &["--force", "--trust"][..]),
        ("antigravity", &["--dangerously-skip-permissions"]),
    ] {
        let extra = safe_extra(id);
        let plan = direct(id, |b| {
            b.with_trust(TrustPolicy::unattended())
                .with_launcher_override(PROGRAM)
                .with_extra_args(extra)
        });
        assert_eq!(plan.program, PROGRAM);
        assert_eq!(plan.args, concat(&[base, &extra]), "{id}");
        let profile = profile(id);
        let builder = DirectLaunchBuilder::new(profile.as_ref(), Path::new(CWD));
        assert_unsupported(builder.with_model(ModelChoice::new("m")).build(), id);
    }
    let opencode = profile("opencode");
    let builder = DirectLaunchBuilder::new(opencode.as_ref(), Path::new(CWD));
    let choice = ModelChoice::new("m").with_effort("high");
    assert_unsupported(builder.with_model(choice).build(), "opencode effort");
}

#[test]
fn a_direct_launch_follows_the_given_profile_and_needs_no_shell() {
    let not_accepting = ClaudeProfile::accepting_bypass_warning(false);
    let plan = DirectLaunchBuilder::new(&not_accepting, Path::new(CWD))
        .build()
        .unwrap();
    assert!(plan.args.is_empty(), "{plan:?}");
    // No line is typed, so text that a shell couldn't carry is kept exactly. On Windows,
    // `claude` can be a `.cmd` file, which `cmd.exe` reads, so the same text is refused.
    let text = "100% \"two\"\nlines & more!";
    let claude = profile("claude");
    let built = DirectLaunchBuilder::new(claude.as_ref(), Path::new(CWD))
        .with_model(ModelChoice::new("%NAME%!"))
        .with_extra_args(["--append-system-prompt", text])
        .build();
    if cfg!(windows) {
        assert_invalid(built, "cmd.exe", "claude can be a .cmd file");
    } else {
        assert_eq!(
            built.unwrap().args[2..],
            ["--model", "%NAME%!", "--append-system-prompt", text]
        );
    }
}

/// Each kind of text that the builder adds is checked on Windows, and only there.
#[test]
fn windows_batch_files_never_get_text_that_cmd_would_run() {
    let choice = |model: &str| ModelChoice::new(model);
    for (case, model, extra, program) in [
        ("model", "s3cret&calc", "--verbose", "claude"),
        ("extra argument", "m", "--x=s3cret|calc", "claude"),
        ("program", "m", "--verbose", "s3cret&claude"),
        // The terminal can replace a missing `.exe` with the `.cmd` beside it.
        ("bare .exe", "s3cret&calc", "--verbose", "claude.exe"),
        ("missing .exe", "s3cret&calc", "--verbose", PROGRAM),
    ] {
        let claude = profile("claude");
        let built = DirectLaunchBuilder::new(claude.as_ref(), Path::new(CWD))
            .with_launcher_override(program)
            .with_model(choice(model))
            .with_extra_args([extra])
            .build();
        if cfg!(windows) {
            assert_invalid(built, "cmd.exe", case);
        } else {
            let plan = built.unwrap();
            assert_eq!(plan.program, program, "{case}");
            assert_eq!(plan.args[2..], ["--model", model, extra], "{case}");
        }
    }
}

/// A host profile whose `rpc_launch_with_options` predates the overrides and ignores them.
#[derive(Default)]
struct Host {
    overrides: RpcOverrides,
    built: AtomicUsize,
}

impl AgentProfile for Host {
    fn id(&self) -> &str {
        "host"
    }
    fn dialog(&self, _: &str) -> Option<Dialog> {
        None
    }
    fn input_ready(&self, _: &str) -> bool {
        false
    }
    fn rpc_overrides(&self) -> RpcOverrides {
        self.overrides
    }
    fn check_user_args(&self, args: &[String]) -> agent_link::Result<()> {
        match args.iter().any(|arg| arg == "--reserved") {
            true => Err(Error::InvalidInput("host refuses --reserved".into())),
            false => Ok(()),
        }
    }
    fn rpc_launch_with_options(&self, options: &RpcLaunchOptions) -> agent_link::Result<RpcLaunch> {
        self.built.fetch_add(1, Ordering::Relaxed);
        Ok(RpcLaunch::new("host", &["--old"]).with_permissions(
            &options.permissions,
            &["--yes"],
            &[],
        ))
    }
}

#[test]
fn an_older_host_profile_is_never_asked_for_what_it_would_ignore() {
    let none = RpcOverrides::default();
    let defaults = RpcLaunchOptions::default();
    let program = defaults.clone().with_launcher_override(PROGRAM);
    let model = defaults.clone().with_model(ModelChoice::new("m"));
    let extra = defaults.clone().with_extra_args(["--extra"]);
    let old = Host::default();
    for options in [&program, &model, &extra] {
        assert_unsupported(RpcLaunch::for_profile(&old, options), "older host profile");
    }
    assert_eq!(old.built.load(Ordering::Relaxed), 0);
    let launch = RpcLaunch::for_profile(&old, &defaults).unwrap();
    assert_eq!(launch.args, ["--old", "--yes"]);
    // A direct call skips the check, as the method's docs say.
    assert_eq!(old.rpc_launch_with_options(&extra).unwrap(), launch);

    // Supporting one override doesn't let the others through.
    for (overrides, allowed) in [
        (none.with_launcher(true), &program),
        (none.with_model(true), &model),
        (none.with_extra_args(true), &extra),
    ] {
        let host = Host {
            overrides,
            ..Host::default()
        };
        for options in [&program, &model, &extra] {
            let built = RpcLaunch::for_profile(&host, options);
            if std::ptr::eq(options, allowed) {
                built.unwrap();
            } else {
                assert_unsupported(built, "another override");
            }
        }
        assert_eq!(host.built.load(Ordering::Relaxed), 1);
    }
}

#[test]
fn host_profiles_get_the_shared_checks_before_they_are_called() {
    let host = Host {
        overrides: RpcOverrides::default()
            .with_launcher(true)
            .with_model(true)
            .with_extra_args(true),
        ..Host::default()
    };
    let defaults = RpcLaunchOptions::default();
    for (options, conflict) in [
        (defaults.clone().with_launcher_override("./x"), "program"),
        (defaults.clone().with_model(ModelChoice::new("-m")), "model"),
        (defaults.clone().with_extra_args(["--"]), "--"),
        (
            defaults
                .clone()
                .with_permissions(custom())
                .with_extra_args([PRIVATE]),
            "first extra argument",
        ),
        (
            defaults.with_extra_args(["--reserved", PRIVATE]),
            "--reserved",
        ),
    ] {
        assert_invalid(RpcLaunch::for_profile(&host, &options), conflict, conflict);
    }
    assert_eq!(host.built.load(Ordering::Relaxed), 0);
    // Direct launches don't use the RPC report: the builder applies these itself.
    let plan = DirectLaunchBuilder::new(&Scripted, Path::new(CWD))
        .with_launcher_override(PROGRAM)
        .with_extra_args(["--extra"])
        .build()
        .unwrap();
    assert_eq!(
        (plan.program.as_str(), &plan.args[..]),
        (PROGRAM, &["--extra".to_owned()][..])
    );
}

#[test]
fn debug_output_hides_extra_arguments_and_the_model() {
    let choice = ModelChoice::new(PRIVATE).with_effort(PRIVATE);
    let extra = ["--token", PRIVATE];
    let options = RpcLaunchOptions::default()
        .with_launcher_override("agent-name")
        .with_model(choice.clone())
        .with_extra_args(extra);
    let builder = DirectLaunchBuilder::new(&Scripted, Path::new(CWD))
        .with_launcher_override("agent-name")
        .with_model(choice)
        .with_extra_args(extra);
    for shown in [
        format!("{options:?}"),
        format!("{options:#?}"),
        format!("{builder:?}"),
    ] {
        assert!(!shown.contains(PRIVATE), "{shown}");
        assert!(shown.contains("agent-name"), "{shown}");
        assert!(shown.contains("has_model_choice: true"), "{shown}");
        assert!(shown.contains("extra_arg_count: 2"), "{shown}");
    }
}
