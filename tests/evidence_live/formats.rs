//! The known format of each model lookup. A check only answers whether the output fits. It
//! keeps, prints and saves nothing from a list, because even its size, order or flags can
//! show an account's models, providers or plan.

use serde_json::Value;

use super::output::{Check, Label, Stop, say, yes};

/// What a JSON value must be.
enum Shape {
    Fixed(&'static str),
    /// Text that can't be empty.
    Name,
    Text,
    Flag,
    List(&'static Shape),
    /// Known fields. Others can be there too, and are never read.
    Fields(&'static [(&'static str, Need, Shape)]),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Need {
    Required,
    /// Can be missing or `null`.
    Optional,
}
use Need::{Optional, Required};

impl Shape {
    fn fits(&self, value: &Value) -> bool {
        match (self, value) {
            (Self::Fixed(text), Value::String(s)) => s == text,
            (Self::Name, Value::String(s)) => !s.is_empty(),
            (Self::Text, Value::String(_)) | (Self::Flag, Value::Bool(_)) => true,
            (Self::List(item), Value::Array(items)) => items.iter().all(|i| item.fits(i)),
            (Self::Fields(fields), Value::Object(map)) => {
                fields.iter().all(|(key, need, shape)| match map.get(*key) {
                    None | Some(Value::Null) => *need == Optional,
                    Some(value) => shape.fits(value),
                })
            }
            _ => false,
        }
    }
}

const CLAUDE_MODEL: Shape = Shape::Fields(&[
    ("value", Required, Shape::Name),
    ("resolvedModel", Optional, Shape::Text),
    ("displayName", Optional, Shape::Text),
    ("description", Optional, Shape::Text),
    ("supportsEffort", Optional, Shape::Flag),
    ("supportedEffortLevels", Optional, Shape::List(&Shape::Name)),
]);

const CLAUDE_RESPONSE: Shape = Shape::Fields(&[
    ("type", Required, Shape::Fixed("control_response")),
    (
        "response",
        Required,
        Shape::Fields(&[
            ("subtype", Required, Shape::Fixed("success")),
            (
                "response",
                Required,
                Shape::Fields(&[("models", Required, Shape::List(&CLAUDE_MODEL))]),
            ),
        ]),
    ),
]);

const CODEX_MODEL: Shape = Shape::Fields(&[
    ("id", Optional, Shape::Name),
    ("model", Required, Shape::Name),
    ("displayName", Optional, Shape::Text),
    ("description", Optional, Shape::Text),
    ("hidden", Optional, Shape::Flag),
    (
        "supportedReasoningEfforts",
        Optional,
        Shape::List(&Shape::Fields(&[
            ("reasoningEffort", Required, Shape::Name),
            ("description", Optional, Shape::Text),
        ])),
    ),
    ("defaultReasoningEffort", Optional, Shape::Name),
    ("isDefault", Optional, Shape::Flag),
]);

const CODEX_PAGE: Shape = Shape::Fields(&[
    ("data", Required, Shape::List(&CODEX_MODEL)),
    ("nextCursor", Optional, Shape::Name),
]);

/// Claude's whole response to `initialize`, with at least one model.
pub(super) fn claude_response_fits(response: &Value) -> bool {
    let models = response.pointer("/response/response/models");
    CLAUDE_RESPONSE.fits(response) && models != Some(&Value::Array(Vec::new()))
}

/// The `result` of each `model/list` page, with at least one model. Only the last page's
/// cursor is `null`.
pub(super) fn codex_pages_fit(pages: &[Value]) -> bool {
    let Some((last, others)) = pages.split_last() else {
        return false;
    };
    let empty = |page: &Value| page["data"].as_array().is_none_or(Vec::is_empty);
    pages.iter().all(|page| CODEX_PAGE.fits(page))
        && last.get("nextCursor") == Some(&Value::Null)
        && others.iter().all(|page| page["nextCursor"].is_string())
        && !pages.iter().all(empty)
}

/// How a list command separates its cells. Every line ends with a newline.
#[derive(Clone, Copy)]
pub(super) enum Table {
    /// `provider/model`. A model name can contain more slashes. No header is expected.
    Slash,
    /// `model<TAB>label`, with one tab and no header.
    Tab,
    /// A header row, then columns padded to their widest cell and joined by two spaces.
    /// The last column is padded too.
    Padded,
}

const PADDED_HEADER: [&str; 6] = [
    "provider", "model", "context", "max-out", "thinking", "images",
];

impl Table {
    /// Whether the whole of `text` is in this format and lists at least one model.
    pub(super) fn fits(self, text: &str) -> bool {
        let tabs = matches!(self, Self::Tab);
        let plain = |c: char| !c.is_control() || c == '\n' || tabs && c == '\t';
        // Escape codes and carriage returns aren't part of any known format.
        let Some(text) = text.strip_suffix('\n').filter(|t| t.chars().all(plain)) else {
            return false;
        };
        let pair = |row: &str, separator| {
            let cells = row.split_once(separator);
            cells.is_some_and(|(a, b): (&str, &str)| !a.trim().is_empty() && !b.trim().is_empty())
        };
        let rows: Vec<&str> = text.split('\n').collect();
        match self {
            Self::Slash => rows.iter().all(|row| pair(row, '/')),
            Self::Tab => rows
                .iter()
                .all(|row| pair(row, '\t') && row.matches('\t').count() == 1),
            Self::Padded => padded_fits(&rows),
        }
    }
}

/// The cells of each row, split where the header's words start.
fn padded_cells<'a>(rows: &[&'a str]) -> Option<Vec<Vec<&'a str>>> {
    let header = rows.first()?;
    let starts = PADDED_HEADER.iter().map(|word| header.find(word));
    let starts: Vec<usize> = starts.collect::<Option<_>>()?;
    let cut = |row: &'a str, i: usize| {
        let end = starts.get(i + 1).copied().unwrap_or(row.len());
        // Also `None` if the row is too short or the split is inside a character.
        Some(row.get(starts[i]..end)?.trim_end())
    };
    rows.iter()
        .map(|row| (0..starts.len()).map(|i| cut(row, i)).collect())
        .collect()
}

/// Whether padding the cells again gives exactly the same rows, with the known header and
/// the right kind of value in each column.
fn padded_fits(rows: &[&str]) -> bool {
    let Some(cells) = padded_cells(rows) else {
        return false;
    };
    let width = |i: usize| cells.iter().map(|row| row[i].chars().count()).max();
    let rebuilt = |row: &[&str]| {
        let padded = row.iter().enumerate().map(|(i, cell)| {
            let width = width(i).unwrap_or(0);
            format!("{cell:width$}")
        });
        padded.collect::<Vec<_>>().join("  ")
    };
    let model = |row: &Vec<&str>| {
        let named = !row[0].is_empty() && !row[1].is_empty();
        named && row[2..4].iter().all(|c| size(c)) && row[4..].iter().all(|c| yes_or_no(c))
    };
    cells[0] == PADDED_HEADER
        && cells.len() > 1
        && cells[1..].iter().all(model)
        && cells.iter().zip(rows).all(|(c, row)| rebuilt(c) == *row)
}

fn yes_or_no(cell: &str) -> bool {
    cell == "yes" || cell == "no"
}

/// Whether `cell` is a number, with or without a decimal part, and then maybe `K` or `M`.
fn size(cell: &str) -> bool {
    let number = cell.strip_suffix(['K', 'M']).unwrap_or(cell);
    let (whole, part) = number.split_once('.').unwrap_or((number, "0"));
    [whole, part]
        .iter()
        .all(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

/// Prints only whether a lookup's whole output fits its format, and stops if it doesn't.
pub(super) fn report_format(fits: bool) -> Check<()> {
    say("known-format", yes(fits));
    if fits {
        Ok(())
    } else {
        Err(Stop(Label::OutputUnreadable))
    }
}
