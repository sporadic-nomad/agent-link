//! Reads each made-up sample from `tests/fixtures/model-lookup/` and broken versions of it,
//! and runs the list commands as stub scripts. The Claude and Codex lookups are in
//! `tests/claude_adapter/models.rs` and `tests/codex_adapter/models.rs`, and every lookup's
//! environment is in `tests/probe_agents/models.rs`.

use serde_json::{Value, json};

use super::*;
use crate::codex::ModelPage;

const CLAUDE: &str = include_str!("../../../tests/fixtures/model-lookup/claude-2.1.332.json");
const CODEX: &str = include_str!("../../../tests/fixtures/model-lookup/codex-0.172.0.json");
const OPENCODE: &str = include_str!("../../../tests/fixtures/model-lookup/opencode-2.4.2.txt");
const PI: &str = include_str!("../../../tests/fixtures/model-lookup/pi-1.7.0.txt");
const ANTIGRAVITY: &str =
    include_str!("../../../tests/fixtures/model-lookup/antigravity-1.5.20.txt");

/// What Pi 1.7.0 prints when there are no models, from its source. It exits with 0.
const PI_NONE: &str = "No models available. Use /login to log into a provider via OAuth or \
                       API key. See:\n  /made-up/docs/providers.md\n  /made-up/docs/models.md\n";

type Listed = Result<ModelList, ModelProbeError>;
type Read = fn(&str) -> Listed;

/// `(id, label, efforts, default effort, is default)`, because `Debug` hides names.
type Row<'a> = (
    &'a str,
    Option<&'a str>,
    Option<Vec<&'a str>>,
    Option<&'a str>,
    bool,
);

fn row(model: &ModelInfo) -> Row<'_> {
    let efforts = model.efforts.as_ref();
    (
        &model.id,
        model.label.as_deref(),
        efforts.map(|efforts| efforts.iter().map(String::as_str).collect()),
        model.default_effort.as_deref(),
        model.is_default,
    )
}

fn rows(list: &ModelList) -> Vec<Row<'_>> {
    assert_eq!(list.source, ModelSource::Cli);
    list.models.iter().map(row).collect()
}

fn ids(list: &Listed) -> Vec<&str> {
    let list = list.as_ref().expect("a list");
    rows(list).into_iter().map(|row| row.0).collect()
}

fn claude(models: Value) -> Listed {
    parse::claude(&json!({
        "type": "control_response",
        "response": {"subtype": "success", "response": {"models": models}},
    }))
}

/// Looks up a list that has these pages. The cursor of each is its index.
fn codex(pages: &[Value]) -> Listed {
    codex_list(|cursor| {
        let index = cursor.map_or(0, |cursor| cursor.parse::<usize>().unwrap());
        ModelPage::read(&pages[index]).ok_or(ModelProbeError::Unreadable)
    })
}

fn codex_models(models: Value) -> Listed {
    codex(&[json!({"data": models, "nextCursor": null})])
}

#[test]
fn every_sample_is_read_in_order() {
    let list = parse::claude(&serde_json::from_str(CLAUDE).unwrap()).unwrap();
    let efforts = Some(vec!["max", "low"]);
    assert_eq!(
        rows(&list),
        [
            (
                "made-up-model-c",
                Some("Made-up label C"),
                None,
                None,
                false
            ),
            (
                "made-up-model-a",
                Some("Made-up label A"),
                efforts,
                None,
                false
            ),
            (
                "made-up-model-b",
                Some("Made-up label B"),
                Some(vec![]),
                None,
                false
            ),
        ]
    );

    let pages: Vec<Value> = serde_json::from_str(CODEX).unwrap();
    let mut cursors = Vec::new();
    let list = codex_list(|cursor| {
        cursors.push(cursor.map(str::to_owned));
        Ok(ModelPage::read(&pages[cursors.len() - 1]).unwrap())
    });
    assert_eq!(cursors, [None, Some("made-up-cursor-1".to_owned())]);
    let model = |id, label, efforts: &[&'static str], effort, is_default| {
        (
            id,
            Some(label),
            Some(efforts.to_vec()),
            Some(effort),
            is_default,
        )
    };
    assert_eq!(
        rows(&list.unwrap()),
        [
            // It's `model`, not `id`, and hidden models are listed too.
            model(
                "made-up-model-b",
                "Made-up label B",
                &["xhigh", "minimal"],
                "minimal",
                false
            ),
            model(
                "made-up-model-c",
                "Made-up label C",
                &["ultra"],
                "ultra",
                true
            ),
            model(
                "made-up-model-a",
                "Made-up label A",
                &["none", "max", "low"],
                "max",
                false
            ),
        ]
    );

    let plain = |id| (id, None, None, None, false);
    assert_eq!(
        rows(&parse::opencode(OPENCODE).unwrap()),
        [
            plain("made-up-provider-b/made-up-model-3"),
            plain("made-up-provider-a/made-up-model-1"),
            plain("made-up-provider-b/made-up-team/made-up-model-2"),
        ]
    );
    // `--model` takes this form. `thinking` doesn't say which efforts there are.
    assert_eq!(
        rows(&parse::pi(PI).unwrap()),
        [
            plain("made-up-provider-b/made-up-model-2"),
            plain("made-up-provider-a/made-up-model-3"),
            plain("made-up-provider-b/made-up-model-1"),
        ]
    );
    let labelled = |id, label| (id, Some(label), None, None, false);
    assert_eq!(
        rows(&parse::antigravity(ANTIGRAVITY).unwrap()),
        [
            labelled("made-up-model-2", "Made-up label Two"),
            labelled("made-up-model-1", "Made-up label One (made-up words)"),
        ]
    );
}

/// OpenCode ends its lines as the platform does, so that's CRLF on Windows.
#[test]
fn opencode_can_end_every_line_with_crlf() {
    let list = parse::opencode(&OPENCODE.replace('\n', "\r\n")).unwrap();
    assert_eq!(rows(&list), rows(&parse::opencode(OPENCODE).unwrap()));
    assert_eq!(ids(&parse::opencode("p/a\r\n")), ["p/a"]);
}

#[test]
fn only_what_the_agent_reports_is_filled_in() {
    for (fields, efforts) in [
        (json!({}), None),
        (
            json!({"supportsEffort": null, "supportedEffortLevels": null}),
            None,
        ),
        // It has efforts, but it doesn't say which.
        (json!({"supportsEffort": true}), None),
        (
            json!({"supportsEffort": true, "supportedEffortLevels": []}),
            None,
        ),
        (json!({"supportedEffortLevels": []}), Some(vec![])),
        (json!({"supportsEffort": false}), Some(vec![])),
        (json!({"supportedEffortLevels": ["low"]}), Some(vec!["low"])),
        // An effort must never be offered for a model that says it has none.
        (
            json!({"supportsEffort": false, "supportedEffortLevels": ["low"]}),
            Some(vec![]),
        ),
    ] {
        let mut model = fields.clone();
        model["value"] = json!("made-up");
        let list = claude(json!([model])).unwrap();
        assert_eq!(
            rows(&list),
            [("made-up", None, efforts, None, false)],
            "{fields}"
        );
    }
    let nulls = json!({
        "model": "made-up-2",
        "id": null,
        "displayName": null,
        "supportedReasoningEfforts": null,
        "defaultReasoningEffort": null,
        "isDefault": null,
    });
    let list = codex_models(json!([{"model": "made-up-1"}, nulls])).unwrap();
    assert_eq!(
        rows(&list),
        [
            ("made-up-1", None, None, None, false),
            ("made-up-2", None, None, None, false),
        ]
    );
    // An empty label isn't a label.
    let list = claude(json!([{"value": "made-up", "displayName": ""}])).unwrap();
    assert_eq!(rows(&list)[0].1, None);
}

#[test]
fn unknown_fields_are_ignored() {
    let mut response: Value = serde_json::from_str(CLAUDE).unwrap();
    let expected = ids(&parse::claude(&response))
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    response["future"] = json!([1]);
    let inner = &mut response["response"]["response"];
    inner["account"] = json!({"email": 5});
    inner["models"][0]["future"] = json!({"models": []});
    // Known, but not used, so their types don't matter.
    inner["models"][0]["resolvedModel"] = json!(5);
    inner["models"][0]["description"] = json!([]);
    assert_eq!(ids(&parse::claude(&response)), expected);

    let model = json!({"model": "made-up", "id": 5, "hidden": "?", "future": {"model": 1}});
    let page = json!({"data": [model], "nextCursor": null, "future": true});
    assert_eq!(ids(&codex(&[page])), ["made-up"]);
}

#[test]
fn duplicates_are_removed_in_order() {
    let model = |id: &str, label: &str| json!({"value": id, "displayName": label});
    let list = claude(json!([
        model("made-up-b", "First"),
        model("made-up-a", "Second"),
        model("made-up-b", "Third"),
        model("made-up-c", "Fourth"),
        model("made-up-a", "Fifth"),
    ]))
    .unwrap();
    let labels: Vec<_> = rows(&list).iter().map(|row| (row.0, row.1)).collect();
    assert_eq!(
        labels,
        [
            ("made-up-b", Some("First")),
            ("made-up-a", Some("Second")),
            ("made-up-c", Some("Fourth")),
        ]
    );

    // Across pages too.
    let page = |names: [&str; 2], next: Value| {
        let models = names.map(|name| json!({"model": name}));
        json!({"data": models, "nextCursor": next})
    };
    let pages = [
        page(["made-up-b", "made-up-a"], json!("1")),
        page(["made-up-a", "made-up-c"], json!("2")),
        page(["made-up-b", "made-up-c"], json!(null)),
    ];
    assert_eq!(ids(&codex(&pages)), ["made-up-b", "made-up-a", "made-up-c"]);

    assert_eq!(
        ids(&parse::opencode("b/x\na/x\nb/x\nb/X\n")),
        ["b/x", "a/x", "b/X"]
    );
    assert_eq!(
        ids(&parse::antigravity("b\tOne\na\tTwo\nb\tThree\n")),
        ["b", "a"]
    );
    let twice = format!("{PI}{}", PI.split_inclusive('\n').nth(1).unwrap());
    assert_eq!(ids(&parse::pi(&twice)), ids(&parse::pi(PI)));
}

#[test]
fn a_malformed_json_list_is_never_a_list() {
    let mut response: Value = serde_json::from_str(CLAUDE).unwrap();
    response["type"] = json!("system");
    assert_eq!(
        parse::claude(&response).err(),
        Some(ModelProbeError::Unreadable)
    );
    response["type"] = json!("control_response");
    for subtype in [json!("error"), json!(null), json!("future")] {
        response["response"]["subtype"] = subtype;
        assert_eq!(
            parse::claude(&response).err(),
            Some(ModelProbeError::Refused)
        );
    }
    for models in [json!(null), json!({}), json!("made-up"), json!(5)] {
        assert_eq!(claude(models).err(), Some(ModelProbeError::Unreadable));
    }
    assert_eq!(claude(json!([])).err(), Some(ModelProbeError::NoModels));
    assert_eq!(
        parse::claude(&json!({"type": "control_response", "response": {
            "subtype": "success", "response": {},
        }}))
        .err(),
        Some(ModelProbeError::Unreadable)
    );

    let bad_fields = |id: &str, label: &str| {
        let mut bad = vec![json!("made-up"), json!(null), json!([]), json!({})];
        let mut field = |name: &str, values: &[Value]| {
            for value in values {
                let mut model = json!({});
                model[id] = json!("made-up");
                model[name] = value.clone();
                bad.push(model);
            }
        };
        // A launch refuses all of these names.
        let names = [
            "",
            " ",
            "-made-up",
            "made\nup",
            "made\u{1b}[0mup",
            "made\u{7f}up",
        ];
        field(id, &[json!(null), json!(5.1), json!(["made-up"])]);
        field(id, &names.map(|name| json!(name)));
        field(
            label,
            &[json!(5), json!(["made-up"]), json!("made\u{1b}[0mup")],
        );
        bad
    };
    let mut bad = bad_fields("value", "displayName");
    for (name, value) in [
        ("supportsEffort", json!("true")),
        ("supportsEffort", json!(1)),
        ("supportedEffortLevels", json!("low")),
        ("supportedEffortLevels", json!({"low": true})),
        ("supportedEffortLevels", json!(["low", 5])),
        ("supportedEffortLevels", json!(["low", ""])),
        ("supportedEffortLevels", json!(["-low"])),
        ("supportedEffortLevels", json!(["lo\tw"])),
    ] {
        let mut model = json!({"value": "made-up"});
        model[name] = value;
        bad.push(model);
    }
    for model in bad {
        // One bad model is enough, wherever it is.
        for models in [
            json!([model, {"value": "made-up-good"}]),
            json!([{"value": "made-up-good"}, model]),
        ] {
            let result = claude(models).err();
            assert_eq!(result, Some(ModelProbeError::Unreadable), "{model}");
        }
    }

    let mut bad = bad_fields("model", "displayName");
    for (name, value) in [
        ("isDefault", json!(1)),
        ("defaultReasoningEffort", json!(1)),
        ("defaultReasoningEffort", json!("-low")),
        ("defaultReasoningEffort", json!("lo\u{1b}w")),
        (
            "supportedReasoningEfforts",
            json!({"reasoningEffort": "low"}),
        ),
        ("supportedReasoningEfforts", json!(["low"])),
        (
            "supportedReasoningEfforts",
            json!([{"reasoningEffort": "-low"}]),
        ),
        (
            "supportedReasoningEfforts",
            json!([{"reasoningEffort": "lo\nw"}]),
        ),
    ] {
        let mut model = json!({"model": "made-up"});
        model[name] = value;
        bad.push(model);
    }
    for model in bad {
        let result = codex_models(json!([{"model": "made-up-good"}, model]));
        assert_eq!(result.err(), Some(ModelProbeError::Unreadable), "{model}");
    }
    assert_eq!(
        codex_models(json!([])).err(),
        Some(ModelProbeError::NoModels)
    );
}

/// Broken in ways that fit no list command's format.
fn broken(sample: &str) -> Vec<String> {
    let without_newline = sample.strip_suffix('\n').unwrap();
    let (first, rest) = sample.split_once('\n').unwrap();
    vec![
        String::new(),
        "\n".into(),
        " \n".into(),
        "made-up\n".into(),
        // It could be part of a longer name.
        without_newline.into(),
        sample[..sample.len() - 3].into(),
        format!("{sample}\n"),
        format!("\n{sample}"),
        format!("{first}\n\n{rest}"),
        format!("{sample}made-up words\n"),
        // Startup files can print before the list.
        format!("Welcome back!\n{sample}"),
        format!("Found '/made-up/.nvmrc' with version <20>\n{sample}"),
        sample.replacen("made-up", "\u{1b}[1mmade-up", 1),
        sample.replacen("made-up", "made\0up", 1),
        sample.replacen("made-up", "made\u{85}up", 1),
        // Another agent's format.
        CLAUDE.into(),
        PI_NONE.replace("No models", "Some models"),
    ]
}

#[test]
fn a_malformed_text_list_is_never_a_list() {
    let samples: [(&str, Read, [&str; 2]); 3] = [
        (OPENCODE, parse::opencode, [PI, ANTIGRAVITY]),
        (PI, parse::pi, [OPENCODE, ANTIGRAVITY]),
        (ANTIGRAVITY, parse::antigravity, [PI, OPENCODE]),
    ];
    for (sample, read, others) in samples {
        assert!(read(sample).is_ok(), "{sample}");
        let others = others.map(str::to_owned);
        for text in broken(sample).into_iter().chain(others) {
            let result = read(&text).err();
            assert_eq!(result, Some(ModelProbeError::Unreadable), "{text:?}");
        }
    }
    // Their Windows output isn't known.
    for (sample, read) in [(PI, parse::pi as Read), (ANTIGRAVITY, parse::antigravity)] {
        let result = read(&sample.replace('\n', "\r\n")).err();
        assert_eq!(result, Some(ModelProbeError::Unreadable));
    }
    for text in [
        // Both kinds of line ending.
        "p/a\np/b\r\n",
        "p/a\r\np/b\n",
        "p/a\r\np/b\np/c\r\n",
        "p/a\r\r\n",
        "p/a\r\n\r\n",
        "\r\n",
        "p/a\r\np/b",
        "p/a\r",
        "/made-up\n",
        "made-up/\n",
        " /made-up\n",
        "made-up/ \n",
        "-made-up/made-up\n",
        "made up/made-up\n",
        "made-up/made up\n",
        "made-up/made-up \n",
        " made-up/made-up\n",
        "made-up/made\u{a0}up\n",
    ] {
        let result = parse::opencode(text).err();
        assert_eq!(result, Some(ModelProbeError::Unreadable), "{text:?}");
    }
    for text in [
        "\tMade-up\n",
        "made-up\t\n",
        " \tMade-up\n",
        "made-up\t \n",
        "-made-up\tMade-up\n",
        "made-up\tMade-up\tMade-up\n",
        "made-up\t\tMade-up\n",
        "made-up  Made-up\n",
    ] {
        let result = parse::antigravity(text).err();
        assert_eq!(result, Some(ModelProbeError::Unreadable), "{text:?}");
    }
}

/// A table as Pi prints it: each cell is padded to the widest in its column.
fn pi_table(rows: &[[&str; 6]]) -> String {
    let header = [
        "provider", "model", "context", "max-out", "thinking", "images",
    ];
    let rows: Vec<_> = std::iter::once(&header).chain(rows).collect();
    // JavaScript counts UTF-16 units.
    let len = |cell: &str| cell.encode_utf16().count();
    let width = |i: usize| rows.iter().map(|row| len(row[i])).max().unwrap();
    let line = |row: &&[&str; 6]| {
        let cells = row.iter().enumerate();
        let cells = cells.map(|(i, cell)| format!("{cell}{}", " ".repeat(width(i) - len(cell))));
        cells.collect::<Vec<_>>().join("  ") + "\n"
    };
    rows.iter().map(line).collect()
}

#[test]
fn a_pi_table_is_read_by_its_columns() {
    let row = |provider, model| [provider, model, "7", "7.7K", "yes", "no"];
    let table = pi_table(&[
        row("made-up", "made-up/with/slashes"),
        // Wider than the others in UTF-8, and as characters.
        row("made-up", "made-up-ü-模型-🌍"),
        row("made-up", "made up  with spaces"),
        ["p", "m", "0", "77.7M", "no", "yes"],
    ]);
    assert_eq!(
        ids(&parse::pi(&table)),
        [
            "made-up/made-up/with/slashes",
            "made-up/made-up-ü-模型-🌍",
            "made-up/made up  with spaces",
            "p/m",
        ]
    );

    let unreadable = |text: &str| {
        let result = parse::pi(text).err();
        assert_eq!(result, Some(ModelProbeError::Unreadable), "{text}");
    };
    for row in [
        ["", "made-up", "7", "7", "no", "no"],
        ["made-up", "", "7", "7", "no", "no"],
        ["-made-up", "made-up", "7", "7", "no", "no"],
        [" made-up", "made-up", "7", "7", "no", "no"],
        ["made-up", " made-up", "7", "7", "no", "no"],
        ["made-up", "made-up", "", "7", "no", "no"],
        ["made-up", "made-up", "7G", "7", "no", "no"],
        ["made-up", "made-up", "7", "7.", "no", "no"],
        ["made-up", "made-up", "7", ".7K", "no", "no"],
        ["made-up", "made-up", "7", "-7", "no", "no"],
        ["made-up", "made-up", "7", "7", "maybe", "no"],
        ["made-up", "made-up", "7", "7", "no", ""],
    ] {
        unreadable(&pi_table(&[["p", "m", "7", "7", "no", "no"], row]));
    }
    // Columns that moved, changed, were added or are missing.
    let table = pi_table(&[row("made-up", "made-up-long-name")]);
    let (header, rest) = table.split_once('\n').unwrap();
    unreadable(rest);
    unreadable(&format!("{header}\n{header}\n{rest}"));
    unreadable(&format!("{rest}{header}\n"));
    unreadable(&format!(" {header}\n{rest}"));
    unreadable(&format!("{header}\n {rest}"));
    unreadable(&table.replace("context", "Context"));
    unreadable(&table.replace("max-out", "maximum"));
    unreadable(&table.replace("provider  model", "model  provider"));
    unreadable(&table.replace("  images", "        "));
    unreadable(&table.replace("\n", "  extra\n"));
    let header_only = format!("{header}\n");
    unreadable(&header_only);
    // The rest of a row would fit in each of these.
    unreadable(&format!("{} extra\n", table.strip_suffix('\n').unwrap()));
    let in_gap = table.replace("made-up   made-up", "made-up xxmade-up");
    assert_ne!(in_gap, table);
    unreadable(&in_gap);
    let row = rest.strip_suffix('\n').unwrap();
    unreadable(&format!("{header}  extra\n{row}{}\n", " ".repeat(7)));
}

#[test]
fn pi_says_when_there_are_no_models() {
    let none = |text: &str| assert_eq!(parse::pi(text).err(), Some(ModelProbeError::NoModels));
    none(PI_NONE);
    none("No models available.\n");
    none(&format!("Welcome back!\n{PI_NONE}"));
    // The same words elsewhere aren't an answer.
    for text in ["Really, No models available.\n", "No models\n"] {
        assert_eq!(parse::pi(text).err(), Some(ModelProbeError::Unreadable));
    }
}

#[test]
fn every_agent_stops_after_1000_models() {
    let name = |i: usize| format!("made-up-{i}");
    let models = |key: &str, count: usize| -> Value {
        // A repeated model isn't another one.
        let names = (0..count).map(name).chain([name(0)]);
        names.map(|name| json!({key: name})).collect()
    };
    let text = |count: usize, end: &str| -> String {
        let names = (0..count).map(name).chain([name(0)]);
        names.map(|name| format!("{name}{end}\n")).collect()
    };
    let pi = |count: usize| {
        let names: Vec<String> = (0..count).map(name).chain([name(0)]).collect();
        let rows: Vec<[&str; 6]> = names
            .iter()
            .map(|name| ["p", name, "7", "7", "no", "no"])
            .collect();
        parse::pi(&pi_table(&rows))
    };
    let list = |count: usize| {
        [
            claude(models("value", count)),
            codex_models(models("model", count)),
            parse::opencode(&text(count, "/x")),
            pi(count),
            parse::antigravity(&text(count, "\tMade-up")),
        ]
    };
    for (i, result) in list(1000).iter().enumerate() {
        assert_eq!(ids(result).len(), 1000, "{i}");
    }
    for (i, result) in list(1001).into_iter().enumerate() {
        assert_eq!(result.err(), Some(ModelProbeError::TooManyModels), "{i}");
    }
}

/// Runs a lookup whose pages have these next cursors. Returns how many were asked for.
fn page_through(next: impl Fn(usize) -> Option<String>) -> (Listed, usize) {
    let mut asked = 0;
    let mut expected = None;
    let result = codex_list(|cursor| {
        assert_eq!(cursor, expected.as_deref(), "the last page's cursor");
        expected = next(asked);
        let model = json!({"model": format!("made-up-{asked}")});
        let page = json!({"data": [model], "nextCursor": expected});
        asked += 1;
        Ok(ModelPage::read(&page).unwrap())
    });
    (result, asked)
}

#[test]
fn paging_stops_at_a_loop_or_after_20_pages() {
    let name = |i: usize| Some(format!("made-up-cursor-{i}"));
    let (result, asked) = page_through(|i| name(i).filter(|_| i < 19));
    assert_eq!((ids(&result).len(), asked), (20, 20));

    let (result, asked) = page_through(name);
    assert_eq!(result.err(), Some(ModelProbeError::TooManyPages));
    assert_eq!(asked, 20);

    // The same cursor again, a loop that skips the first page, and a long one.
    for (next, expected) in [
        ((|_| 1) as fn(usize) -> usize, 2),
        (|i| if i < 2 { i } else { 1 }, 3),
        (|i| i % 18, 19),
    ] {
        let (result, asked) = page_through(|i| name(next(i)));
        assert_eq!(result.err(), Some(ModelProbeError::RepeatedCursor));
        assert_eq!(asked, expected);
    }

    // Empty pages count too, and an error ends the lookup.
    let mut asked = 0;
    let result = codex_list(|_| {
        asked += 1;
        let page = json!({"data": [], "nextCursor": asked.to_string()});
        Ok(ModelPage::read(&page).unwrap())
    });
    assert_eq!(result.err(), Some(ModelProbeError::TooManyPages));
    assert_eq!(asked, 20);
    let mut asked = 0;
    let result = codex_list(|_| {
        asked += 1;
        Err(ModelProbeError::Refused)
    });
    assert_eq!((result.err(), asked), (Some(ModelProbeError::Refused), 1));
}

#[test]
fn names_never_appear_in_debug_output() {
    let model = ModelInfo {
        id: "made-up-id".into(),
        label: Some("Made-up label".into()),
        efforts: Some(vec!["made-up-effort".into()]),
        default_effort: Some("made-up-default".into()),
        is_default: true,
    };
    let list = ModelList {
        source: ModelSource::Cli,
        models: vec![model.clone(), model.clone()],
    };
    for text in [
        format!("{model:?}"),
        format!("{list:?}"),
        format!("{list:#?}"),
    ] {
        assert!(!text.to_lowercase().contains("made-up"), "{text}");
    }
    // Nor how many there are, which can show an account's plan.
    let empty = ModelList {
        source: ModelSource::Cli,
        models: Vec::new(),
    };
    assert_eq!(format!("{list:?}"), format!("{empty:?}"));
    assert!(format!("{list:?}").contains("Cli"));
}

/// The list commands, run as stub scripts by `/bin/sh`, which has no startup files.
#[cfg(unix)]
mod commands {
    use std::ffi::OsString;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::agent::{AgentProfile, Dialog, ProfileRegistry};
    use crate::env::EnvPolicy;
    use crate::program::ResolvedProgram;

    /// Starting a process can take a long time on a busy computer.
    const WAIT: Duration = Duration::from_secs(60);

    /// Linux's usual `/tmp` isn't safe. `tests/common/models.rs` has the same text.
    const NO_SAFE_FOLDER: &str = "model lookup tests need a temp folder that other users \
                                  can't change: set TMPDIR to one (see CONTRIBUTING.md)";

    const AGENTS: [(&str, &str, &[&str]); 3] = [
        ("opencode", OPENCODE, &["models", "--standalone"]),
        ("pi", PI, &["--list-models", "--no-extensions"]),
        ("antigravity", ANTIGRAVITY, &["models"]),
    ];

    struct Stub {
        dir: tempfile::TempDir,
        target: ProbeTarget,
        options: ModelProbeOptions,
    }

    impl Stub {
        /// `body` can use `$STUB`, which is a folder for its files.
        fn new(body: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let program = dir.path().join("agent with spaces");
            write_exec(&program, body);
            let mut env = EnvPolicy {
                inherit: false,
                ..EnvPolicy::default()
            };
            env.set("STUB", dir.path()).set("HOME", dir.path());
            let found = ResolvedProgram {
                program,
                path: "/usr/bin:/bin".into(),
            };
            let options = ModelProbeOptions {
                timeout: WAIT,
                shell: Some("/bin/sh".into()),
            };
            Self {
                target: ProbeTarget::new(Ok(found), env),
                options,
                dir,
            }
        }

        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        fn read(&self, name: &str) -> String {
            std::fs::read_to_string(self.path(name)).unwrap_or_default()
        }

        /// Needs a safe temp folder.
        fn run(&self, id: &str) -> Listed {
            let result = self.run_anywhere(id);
            let unavailable = Some(&ModelProbeError::FolderUnavailable);
            assert_ne!(result.as_ref().err(), unavailable, "{NO_SAFE_FOLDER}");
            result
        }

        /// For the test that sets the temp folder itself.
        fn run_anywhere(&self, id: &str) -> Listed {
            let profile = ProfileRegistry::builtin().get(id).expect(id);
            probe_models(&*profile, &self.target, &self.options)
        }
    }

    #[test]
    fn each_command_uses_only_the_proven_options_in_a_private_empty_folder() {
        for (id, sample, args) in AGENTS {
            let stub = Stub::new(
                "printf '%s\\n' \"$@\" > \"$STUB/args\"\n\
                 pwd -P > \"$STUB/cwd\"\n\
                 /bin/ls -a > \"$STUB/entries\"\n\
                 /bin/ls -ld . > \"$STUB/permissions\"\n\
                 /usr/bin/env > \"$STUB/env\"\n\
                 : > left-behind\n\
                 echo 'made-up/note\tnote' >&2\n\
                 cat \"$STUB/output\"",
            );
            std::fs::write(stub.path("output"), sample).unwrap();
            assert!(!ids(&stub.run(id)).is_empty(), "{id}");
            let asked = stub.read("args");
            assert_eq!(asked.lines().collect::<Vec<_>>(), args, "{id}");
            assert_eq!(stub.read("entries"), ".\n..\n", "{id}");
            assert!(stub.read("permissions").starts_with("drwx------"), "{id}");
            let cwd = stub.read("cwd");
            let cwd = Path::new(cwd.trim_end());
            assert!(cwd.is_absolute(), "{id}");
            assert!(!cwd.exists(), "{id}: the private folder is left");
            let env = stub.read("env");
            assert!(env.contains("PATH=/usr/bin:/bin\n"), "{id}: {env}");
            let updates = env.contains("AGY_CLI_DISABLE_AUTO_UPDATE=true\n");
            assert_eq!(updates, id == "antigravity", "{id}: {env}");
            let project = env.contains("OPENCODE_CONFIG_PROJECT_DISABLE=1\n");
            assert_eq!(project, id == "opencode", "{id}: {env}");
        }
    }

    const CHILD: &str = "AGENT_LINK_TEST_MODELS_CHILD";

    /// Runs the test `name` again in its own process, with these variables and with input
    /// that stays open. An empty value removes one. Returns whether this is that process.
    fn in_own_process(name: &str, vars: &[(&str, &Path)]) -> bool {
        if std::env::var_os(CHILD).is_some() {
            return true;
        }
        let module = module_path!().split_once("::").unwrap().1;
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        for (name, value) in vars {
            match value.as_os_str().is_empty() {
                true => command.env_remove(name),
                false => command.env(name, value),
            };
        }
        let mut child = command
            .args(["--exact", &format!("{module}::{name}"), "--nocapture"])
            .env(CHILD, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let open = child.stdin.take();
        let output = child.wait_with_output().unwrap();
        drop(open);
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{text}");
        assert!(text.contains("1 passed"), "{text}");
        false
    }

    fn set_mode(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn user() -> u32 {
        // SAFETY: only reads this process's own user ID.
        unsafe { libc::geteuid() }
    }

    fn find(bases: &[&Path]) -> Option<PathBuf> {
        find_base(bases.iter().map(|base| base.to_path_buf()), user())
    }

    /// With any umask, only this user can change it.
    fn private_dir(path: &Path) {
        std::fs::create_dir(path).unwrap();
        set_mode(path, 0o700);
    }

    /// A temp folder that lookups can use, with any umask.
    fn safe_tempdir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        set_mode(dir.path(), 0o700);
        assert!(find(&[dir.path()]).is_some(), "{NO_SAFE_FOLDER}");
        dir
    }

    /// Agents look for settings in the folders above theirs, and can run code from them. So
    /// nobody else can be able to add any.
    #[test]
    fn a_folder_is_never_used_if_others_can_change_one_above_it() {
        let dir = safe_tempdir();
        let top = dir.path().canonicalize().unwrap();
        let middle = top.join("middle");
        let base = middle.join("base");
        private_dir(&middle);
        private_dir(&base);
        assert_eq!(find(&[&base]), Some(base.clone()));

        // Everyone, only the group, and everyone with a sticky bit, as for `/tmp`.
        for changed in [&base, &middle, &top] {
            for mode in [0o707, 0o777, 0o770, 0o702, 0o720, 0o1777] {
                set_mode(changed, mode);
                assert_eq!(find(&[&base]), None, "{mode:o} {}", changed.display());
            }
            // Others can look, but not change anything.
            for mode in [0o755, 0o700, 0o2755] {
                set_mode(changed, mode);
                let found = find(&[&base]);
                assert_eq!(found, Some(base.clone()), "{mode:o} {}", changed.display());
            }
        }

        // Nor if they own one, because then they can change its permissions.
        let other = |base: &Path| find_base([base.to_path_buf()].into_iter(), user() + 1);
        if user() != 0 {
            assert_eq!(other(&base), None);
        }
        // Root owns this one, and everything above it.
        assert_eq!(other(Path::new("/usr")), Some("/usr".into()));

        // The next one is tried, and a missing one, a file and a relative path are skipped.
        let good = top.join("good");
        private_dir(&good);
        std::fs::write(top.join("file"), "").unwrap();
        set_mode(&middle, 0o777);
        let skipped: [&Path; 5] = [
            &base,
            &top.join("missing"),
            &top.join("file"),
            Path::new("."),
            Path::new(""),
        ];
        assert_eq!(find(&skipped), None);
        let mut all = skipped.to_vec();
        all.push(&good);
        assert_eq!(find(&all), Some(good.clone()));
        assert_eq!(find(&[&good, &base]), Some(good.clone()));

        // Even if a relative path leads to a good one.
        let here = std::env::current_dir().unwrap();
        let to_root: PathBuf = here.ancestors().skip(1).map(|_| "..").collect();
        let relative = to_root.join(good.strip_prefix("/").unwrap());
        assert_eq!(relative.canonicalize().unwrap(), good);
        assert_eq!(find(&[&relative]), None);

        // What counts is where a symlink leads, and the result has none.
        let [to_good, to_base] = ["to-good", "to-base"].map(|name| top.join(name));
        std::os::unix::fs::symlink(&good, &to_good).unwrap();
        std::os::unix::fs::symlink(&base, &to_base).unwrap();
        assert_eq!(find(&[&to_good]), Some(good));
        assert_eq!(find(&[&to_base]), None);
        set_mode(&middle, 0o755);
    }

    /// The temp folder, then `XDG_RUNTIME_DIR`. If neither will do, nothing starts.
    #[test]
    fn lookups_use_only_a_folder_that_others_cannot_change() {
        const NAME: &str = "lookups_use_only_a_folder_that_others_cannot_change";
        const EXPECTED: &str = "AGENT_LINK_TEST_MODELS_BASE";
        if std::env::var_os(CHILD).is_none() {
            let dir = safe_tempdir();
            let dir = dir.path().canonicalize().unwrap();
            let [temp, runtime, shared] = ["temp", "runtime", "shared"].map(|name| {
                let path = dir.join(name);
                private_dir(&path);
                path
            });
            set_mode(&shared, 0o1777);
            let none = Path::new("");
            for (tmp, xdg, expected) in [
                (&*temp, &*runtime, &*temp),
                (&shared, &runtime, &runtime),
                (&shared, &shared, none),
                (&shared, none, none),
            ] {
                let vars = [
                    ("TMPDIR", tmp),
                    ("XDG_RUNTIME_DIR", xdg),
                    (EXPECTED, expected),
                ];
                assert!(!in_own_process(NAME, &vars));
            }
            return;
        }
        let expected = std::env::var_os(EXPECTED).map(PathBuf::from);
        for id in LOOKUPS {
            let mut stub = Stub::new("pwd -P > \"$STUB/cwd\"");
            let Some(expected) = &expected else {
                let started = watch(&mut stub);
                let result = stub.run_anywhere(id).err();
                assert_eq!(result, Some(ModelProbeError::FolderUnavailable), "{id}");
                assert!(!started.exists(), "{id}");
                continue;
            };
            let result = stub.run_anywhere(id);
            assert!(result.is_err(), "{id}: the stub prints no list");
            let cwd = stub.read("cwd");
            let cwd = Path::new(cwd.trim_end());
            assert_eq!(cwd.parent(), Some(&**expected), "{id}");
        }
    }

    /// A CLI that reads its input gets none, and doesn't wait for the host's.
    #[test]
    fn list_commands_get_no_input() {
        if !in_own_process("list_commands_get_no_input", &[]) {
            return;
        }
        for (id, sample, _) in AGENTS {
            let mut stub = Stub::new("/bin/cat\ncat \"$STUB/output\"");
            std::fs::write(stub.path("output"), sample).unwrap();
            stub.options.timeout = Duration::from_secs(20);
            assert!(!ids(&stub.run(id)).is_empty(), "{id}");
        }
    }

    /// It's 1 MiB for stdout. Nothing reads stderr, so there's no limit on what it prints.
    #[test]
    fn lists_can_be_long_up_to_the_limit() {
        let label = "x".repeat(2000);
        let list = |rows: usize| -> String {
            let row = |i| format!("made-up-{i}\t{label}\n");
            (0..rows).map(row).collect()
        };
        let stub = Stub::new(
            "yes 'made-up/note' | head -c 2000000 >&2\n\
             cat \"$STUB/output\"",
        );
        for rows in [10, 500] {
            let text = list(rows);
            assert!(text.len() > 8 * 1024 && text.len() < 1 << 20);
            std::fs::write(stub.path("output"), text).unwrap();
            assert_eq!(ids(&stub.run("antigravity")).len(), rows);
        }
        // Exactly 1 MiB, and one byte more.
        let mut text = list(500);
        let rest = (1 << 20) - text.len() - "made-up\t\n".len();
        text.push_str(&format!("made-up\t{}\n", "x".repeat(rest)));
        std::fs::write(stub.path("output"), &text).unwrap();
        assert_eq!(ids(&stub.run("antigravity")).len(), 501);
        text.insert(text.len() - 1, 'x');
        std::fs::write(stub.path("output"), &text).unwrap();
        let result = stub.run("antigravity").err();
        assert_eq!(result, Some(ModelProbeError::OutputTooLarge));
    }

    #[test]
    fn a_command_that_fails_is_never_a_list() {
        for (id, sample, _) in AGENTS {
            let stub = Stub::new("cat \"$STUB/output\"\n. \"$STUB/end\"");
            // Only OpenCode prints nothing if it has no models.
            let silent = match id {
                "opencode" => ModelProbeError::NoModels,
                _ => ModelProbeError::Unreadable,
            };
            for (text, end, expected) in [
                (sample, "exit 1", ModelProbeError::Failed),
                (sample, "kill -9 $$", ModelProbeError::Failed),
                (sample, "printf '\\377\\n'", ModelProbeError::Unreadable),
                // These two fit OpenCode's and Antigravity's formats, except for one byte.
                ("", "printf 'made-up/\\377\\n'", ModelProbeError::Unreadable),
                (
                    "",
                    "printf 'made-up\\tMade-up \\377\\n'",
                    ModelProbeError::Unreadable,
                ),
                (sample, "echo", ModelProbeError::Unreadable),
                ("", "echo", ModelProbeError::Unreadable),
                ("", "exit 1", ModelProbeError::Failed),
                ("", "", silent),
                ("", "echo made-up/a >&2", silent),
            ] {
                std::fs::write(stub.path("output"), text).unwrap();
                std::fs::write(stub.path("end"), end).unwrap();
                assert_eq!(stub.run(id).err(), Some(expected), "{id}: {end}");
            }
        }
        let stub = Stub::new("cat \"$STUB/output\"");
        std::fs::write(stub.path("output"), PI_NONE).unwrap();
        let result = stub.run("pi").err();
        assert_eq!(result, Some(ModelProbeError::NoModels));
    }

    /// Each is one of this test's own scripts, or a process that one started.
    fn wait_until_gone(pids: &str) {
        for pid in pids.split_whitespace() {
            let pid: libc::pid_t = pid.parse().unwrap();
            let deadline = Instant::now() + WAIT;
            // SAFETY: signal 0 only checks that the process exists.
            while unsafe { libc::kill(pid, 0) } == 0 {
                assert!(Instant::now() < deadline, "{pid} is still running");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    #[test]
    fn one_deadline_stops_the_command_and_everything_it_started() {
        let mut stub = Stub::new(
            "pwd -P > \"$STUB/cwd\"\n\
             cat \"$STUB/output\"\n\
             /bin/sleep 300 &\n\
             echo \"$$ $!\" > \"$STUB/pids\"\n\
             wait",
        );
        std::fs::write(stub.path("output"), OPENCODE).unwrap();
        // A busy computer may need the longer ones.
        for seconds in [1, 5, 30] {
            stub.options.timeout = Duration::from_secs(seconds);
            let begun = Instant::now();
            let result = stub.run("opencode").err();
            assert_eq!(result, Some(ModelProbeError::TimedOut));
            assert!(begun.elapsed() >= stub.options.timeout);
            assert!(begun.elapsed() < stub.options.timeout + WAIT);
            if stub.read("pids").ends_with('\n') {
                break;
            }
        }
        let pids = stub.read("pids");
        assert_eq!(pids.split_whitespace().count(), 2, "{pids}");
        wait_until_gone(&pids);
        assert!(!Path::new(stub.read("cwd").trim_end()).exists());
    }

    /// Without this, a user whose startup file leaves a process running could never look
    /// up models. The same goes for status checks.
    #[test]
    fn a_process_left_running_does_not_block_a_lookup() {
        let stub = Stub::new(
            "cat \"$STUB/output\"\n\
             /bin/sleep 300 &\n\
             echo $! > \"$STUB/pid\"",
        );
        std::fs::write(stub.path("output"), OPENCODE).unwrap();
        let begun = Instant::now();
        assert_eq!(ids(&stub.run("opencode")).len(), 3);
        assert!(begun.elapsed() < WAIT / 2, "{:?}", begun.elapsed());
        wait_until_gone(&stub.read("pid"));
        // If nothing was printed, the rows could be what's missing.
        std::fs::write(stub.path("output"), "").unwrap();
        let result = stub.run("opencode").err();
        assert_eq!(result, Some(ModelProbeError::Unreadable));
        wait_until_gone(&stub.read("pid"));
        // But a row that could have been cut off is still an error.
        std::fs::write(stub.path("output"), OPENCODE.trim_end()).unwrap();
        let result = stub.run("opencode").err();
        assert_eq!(result, Some(ModelProbeError::Unreadable));
        wait_until_gone(&stub.read("pid"));
    }

    const LOOKUPS: [&str; 5] = ["claude", "codex", "opencode", "pi", "antigravity"];

    fn write_exec(path: &Path, body: &str) {
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        let executable = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(path, executable).unwrap();
    }

    /// Uses a shell that only shows that it was started. Returns the file it creates.
    fn watch(stub: &mut Stub) -> PathBuf {
        let shell = stub.path("sh");
        write_exec(&shell, ": > \"${0%/*}/started\"");
        stub.options.shell = Some(shell.to_str().unwrap().into());
        stub.path("started")
    }

    #[test]
    fn a_failed_program_lookup_is_an_error_and_starts_nothing() {
        for (error, expected) in [
            (ProgramError::NotFound, ModelProbeError::ProgramMissing),
            (ProgramError::NoPath, ModelProbeError::ProgramLookupFailed),
            (
                ProgramError::TildeInPath,
                ModelProbeError::ProgramLookupFailed,
            ),
        ] {
            let mut stub = Stub::new("");
            let started = watch(&mut stub);
            stub.target.program = Err(error.clone());
            for id in LOOKUPS {
                assert_eq!(stub.run(id).err(), Some(expected), "{id}: {error}");
            }
            assert!(!started.exists(), "{error}");
        }
    }

    #[test]
    fn a_name_that_cannot_be_used_is_a_settings_error_and_starts_nothing() {
        let setups: [fn(&mut ProbeTarget); 4] = [
            |target| {
                target.env.set("UID", "1");
            },
            |target| {
                target.env.set("NOT-A-NAME", "1");
            },
            |target| {
                target.env.remove("PPID");
            },
            |target| target.without_inherited.push(OsString::from("PATH")),
        ];
        for setup in setups {
            for id in LOOKUPS {
                let mut stub = Stub::new("");
                let started = watch(&mut stub);
                setup(&mut stub.target);
                let result = stub.run(id).err();
                assert_eq!(result, Some(ModelProbeError::InvalidEnvironment), "{id}");
                assert!(!started.exists(), "{id}");
            }
        }
    }

    #[test]
    fn a_program_that_cannot_be_used_or_started_is_never_a_list() {
        use std::os::unix::ffi::OsStringExt;

        for id in LOOKUPS {
            let mut stub = Stub::new("");
            let started = watch(&mut stub);
            let invalid = [
                PathBuf::from("agent"),
                PathBuf::from("/made-up/line\nbreak"),
                PathBuf::from(OsString::from_vec(b"/made-up/\xff".to_vec())),
            ];
            for program in invalid {
                stub.target.program.as_mut().unwrap().program = program.clone();
                let result = stub.run(id).err();
                let expected = Some(ModelProbeError::InvalidCommand);
                assert_eq!(result, expected, "{id}: {program:?}");
            }
            assert!(!started.exists(), "{id}");

            let mut stub = Stub::new("");
            stub.options.shell = Some("/made-up/missing/sh".into());
            let result = stub.run(id).err();
            assert_eq!(result, Some(ModelProbeError::StartFailed), "{id}");

            // The shell starts, so this looks like any other failed command.
            let mut stub = Stub::new("");
            stub.target.program.as_mut().unwrap().program = stub.path("missing");
            assert_eq!(stub.run(id).err(), Some(ModelProbeError::Failed), "{id}");
        }
    }

    #[test]
    fn no_time_left_is_a_timeout() {
        for id in LOOKUPS {
            let mut stub = Stub::new("");
            stub.options.timeout = Duration::ZERO;
            // Trying to start this shell would give another error.
            stub.options.shell = Some("/made-up/missing/sh".into());
            assert_eq!(stub.run(id).err(), Some(ModelProbeError::TimedOut), "{id}");
        }
    }

    struct Custom(fn() -> &'static str);
    impl AgentProfile for Custom {
        fn id(&self) -> &str {
            (self.0)()
        }
        fn dialog(&self, _: &str) -> Option<Dialog> {
            None
        }
        fn input_ready(&self, _: &str) -> bool {
            false
        }
    }

    /// Even if the program wasn't found, because it isn't needed.
    #[test]
    fn an_agent_without_a_lookup_gets_a_marked_fallback_and_starts_nothing() {
        let cursor = ProfileRegistry::builtin().get("cursor").unwrap();
        let custom = Custom(|| "made-up");
        let profiles: [&dyn AgentProfile; 2] = [&*cursor, &custom];
        for profile in profiles {
            let mut stub = Stub::new("");
            let started = watch(&mut stub);
            let found = std::mem::replace(&mut stub.target.program, Err(ProgramError::NotFound));
            for program in [found, Err(ProgramError::NotFound)] {
                stub.target.program = program;
                let list = probe_models(profile, &stub.target, &stub.options).unwrap();
                assert_eq!(list.source, ModelSource::Fallback);
                assert!(list.models.is_empty());
            }
            assert!(!started.exists());
        }
    }

    #[test]
    fn a_panicking_profile_is_reported() {
        let mut stub = Stub::new("");
        let started = watch(&mut stub);
        let custom = Custom(|| panic!("made-up"));
        let result = probe_models(&custom, &stub.target, &stub.options);
        assert_eq!(result.err(), Some(ModelProbeError::ProfilePanicked));
        assert!(!started.exists());
    }

    #[test]
    fn the_default_deadline_is_30_seconds() {
        let options = ModelProbeOptions::default();
        assert_eq!(options.timeout, Duration::from_secs(30));
        assert_eq!(options.shell, None);
    }
}
