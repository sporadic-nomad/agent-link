//! One page of `model/list`. The adapter checks every page with this before returning it,
//! and model lookups read pages with it, so both accept the same ones.
//!
//! Only known fields are read. All of them except `data` and `model` can be missing or
//! `null`. The format is in `tests/fixtures/model-lookup/README.md`.

use serde_json::Value;

// Only model lookups use what was read.
#[cfg_attr(not(feature = "probe-models"), allow(dead_code))]
pub(crate) struct ModelPage {
    pub(crate) models: Vec<PageModel>,
    /// For the next page. `None` on the last one.
    pub(crate) next_cursor: Option<String>,
}

#[cfg_attr(not(feature = "probe-models"), allow(dead_code))]
pub(crate) struct PageModel {
    /// What a thread uses. It's `model`, not `id`.
    pub(crate) model: String,
    pub(crate) display_name: Option<String>,
    pub(crate) efforts: Option<Vec<String>>,
    pub(crate) default_effort: Option<String>,
    pub(crate) is_default: bool,
}

impl ModelPage {
    /// `None` if `result` isn't a page.
    pub(crate) fn read(result: &Value) -> Option<Self> {
        let models = result.get("data")?.as_array()?;
        Some(Self {
            models: models.iter().map(PageModel::read).collect::<Option<_>>()?,
            next_cursor: optional(result, "nextCursor", name)?,
        })
    }
}

impl PageModel {
    fn read(model: &Value) -> Option<Self> {
        let effort = |value: &Value| name(value.get("reasoningEffort")?);
        let efforts = |value: &Value| value.as_array()?.iter().map(effort).collect();
        Some(Self {
            model: name(model.get("model")?)?,
            display_name: optional(model, "displayName", |value| {
                value.as_str().map(str::to_owned)
            })?,
            efforts: optional(model, "supportedReasoningEfforts", efforts)?,
            default_effort: optional(model, "defaultReasoningEffort", name)?,
            is_default: optional(model, "isDefault", Value::as_bool)?.unwrap_or(false),
        })
    }
}

/// Text that isn't empty.
fn name(value: &Value) -> Option<String> {
    let text = value.as_str().filter(|text| !text.is_empty())?;
    Some(text.to_owned())
}

/// `Some(None)` if the field is missing or `null`, and `None` if `read` refuses it. Model
/// lookups read Claude's answer with it too.
pub(crate) fn optional<T>(
    object: &Value,
    key: &str,
    read: impl FnOnce(&Value) -> Option<T>,
) -> Option<Option<T>> {
    match object.get(key) {
        None | Some(Value::Null) => Some(None),
        Some(value) => read(value).map(Some),
    }
}
