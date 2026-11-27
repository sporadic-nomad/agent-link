//! Opt-in native ACP check. Launch through scripts/check_antigravity_acp.py.
#![cfg(all(
    feature = "acp",
    feature = "probe",
    target_os = "macos",
    target_arch = "aarch64"
))]

use std::path::Path;
use std::time::{Duration, Instant};

use agent_link::acp::{AcpClient, AcpEvents, AcpLimits, RequestOutcome, RequestTicket};
use agent_link::agent::{
    AgentProfile, Permissions, ProfileRegistry, RpcLaunchOptions, ShellKind, TrustPolicy,
};
use agent_link::env::EnvPolicy;
use agent_link::portable::{CompletionStatus, EventKind};
use agent_link::probe::{ProbeMode, ProbeOptions, probe_agents_detailed};
use agent_link::rpc::RpcSpawnSpec;
use agent_link::{Confidence, ForegroundOwner, PtySize, SpawnSpec, Terminal};

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(12)
}

fn outcome(ticket: RequestTicket) -> std::sync::Arc<RequestOutcome> {
    ticket.wait_until(deadline()).expect("settled ACP request")
}

fn success(ticket: RequestTicket) {
    let result = outcome(ticket);
    assert!(matches!(*result, RequestOutcome::Response(_)), "{result:?}");
}

fn isolated_env(root: &Path, home: &str) -> EnvPolicy {
    let mut env = EnvPolicy {
        inherit: false,
        ..EnvPolicy::default()
    };
    env.set("HOME", root.join(home))
        .set("PATH", root)
        .set("TMPDIR", root);
    env
}

fn set_model_peer(env: &mut EnvPolicy, url: &str) {
    env.set("GEMINI_API_KEY", "agent-link-dummy-key")
        .set("GOOGLE_GEMINI_BASE_URL", url);
}

fn check_raw_pty(profile: &dyn AgentProfile, root: &Path, url: &str) {
    let workspace = root.join("workspace");
    let plan = profile.launch(
        &Permissions::Unattended,
        &TrustPolicy::default(),
        &workspace,
        ShellKind::Posix,
    );
    let mut spec = SpawnSpec::direct(
        &plan.program,
        &plan.args,
        workspace,
        PtySize {
            rows: 32,
            cols: 110,
        },
    );
    spec.env = isolated_env(root, "interactive");
    set_model_peer(&mut spec.env, url);
    plan.merge_env_into(&mut spec.env);
    let (term, events) = Terminal::spawn(spec).unwrap();
    let end = deadline();
    loop {
        events.recv_deadline(end).unwrap_or_else(|err| {
            panic!(
                "raw PTY onboarding output: {err:?}; last screen: {:?}",
                term.screen()
            )
        });
        if let Some(screen) = term.screen().filter(|screen| {
            screen.bracketed_paste && screen.text().to_ascii_lowercase().contains("color scheme")
        }) {
            assert!(!profile.input_ready(&screen.text()));
            break;
        }
    }
    assert_eq!(term.foreground().owner, ForegroundOwner::Agent);
    assert_eq!(term.foreground().confidence, Confidence::Exact);
    // Leave the entire onboarding flow to the user.
    if std::env::var_os("AGENT_LINK_AGY_INJECT_HANG").is_some() {
        std::fs::write(root.join("hang-ready"), b"").unwrap();
        loop {
            std::thread::park();
        }
    }
}

fn spawn(
    profile: &dyn AgentProfile,
    root: &Path,
    url: Option<&str>,
    permissions: Permissions,
    restore: bool,
) -> (AcpClient, AcpEvents) {
    let mut launch = profile
        .rpc_launch_with_options(
            &RpcLaunchOptions::default()
                .with_permissions(permissions)
                .with_resume(restore),
        )
        .unwrap();
    launch.args.push("--disable-telemetry".into());
    let mut spec = RpcSpawnSpec::new(launch, root.join("workspace"));
    spec.shell = Some("/bin/sh".into());
    spec.env = isolated_env(
        root,
        if url.is_some() {
            "authenticated"
        } else {
            "signed-out"
        },
    );
    if let Some(url) = url {
        set_model_peer(&mut spec.env, url);
    }
    let (client, events) = AcpClient::spawn(spec, AcpLimits::default()).unwrap();
    success(
        client
            .initialize(
                "agent-link-local-check",
                env!("CARGO_PKG_VERSION"),
                deadline(),
            )
            .unwrap(),
    );
    let initialized = client.snapshot().initialized.unwrap();
    assert_eq!(initialized["protocolVersion"], 1);
    assert_eq!(initialized["agentInfo"]["version"], "1.5.17");
    (client, events)
}

#[test]
#[ignore = "requires the sandboxed agy launcher and local peer from scripts/check_antigravity_acp.py"]
fn antigravity_local_peer() {
    let root = std::path::PathBuf::from(
        std::env::var_os("AGENT_LINK_AGY_SMOKE_ROOT")
            .expect("run scripts/check_antigravity_acp.py"),
    );
    let url = std::env::var("AGENT_LINK_AGY_SMOKE_URL").unwrap();
    let workspace = root.join("workspace");
    let cwd = workspace.to_str().unwrap();
    let profile = ProfileRegistry::builtin().get("antigravity").unwrap();
    let mut options = ProbeOptions::default();
    options.timeout = Duration::from_secs(12);
    options.mode = ProbeMode::Direct;
    options.cwd = Some(workspace.clone());
    let reports = probe_agents_detailed(
        std::slice::from_ref(&profile),
        &isolated_env(&root, "signed-out"),
        &options,
    );
    let report = &reports["antigravity"];
    assert!(report.result.installed, "{report:?}");
    assert_eq!(report.result.signed_in, None);
    assert_eq!(report.version_output.as_deref(), Some("1.5.17"));

    {
        let (client, _events) = spawn(
            profile.as_ref(),
            &root,
            None,
            Permissions::AgentDefault,
            false,
        );
        let error = outcome(client.session_new(cwd, deadline()).unwrap());
        let RequestOutcome::RemoteError(error) = &*error else {
            panic!("expected native authentication error, got {error:?}");
        };
        assert_eq!(error["code"], -32000);
        assert_eq!(error["message"], "Authentication required");
        assert_eq!(client.snapshot().session_id, None);
    }

    let id = {
        let (client, events) = spawn(
            profile.as_ref(),
            &root,
            Some(&url),
            Permissions::Unattended,
            false,
        );
        success(client.session_new(cwd, deadline()).unwrap());
        let id = client.snapshot().session_id.unwrap();
        let end = deadline();
        let prompt = client.prompt("Reply with PONG.", end).unwrap();
        let mut text = String::new();
        loop {
            let event = events.recv_until(end).expect("ACP prompt event");
            match event.portable.kind {
                EventKind::Text { text: delta, .. } => text.push_str(&delta),
                EventKind::TurnCompleted { status, .. } => {
                    assert_eq!(status, CompletionStatus::Completed);
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(text.trim(), "PONG");
        let result = outcome(prompt);
        let RequestOutcome::Response(result) = &*result else {
            panic!("expected native prompt result, got {result:?}");
        };
        assert_eq!(result["stopReason"], "end_turn");
        id
    };

    for load in [false, true] {
        let (client, _events) = spawn(
            profile.as_ref(),
            &root,
            Some(&url),
            Permissions::AgentDefault,
            true,
        );
        let restore = if load {
            client.session_load(&id, cwd, deadline())
        } else {
            client.session_resume(&id, cwd, deadline())
        };
        success(restore.unwrap());
        assert_eq!(client.snapshot().session_id.as_deref(), Some(id.as_str()));
    }

    // Hold a live ACP session alongside the PTY to exercise cleanup of both.
    let _held_acp = std::env::var_os("AGENT_LINK_AGY_INJECT_HANG").map(|_| {
        spawn(
            profile.as_ref(),
            &root,
            Some(&url),
            Permissions::AgentDefault,
            false,
        )
    });
    check_raw_pty(profile.as_ref(), &root, &url);
}
