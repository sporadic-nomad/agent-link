//! Reads each agent's list. Codex's pages are read by its adapter.
//!
//! The formats are in `tests/fixtures/model-lookup/README.md`. **Output that doesn't fit
//! its format is an error, and is never skipped.** A login shell's startup files print
//! before a list command does, and that text can hold account details.

use serde_json::Value;

use super::{ModelInfo, ModelList, ModelProbeError, Models, Result};
use crate::codex::optional;

/// Reads Claude's whole response to `initialize`. Other fields, such as the account's, are
/// never read.
pub(super) fn claude(response: &Value) -> Result<ModelList> {
    if response["type"] != "control_response" {
        return Err(ModelProbeError::Unreadable);
    }
    let answer = &response["response"];
    if answer["subtype"] != "success" {
        return Err(ModelProbeError::Refused);
    }
    let models = answer["response"]["models"].as_array();
    read_all(
        models.ok_or(ModelProbeError::Unreadable)?.iter(),
        claude_model,
    )
}

fn claude_model(model: &Value) -> Option<ModelInfo> {
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let levels = |value: &Value| value.as_array()?.iter().map(text).collect();
    let levels: Option<Vec<String>> = optional(model, "supportedEffortLevels", levels)?;
    let efforts = match optional(model, "supportsEffort", Value::as_bool)? {
        Some(false) => Some(Vec::new()),
        // It has some, so an empty list doesn't say which.
        Some(true) => levels.filter(|levels| !levels.is_empty()),
        None => levels,
    };
    Some(ModelInfo {
        label: optional(model, "displayName", text)?,
        efforts,
        ..ModelInfo::new(model.get("value")?.as_str()?)
    })
}

/// Each line is `provider/model`. A model's name can contain more slashes. Neither can
/// contain spaces, because most startup text does. **So one ID with a space makes the
/// whole list unreadable.** Whether real ones can have any isn't known.
///
/// Lines end as they do on the agent's platform. A mix of endings isn't accepted, because
/// what's left of the other one counts as a space.
pub(super) fn opencode(text: &str) -> Result<ModelList> {
    let end = if text.ends_with("\r\n") { "\r\n" } else { "\n" };
    read_lines(text, end, |line| {
        let (provider, model) = line.split_once('/')?;
        let fits = !provider.is_empty() && !model.is_empty() && !line.contains(char::is_whitespace);
        fits.then(|| ModelInfo::new(line))
    })
}

/// Each line is a model, one tab and a label.
pub(super) fn antigravity(text: &str) -> Result<ModelList> {
    read_lines(text, "\n", |line| {
        // Another tab would be a control character in the label, which is refused.
        let (id, label) = line.split_once('\t')?;
        let label = Some(label.to_owned()).filter(|label| !label.trim().is_empty())?;
        Some(ModelInfo {
            label: Some(label),
            ..ModelInfo::new(id)
        })
    })
}

const PI_COLUMNS: [&str; 6] = [
    "provider", "model", "context", "max-out", "thinking", "images",
];

/// What Pi prints first, instead of a table, if there are no models. It still exits with 0.
const PI_NO_MODELS: &str = "No models available.";

/// A header, and then one line for each model. Columns are joined by [`PI_GAP`] spaces.
/// Each cell, even in the last column, is padded to the widest in its column, as
/// JavaScript's `padEnd` does: it counts UTF-16 units.
pub(super) fn pi(text: &str) -> Result<ModelList> {
    if text.lines().any(|line| line.starts_with(PI_NO_MODELS)) {
        return Err(ModelProbeError::NoModels);
    }
    let table = text.split_once('\n').and_then(|(header, rows)| {
        let starts = pi_column_starts(header)?;
        Some((header.len(), starts, rows))
    });
    let (width, starts, rows) = table.ok_or(ModelProbeError::Unreadable)?;
    read_lines(rows, "\n", |row| {
        let [provider, model, context, max_out, thinking, images] = pi_cells(row, width, &starts)?;
        let fits = [context, max_out].iter().all(|cell| is_pi_size(cell))
            && [thinking, images]
                .iter()
                .all(|cell| cell == "yes" || cell == "no");
        fits.then(|| ModelInfo::new(&format!("{provider}/{model}")))
    })
}

const PI_GAP: usize = 2;

/// Where each column starts. The header is ASCII, so bytes are UTF-16 units too.
fn pi_column_starts(header: &str) -> Option<[usize; 6]> {
    let mut starts = [0; 6];
    let mut rest = header;
    for (i, (name, start)) in PI_COLUMNS.iter().zip(&mut starts).enumerate() {
        *start = header.len() - rest.len();
        let after = rest.strip_prefix(name)?;
        rest = after.trim_start_matches(' ');
        if i + 1 < PI_COLUMNS.len() && after.len() - rest.len() < PI_GAP {
            return None;
        }
    }
    rest.is_empty().then_some(starts)
}

/// A row's cells, without their padding. None of them can be empty or start with a space.
fn pi_cells(row: &str, width: usize, starts: &[usize; 6]) -> Option<[String; 6]> {
    const SPACE: u16 = b' ' as u16;
    let units: Vec<u16> = row.encode_utf16().collect();
    if units.len() != width {
        return None;
    }
    let mut cells: [String; 6] = Default::default();
    for (i, cell) in cells.iter_mut().enumerate() {
        let mut end = width;
        if let Some(&next) = starts.get(i + 1) {
            end = next - PI_GAP;
            if units[end..next] != [SPACE; PI_GAP] {
                return None;
            }
        }
        let text = String::from_utf16(&units[starts[i]..end]).ok()?;
        *cell = text.trim_end_matches(' ').to_owned();
        if cell.is_empty() || cell.starts_with(' ') {
            return None;
        }
    }
    Some(cells)
}

/// A number, with or without a decimal part, and then maybe `K` or `M`.
fn is_pi_size(cell: &str) -> bool {
    let number = cell.strip_suffix(['K', 'M']).unwrap_or(cell);
    let (whole, part) = number.split_once('.').unwrap_or((number, "0"));
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    digits(whole) && digits(part)
}

/// Every line must end with `end`. Without it, the last could be part of a longer one.
fn read_lines(
    text: &str,
    end: &str,
    read: impl Fn(&str) -> Option<ModelInfo>,
) -> Result<ModelList> {
    let text = text.strip_suffix(end);
    read_all(text.ok_or(ModelProbeError::Unreadable)?.split(end), read)
}

fn read_all<T>(
    items: impl Iterator<Item = T>,
    read: impl Fn(T) -> Option<ModelInfo>,
) -> Result<ModelList> {
    let mut list = Models::default();
    for item in items {
        list.add(read(item).ok_or(ModelProbeError::Unreadable)?)?;
    }
    list.finish()
}
