//! Claude's model lookup, through real pipes. The fake agent fails on any input except
//! `initialize`, so a lookup that sent a message would fail too.

use agent_link::probe::ModelProbeError;

use super::common::models::{Lookup, ids, rows};

const INITIALIZE: [&str; 1] = ["control_request initialize"];

#[test]
fn a_lookup_reads_the_initialize_response_and_sends_nothing_else() {
    let lookup = Lookup::new("sample");
    let (result, report) = lookup.run("claude");
    let model = |letter: char, efforts| {
        let id = format!("made-up-model-{}", letter.to_lowercase());
        let label = Some(format!("Made-up label {letter}"));
        (id, label, efforts, None, false)
    };
    let efforts = Some(vec!["max".into(), "low".into()]);
    assert_eq!(
        rows(&result.unwrap()),
        [
            model('C', None),
            model('A', efforts),
            model('B', Some(Vec::new())),
        ]
    );
    assert_eq!(lookup.input(), INITIALIZE);
    // The launch of every session with the CLI's own permissions, and the one option that
    // turns off hooks and MCP servers. There's no prompt, model or session in it.
    assert_eq!(
        report.args[1..],
        [
            "--output-format",
            "stream-json",
            "--input-format",
            "stream-json",
            "--verbose",
            "--safe-mode",
        ]
    );
}

#[test]
fn long_lists_work_up_to_the_limit() {
    for (scene, count) in [("large", 100), ("most", 1000)] {
        let lookup = Lookup::new(scene);
        let ids = ids(&lookup.run("claude").0.unwrap());
        assert_eq!(ids.len(), count, "{scene}");
        assert_eq!(ids[count - 1], format!("made-up-model-{}", count - 1));
    }
}

#[test]
fn everything_else_is_an_error_and_never_an_empty_list() {
    for (scene, expected) in [
        ("empty", ModelProbeError::NoModels),
        ("malformed", ModelProbeError::Unreadable),
        ("not-json", ModelProbeError::Unreadable),
        ("utf8", ModelProbeError::Unreadable),
        ("refused", ModelProbeError::Refused),
        ("eof", ModelProbeError::Failed),
        ("crash", ModelProbeError::Failed),
        ("long-line", ModelProbeError::OutputTooLarge),
        ("long-output", ModelProbeError::OutputTooLarge),
        ("too-many", ModelProbeError::TooManyModels),
    ] {
        let lookup = Lookup::new(scene);
        let (result, _) = lookup.run("claude");
        assert_eq!(result.err(), Some(expected), "{scene}");
        assert_eq!(lookup.input(), INITIALIZE, "{scene}");
    }
}

#[test]
fn a_silent_agent_times_out_and_leaves_nothing_running() {
    Lookup::new("silent").times_out("claude");
}
