//! Codex's model lookup, through real pipes. The fake agent fails on any request except
//! `initialize` and `model/list`, so a lookup that started a thread would fail too.

use std::time::Duration;

use agent_link::probe::{ModelProbeError, probe_models};

use super::common::models::{Lookup, ids, profile, rows};

/// What the agent is sent, given the cursor of each page.
fn requests(cursors: &[&str]) -> Vec<String> {
    let page = |cursor: &&str| match *cursor {
        "" => "model/list null 100".to_owned(),
        cursor => format!("model/list {cursor:?} 100"),
    };
    let start = ["initialize", "initialized"].map(str::to_owned);
    start.into_iter().chain(cursors.iter().map(page)).collect()
}

#[test]
fn a_lookup_reads_every_page_and_never_starts_a_thread() {
    let lookup = Lookup::new("sample");
    let (result, report) = lookup.run("codex");
    let model = |letter: char, efforts: &[&str], effort: &str, is_default| {
        let efforts = efforts.iter().map(|effort| (*effort).to_owned()).collect();
        (
            format!("made-up-model-{}", letter.to_lowercase()),
            Some(format!("Made-up label {letter}")),
            Some(efforts),
            Some(effort.to_owned()),
            is_default,
        )
    };
    assert_eq!(
        rows(&result.unwrap()),
        [
            model('B', &["xhigh", "minimal"], "minimal", false),
            model('C', &["ultra"], "ultra", true),
            model('A', &["none", "max", "low"], "max", false),
        ]
    );
    assert_eq!(lookup.input(), requests(&["", "made-up-cursor-1"]));
    // The CLI's own permissions, and no model.
    assert_eq!(report.args[1..], ["app-server"]);
}

#[test]
fn long_lists_work_up_to_the_limits() {
    for (scene, count, pages) in [("large", 100, 1), ("most", 1000, 10), ("20-pages", 20, 20)] {
        let lookup = Lookup::new(scene);
        let ids = ids(&lookup.run("codex").0.unwrap());
        assert_eq!(ids.len(), count, "{scene}");
        assert_eq!(ids[count - 1], format!("made-up-model-{}", count - 1));
        assert_eq!(lookup.input().len(), pages + 2, "{scene}");
    }
}

#[test]
fn a_lookup_stops_at_a_repeated_cursor_and_at_every_limit() {
    let cursor = |page| format!("made-up-cursor-{page}");
    for (scene, expected, pages) in [
        ("repeated", ModelProbeError::RepeatedCursor, 2),
        ("loop", ModelProbeError::RepeatedCursor, 4),
        ("endless", ModelProbeError::TooManyPages, 20),
        ("too-many", ModelProbeError::TooManyModels, 11),
    ] {
        let lookup = Lookup::new(scene);
        let (result, _) = lookup.run("codex");
        assert_eq!(result.err(), Some(expected), "{scene}");
        let cursors: Vec<String> = (1..pages).map(cursor).collect();
        let mut all = vec![""];
        all.extend(cursors.iter().map(String::as_str));
        assert_eq!(lookup.input(), requests(&all), "{scene}");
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
    ] {
        let lookup = Lookup::new(scene);
        let (result, _) = lookup.run("codex");
        assert_eq!(result.err(), Some(expected), "{scene}");
        assert_eq!(lookup.input(), requests(&[""]), "{scene}");
    }
    let lookup = Lookup::new("refused-start");
    let (result, _) = lookup.run("codex");
    assert_eq!(result.err(), Some(ModelProbeError::Refused));
    assert_eq!(lookup.input(), ["initialize"]);
}

/// Each page is well under 1 MiB. The limit covers all of them together.
#[test]
fn the_output_limit_covers_every_page() {
    let lookup = Lookup::new("long-pages");
    let (result, _) = lookup.run("codex");
    assert_eq!(result.err(), Some(ModelProbeError::OutputTooLarge));
    let pages = lookup.input().len() - 2;
    assert!((2..=5).contains(&pages), "{pages}");
}

/// Each page is quick enough, but all of them together aren't. If each request had its own
/// deadline, the lookup would reach the 20-page limit instead.
#[test]
fn one_deadline_covers_every_page() {
    let mut lookup = Lookup::new("slow-pages");
    // A busy computer may need the longer one to get past the first page.
    for seconds in [3, 8] {
        lookup.options.timeout = Duration::from_secs(seconds);
        let result = probe_models(&*profile("codex"), &lookup.target(), &lookup.options);
        assert_eq!(result.err(), Some(ModelProbeError::TimedOut));
        if lookup.input().len() > 3 {
            return;
        }
    }
    panic!("the agent never got past the first page");
}

#[test]
fn a_silent_agent_times_out_and_leaves_nothing_running() {
    Lookup::new("silent").times_out("codex");
}
