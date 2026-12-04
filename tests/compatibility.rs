//! Metadata is tied to its artifacts, never upgraded into a provider-wide claim.
#![cfg(feature = "agent")]
use agent_link::agent::{ProfileRegistry, compatibility::EvidenceKind};
use std::path::Path;

#[test]
fn profile_evidence_artifacts_and_recorded_versions_exist() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let registry = ProfileRegistry::builtin();
    for id in registry.ids() {
        let metadata = registry.get(&id).unwrap().compatibility();
        assert_eq!(metadata.revision, Some(env!("CARGO_PKG_VERSION")));
        for evidence in metadata.evidence {
            let source = Path::new(evidence.source);
            assert!(
                !source.starts_with("internal-docs"),
                "{id}: public compatibility evidence must not depend on local developer notes: {}",
                source.display()
            );
            let path = root.join(source);
            assert!(path.is_file(), "{id}: {}", path.display());
            if evidence.kind == EvidenceKind::LiveCheck {
                let report = std::fs::read_to_string(&path).unwrap();
                if let Some(version) = evidence.cli_version {
                    assert!(
                        report.contains(version),
                        "{id}: live-check report {} does not record CLI version {version}",
                        path.display()
                    );
                }
            }
            if evidence.kind == EvidenceKind::CapturedTerminal {
                let meta = std::fs::read_to_string(path.with_extension("meta")).unwrap();
                assert!(meta.lines().any(|l| l == format!("agent={id}")));
                assert!(
                    meta.lines()
                        .any(|l| l == format!("version={}", evidence.cli_version.unwrap()))
                );
            }
        }
    }
}

#[test]
fn antigravity_distinguishes_the_raw_pty_from_managed_delivery() {
    use agent_link::agent::compatibility::Support;

    let profile = ProfileRegistry::builtin().get("antigravity").unwrap();
    let metadata = profile.compatibility();
    assert_eq!(metadata.pty, Support::Unsupported);
    assert_eq!(metadata.rpc_launch, Support::Supported);
    assert_eq!(metadata.login_check, Support::Unsupported);
    assert!(metadata.evidence.iter().any(|record| {
        record.operation == "raw PTY launch to interactive onboarding"
            && record.kind == EvidenceKind::LiveCheck
            && record.cli_version == Some("1.5.17")
            && record.platform == Some("macos-aarch64")
    }));
    // Neither 1.5.20 check sent a prompt, so no record may claim that a turn uses a change.
    let changes = metadata.evidence.iter();
    let changes: Vec<_> = changes
        .filter(|record| record.cli_version == Some("1.5.20"))
        .collect();
    assert_eq!(changes.len(), 2);
    for record in changes {
        assert!(record.operation.ends_with("without a prompt"), "{record:?}");
        assert_eq!(record.kind, EvidenceKind::LiveCheck);
    }
    let record = metadata.evidence.iter();
    let mut record = record.filter(|record| record.operation.contains("model, effort and mode"));
    assert_eq!(record.next().unwrap().cli_version, Some("1.5.20"));
    assert!(record.next().is_none());
}

/// T-004's ACP results for each agent and version, each in one row of the report. They
/// name only what was run: neither changed a model, and Antigravity restored nothing.
#[test]
fn acp_session_evidence_names_each_recorded_version_and_row() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let registry = ProfileRegistry::builtin();
    for (id, version, operation, rows) in [
        (
            "opencode",
            "2.4.2",
            "ACP initialize advertises session/resume and session/load; both restore the \
             exact session without a prompt, and a made-up ID is rejected",
            &[
                "`session-resume: advertised`, `session-load: advertised`",
                "`resume-without-turn: passed`, `load-same-session: passed`, \
                 `resume-made-up-id: rejected`",
            ][..],
        ),
        (
            "opencode",
            "2.4.2",
            "ACP permission requests offer allow_once, allow_always and reject_once, \
             in that order",
            &["`allow_once`, `allow_always`, `reject_once`, in that order"],
        ),
        (
            "opencode",
            "2.4.2",
            "ACP full access with the V2 rule in OPENCODE_CONFIG_CONTENT, for file reads \
             in the main session and a direct subagent",
            &[
                "`full-access-reader: main-session`",
                "`full-access-reader: subagent`",
            ],
        ),
        (
            "antigravity",
            "1.5.20",
            "ACP initialize advertises session/resume and session/load, without a prompt",
            &["`session-resume: advertised`, `session-load: advertised`"],
        ),
    ] {
        let metadata = registry.get(id).unwrap().compatibility();
        let record = metadata.evidence.iter().find(|e| e.operation == operation);
        let record = record.unwrap_or_else(|| panic!("{id}: {operation}"));
        assert_eq!(record.kind, EvidenceKind::LiveCheck);
        assert_eq!(record.cli_version, Some(version));
        assert_eq!(record.platform, Some("macos-aarch64"));
        assert_eq!(record.source, "docs/agent-launch-validation.md");
        let report = std::fs::read_to_string(root.join(record.source)).unwrap();
        let name = if id == "opencode" {
            "OpenCode"
        } else {
            "Antigravity"
        };
        let prefix = format!("| {name} {version} | macos-aarch64 |");
        for part in rows {
            let found = report
                .lines()
                .any(|row| row.starts_with(&prefix) && row.contains(part));
            assert!(found, "{id}: {part}");
        }
    }
    // Neither profile has evidence that an ACP model or effort change works.
    for id in ["opencode", "antigravity"] {
        let metadata = registry.get(id).unwrap().compatibility();
        let changes = metadata
            .evidence
            .iter()
            .filter(|e| e.operation.contains("ACP model"));
        assert!(
            changes
                .into_iter()
                .all(|e| e.operation.ends_with("without a prompt"))
        );
    }
}

#[test]
fn question_recognition_names_the_recorded_layout_for_each_builtin() {
    let registry = ProfileRegistry::builtin();
    for (id, version, fixture) in [
        ("claude", "2.1.296", "claude-2.1.296-question-single.bin"),
        ("codex", "0.154.0", "codex-0.154.0-question-plan.bin"),
        ("opencode", "1.18.21", "opencode-1.18.21-question.bin"),
        (
            "cursor",
            "2026.11.13-eacade1",
            "cursor-2026.11.13-shell-approval-renderer.bin",
        ),
    ] {
        let profile = registry.get(id).unwrap();
        let record = profile
            .compatibility()
            .evidence
            .iter()
            .find(|e| e.operation == "question dialog recognition")
            .unwrap();
        assert_eq!(record.kind, EvidenceKind::CapturedTerminal);
        assert_eq!(record.source, format!("tests/fixtures/{fixture}"));
        assert_eq!(record.cli_version, Some(version));
        assert_eq!(record.platform, Some("macos-aarch64"));
    }
    assert!(
        registry
            .get("pi")
            .unwrap()
            .compatibility()
            .evidence
            .iter()
            .all(|e| e.operation != "question dialog recognition")
    );
}

#[test]
fn the_opencode_model_flag_is_a_declaration_and_only_its_argv_is_tested() {
    let metadata = ProfileRegistry::builtin()
        .get("opencode")
        .unwrap()
        .compatibility();
    let record = |operation| {
        metadata
            .evidence
            .iter()
            .find(|e| e.operation == operation)
            .unwrap()
    };
    let flag = record("PTY model flag in the default TUI command");
    assert_eq!(flag.kind, EvidenceKind::Declaration);
    assert_eq!(flag.cli_version, Some("1.18.21"));
    assert_eq!(flag.platform, None);
    // The cited manual keeps the caveat with the version.
    let manual =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(flag.source)).unwrap();
    let manual = manual.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(manual.contains(
        "listed by opencode 1.18.21's TUI help per prior measurement; \
         not re-recorded here; opencode 2.x not covered"
    ));
    let argv = record("PTY model and effort argv construction");
    assert_eq!(argv.kind, EvidenceKind::SyntheticFixture);
    assert_eq!(argv.cli_version, None);
}

#[test]
fn claude_writer_binding_and_final_reply_evidence_match_the_paired_capture() {
    const SOURCE: &str = "tests/fixtures/transcripts/claude-2.1.296/capture.json";
    let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR")).join(SOURCE);
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    assert_eq!(manifest["kind"], "captured-transcript");
    assert_eq!(manifest["provider"], "claude");
    assert_eq!(manifest["launchMode"], "direct");
    assert_eq!(manifest["version"], "2.1.296");
    assert_eq!(manifest["platformId"], "macos-aarch64");
    let operations = [
        "direct PTY transcript writer binding with host-enforced exclusive access",
        "direct PTY final reply parsing",
    ];
    assert_eq!(manifest["operations"], serde_json::json!(operations));

    let profile = ProfileRegistry::builtin().get("claude").unwrap();
    let metadata = profile.compatibility();
    for operation in operations {
        let evidence = metadata
            .evidence
            .iter()
            .find(|e| e.operation == operation)
            .unwrap();
        assert_eq!(evidence.kind, EvidenceKind::CapturedTranscript);
        assert_eq!(evidence.source, SOURCE);
        assert_eq!(evidence.cli_version, manifest["version"].as_str());
        assert_eq!(evidence.platform, manifest["platformId"].as_str());
    }

    let pair = &manifest["twoTerminals"];
    for writer in pair["writers"].as_object().unwrap().values() {
        assert_eq!(writer["version"], manifest["version"]);
        assert_eq!(writer["kind"], "interactive");
        assert_eq!(writer["entrypoint"], "cli");
        assert_eq!(writer["pidDomain"], "darwin");
    }
    let recordings = pair["transcripts"]
        .as_array()
        .unwrap()
        .iter()
        .chain(std::iter::once(
            &manifest["overlappingResume"]["transcript"],
        ));
    for recording in recordings {
        let path = manifest_path
            .parent()
            .unwrap()
            .join(recording["file"].as_str().unwrap());
        let data = std::fs::read_to_string(path).unwrap();
        assert_eq!(
            recording["projectedRecords"].as_u64(),
            Some(data.lines().count() as u64)
        );
    }
}

/// The order is proven only in safe mode: with other settings, a hook can report the ID
/// before any input. So the record must name the option, and there must be no other.
#[test]
fn claude_resume_evidence_names_the_recorded_version_order_and_option() {
    let profile = ProfileRegistry::builtin().get("claude").unwrap();
    let metadata = profile.compatibility();
    let resume: Vec<_> = metadata
        .evidence
        .iter()
        .filter(|e| e.operation.contains("resume"))
        .collect();
    let [record] = resume[..] else {
        panic!("expected one resume record: {resume:?}");
    };
    assert_eq!(record.kind, EvidenceKind::LiveCheck);
    assert_eq!(record.cli_version, Some("2.1.332"));
    assert_eq!(record.platform, Some("macos-aarch64"));
    assert!(record.operation.contains("after-first-input"));
    assert!(record.operation.contains("--safe-mode"));
    assert_eq!(record.source, "docs/agent-launch-validation.md");

    // The report has the same version, platform, option and order, in one row.
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(record.source);
    let report = std::fs::read_to_string(path).unwrap();
    let rows: Vec<_> = report
        .lines()
        .filter(|line| line.contains("`raw-session-id: "))
        .collect();
    let [row] = rows[..] else {
        panic!("expected one row: {rows:?}");
    };
    for part in [
        "| Claude 2.1.332 | macos-aarch64 |",
        "`--safe-mode`",
        "`raw-session-id: after-first-input`",
        "`raw-id-match: matched`",
        "`raw-turn: completed`",
    ] {
        assert!(row.contains(part), "{part}: {row}");
    }
}

/// Each built-in CLI source's best-effort ambient evidence: the captures its parser
/// replays, each recording the version declared, and the offline lookup tests. Nothing
/// claims a live check of the ambient tier.
#[cfg(feature = "turns")]
#[test]
fn ambient_evidence_names_its_captures_and_their_recorded_versions() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let registry = ProfileRegistry::builtin();
    for id in ["claude", "codex", "pi", "cursor"] {
        let profile = registry.get(id).unwrap();
        assert!(profile.ambient_turns().is_some(), "{id}");
        let metadata = profile.compatibility();
        let ambient: Vec<_> = metadata
            .evidence
            .iter()
            .filter(|e| e.operation.starts_with("best-effort ambient"))
            .collect();
        assert!(
            ambient
                .iter()
                .any(|e| e.kind == EvidenceKind::SyntheticFixture
                    && e.source == "tests/ambient_sources.rs"
                    && e.cli_version.is_none()),
            "{id}: offline lookup evidence"
        );
        let captures: Vec<_> = ambient
            .iter()
            .filter(|e| e.kind != EvidenceKind::SyntheticFixture)
            .collect();
        assert!(
            captures.len() >= 2,
            "{id}: its own capture and the controlled one"
        );
        for evidence in captures {
            let version = evidence.cli_version.expect("a recorded CLI version");
            let record = std::fs::read_to_string(root.join(evidence.source)).unwrap();
            assert!(
                record.contains(version),
                "{id}: {} does not record CLI version {version}",
                evidence.source
            );
            if let Some(dir) = evidence
                .source
                .strip_prefix("tests/fixtures/transcripts/ambient/")
            {
                assert!(dir.starts_with(&format!("{id}-{version}/")), "{id}: {dir}");
            }
        }
    }
    let opencode = registry.get("opencode").unwrap();
    // OpenCode writes no transcript: it has a feed, declared and tested against a scripted
    // server only, and no captured or live ambient evidence.
    assert!(opencode.ambient_turns().is_none());
    assert!(opencode.ambient_feed().is_some());
    let metadata = opencode.compatibility();
    let ambient: Vec<_> = metadata
        .evidence
        .iter()
        .filter(|e| e.operation.contains("ambient"))
        .collect();
    assert!(!ambient.is_empty());
    assert!(ambient.iter().all(|e| matches!(
        e.kind,
        EvidenceKind::Declaration | EvidenceKind::SyntheticFixture
    )));
}

#[cfg(feature = "codex")]
#[test]
fn codex_protocol_provenance_is_synthetic_and_pinned() {
    let provenance: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/codex-app-server/provenance.json")).unwrap();
    assert_eq!(provenance["revision"], agent_link::codex::PROTOCOL_REVISION);
    assert_eq!(provenance["kind"], "synthetic");
    let evidence = &agent_link::codex::COMPATIBILITY_EVIDENCE[0];
    assert_eq!(evidence.kind, EvidenceKind::SyntheticFixture);
    assert!(evidence.cli_version.is_none());
    assert!(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(evidence.source)
            .exists()
    );
}

/// The final live runs through a host's finished app-session drivers, on the installed
/// versions: one record for each agent, and a passing row in the report for each action.
/// Antigravity 1.5.20's run is only in the report: its profile records stay the two checks
/// without a prompt (`antigravity_distinguishes_the_raw_pty_from_managed_delivery`).
#[test]
fn host_app_session_evidence_names_each_final_run_and_its_rows() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let registry = ProfileRegistry::builtin();
    // Full access is proven only where any tool that could do the action needs approval
    // by default; OpenCode's run shows only that it ran with no request.
    for (id, name, version, full_access) in [
        ("claude", "Claude", "2.1.337", "`full-access: covered`"),
        ("codex", "Codex", "0.172.0", "`full-access: covered`"),
        (
            "opencode",
            "OpenCode",
            "2.4.2",
            "`full-access: ran-unattended`",
        ),
        ("pi", "Pi", "1.7.0", "`full-access: covered`"),
    ] {
        let metadata = registry.get(id).unwrap().compatibility();
        let records: Vec<_> = metadata
            .evidence
            .iter()
            .filter(|e| e.operation.starts_with("host app session:"))
            .collect();
        let [record] = records[..] else {
            panic!("{id}: expected one host app-session record: {records:?}");
        };
        assert_eq!(record.kind, EvidenceKind::LiveCheck, "{id}");
        assert_eq!(record.cli_version, Some(version), "{id}");
        assert_eq!(record.platform, Some("macos-aarch64"), "{id}");
        assert_eq!(record.source, "docs/agent-launch-validation.md", "{id}");
        assert!(record.operation.contains("local stdio MCP call"), "{id}");
        let report = std::fs::read_to_string(root.join(record.source)).unwrap();
        let prefix = format!("| {name} {version} | macos-aarch64 | App session:");
        for part in [
            "`prompt: completed`",
            full_access,
            "`resume: passed`",
            "`model-lookup: listed`",
            "`mcp-call: completed`",
        ] {
            let found = report
                .lines()
                .any(|row| row.starts_with(&prefix) && row.contains(part));
            assert!(found, "{id}: {part}");
        }
    }
}
