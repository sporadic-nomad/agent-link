//! Finds the fixed sign-in type in a login check's output. **Anything that isn't an exact
//! match is unknown**, and nothing from the output is returned.
//!
//! `probe` has no JSON dependency, so this reads only an object's top-level fields.

use super::run::Output;
use crate::agent::{SignInMarker, SignInMethod};

/// The type that `markers` find, or `Unknown` if they find none or more than one. `before`
/// is the version check's output. Text that's there too doesn't count, because startup
/// files print before both checks.
pub(super) fn sign_in_method(
    markers: &[(SignInMarker, SignInMethod)],
    output: &Output,
    before: Option<&Output>,
) -> SignInMethod {
    let mut found = markers
        .iter()
        .filter(|(marker, _)| shows(marker, output, before))
        .map(|(_, method)| *method);
    match found.next() {
        Some(method) if found.all(|other| other == method) => method,
        _ => SignInMethod::Unknown,
    }
}

fn shows(marker: &SignInMarker, output: &Output, before: Option<&Output>) -> bool {
    match marker {
        SignInMarker::StderrLine(line) => {
            has_line(&output.stderr, line) && !before.is_some_and(|b| has_line(&b.stderr, line))
        }
        SignInMarker::StdoutJson(expected) => {
            let Some((object, fields)) = last_object(&output.stdout) else {
                return false;
            };
            // Anywhere, because the version comes after it.
            !before.is_some_and(|b| b.stdout.contains(object))
                && expected.iter().all(|(name, value)| {
                    let mut values = fields.iter().filter(|(key, _)| key == name);
                    values.next().is_some_and(|(_, found)| found == value)
                        && values.next().is_none()
                })
        }
    }
}

/// Whether `text` has exactly this line, with its ending: without one, it could be cut off.
fn has_line(text: &str, expected: &str) -> bool {
    text.split_inclusive('\n').any(|line| {
        let line = line.strip_suffix('\n');
        line.map(|line| line.strip_suffix('\r').unwrap_or(line)) == Some(expected)
    })
}

/// The JSON object that `text` ends with, and its top-level fields as names and JSON text.
/// The object must start a line. Only one can match, because text follows any object
/// inside another one.
fn last_object(text: &str) -> Option<(&str, Vec<(&str, &str)>)> {
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let rest = &text[start..];
        if let Some(fields) = object(rest) {
            return Some((rest.trim_end(), fields));
        }
        start += line.len();
    }
    None
}

/// Reads an object that only whitespace follows. Its own names can't have escapes, because
/// one could be an expected name written in another way. None of the expected ones do.
fn object(text: &str) -> Option<Vec<(&str, &str)>> {
    let mut rest = skip_space(text.strip_prefix('{')?);
    let mut fields = Vec::new();
    if let Some(end) = rest.strip_prefix('}') {
        return skip_space(end).is_empty().then_some(fields);
    }
    loop {
        let (name, after) = rest.split_at(string_end(rest)?);
        if name.contains('\\') {
            return None;
        }
        let after = skip_space(after).strip_prefix(':')?;
        let after = skip_space(after);
        let (value, after) = after.split_at(value_end(after)?);
        fields.push((&name[1..name.len() - 1], value));
        let after = skip_space(after);
        if let Some(end) = after.strip_prefix('}') {
            return skip_space(end).is_empty().then_some(fields);
        }
        rest = skip_space(after.strip_prefix(',')?);
    }
}

fn skip_space(text: &str) -> &str {
    text.trim_start_matches([' ', '\t', '\n', '\r'])
}

/// Where the string that `text` starts with ends, after its closing quote.
fn string_end(text: &str) -> Option<usize> {
    let mut chars = text.strip_prefix('"')?.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some(i + 2),
            '\\' => {
                chars.next()?;
            }
            c if c.is_control() => return None,
            _ => {}
        }
    }
    None
}

/// Where the value that `text` starts with ends. Inside arrays and objects, this only
/// matches brackets and skips strings. It doesn't recurse, so nesting can't overflow the
/// stack.
fn value_end(text: &str) -> Option<usize> {
    if text.starts_with('"') {
        return string_end(text);
    }
    if !text.starts_with(['{', '[']) {
        let is_plain = |c: char| c.is_ascii_alphanumeric() || "+-.".contains(c);
        let end = text.find(|c| !is_plain(c)).unwrap_or(text.len());
        return (end > 0).then_some(end);
    }
    let mut open = Vec::new();
    let mut i = 0;
    while let Some(c) = text[i..].chars().next() {
        match c {
            '"' => {
                i += string_end(&text[i..])?;
                continue;
            }
            '{' => open.push('}'),
            '[' => open.push(']'),
            '}' | ']' => {
                if open.pop() != Some(c) {
                    return None;
                }
                if open.is_empty() {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
        i += c.len_utf8();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIELDS: SignInMarker =
        SignInMarker::StdoutJson(&[("loggedIn", "true"), ("authMethod", "\"claude.ai\"")]);

    fn output(stdout: &str, stderr: &str) -> Output {
        Output {
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    #[test]
    fn fields_match_only_at_the_top_level_of_a_complete_object() {
        let matches = |text: &str| shows(&FIELDS, &output(text, ""), None);
        for text in [
            r#"{"loggedIn":true,"authMethod":"claude.ai"}"#,
            "{\n  \"authMethod\" :  \"claude.ai\",\r\n\t\"loggedIn\":true\n}\n\n",
            r#"{"a":-1.5e+3,"loggedIn":true,"b":null,"authMethod":"claude.ai","c":[]}"#,
            r#"{"x":{"authMethod":"api_key","y":["}",{"z":"]"}]},"loggedIn":true,"authMethod":"claude.ai"}"#,
            r#"{"name":"\"}{\\","loggedIn":true,"authMethod":"claude.ai","é":"ß"}"#,
            r#"{"x":{"auth\u004dethod":"api_key"},"loggedIn":true,"authMethod":"claude.ai"}"#,
            // Startup output on the lines before it.
            "hello {\n{}\n{\"loggedIn\":false}\n{ \"a\"\n{\"loggedIn\":true,\"authMethod\":\"claude.ai\"}",
        ] {
            assert!(matches(text), "{text}");
        }
        for text in [
            "",
            "{}",
            "null",
            r#"{"loggedIn":true}"#,
            r#"{"authMethod":"claude.ai"}"#,
            r#"{"loggedIn":false,"authMethod":"claude.ai"}"#,
            r#"{"loggedIn":"true","authMethod":"claude.ai"}"#,
            r#"{"loggedIn":true,"authMethod":"Claude.ai"}"#,
            r#"{"loggedIn":true,"authMethod":"claude. ai"}"#,
            r#"{"loggedIn":true,"authMethod":["claude.ai"]}"#,
            r#"{"loggedIn":true,"AuthMethod":"claude.ai"}"#,
            // Nested, or in text.
            r#"{"loggedIn":true,"x":{"authMethod":"claude.ai"}}"#,
            r#"{"loggedIn":true,"authMethod":"api_key","x":{"authMethod":"claude.ai"}}"#,
            r#"{"loggedIn":true,"x":"\"authMethod\":\"claude.ai\""}"#,
            r#"[{"loggedIn":true,"authMethod":"claude.ai"}]"#,
            "{\"x\":\n{\"loggedIn\":true,\"authMethod\":\"claude.ai\"}\n}",
            // Twice.
            r#"{"loggedIn":true,"authMethod":"claude.ai","authMethod":"api_key"}"#,
            r#"{"authMethod":"api_key","loggedIn":true,"authMethod":"claude.ai"}"#,
            r#"{"loggedIn":true,"authMethod":"claude.ai","authMethod":"claude.ai"}"#,
            // Twice, or possibly twice, because a name has an escape.
            r#"{"loggedIn":true,"authMethod":"claude.ai","auth\u004dethod":"api_key"}"#,
            r#"{"auth\u004dethod":"api_key","loggedIn":true,"authMethod":"claude.ai"}"#,
            r#"{"loggedIn":true,"authMethod":"claude.ai","logged\u0049n":false}"#,
            "{\n\"\\u0061uthMethod\":\"api_key\",\n\"loggedIn\":true,\n\"authMethod\":\"claude.ai\"\n}",
            r#"{"loggedIn":true,"authMethod":"claude.ai","x\"":1}"#,
            r#"{"loggedIn":true,"auth\u004dethod":"claude.ai"}"#,
            // Incomplete or invalid.
            r#"{"loggedIn":true,"authMethod":"claude.ai""#,
            r#"{"loggedIn":true,"authMethod":"claude.ai",}"#,
            r#"{"loggedIn":true,"authMethod":"claude.ai"}}"#,
            r#"{"loggedIn":true "authMethod":"claude.ai"}"#,
            r#"{"loggedIn":true,"authMethod":"claude.ai","x":}"#,
            r#"{"loggedIn":true,"authMethod":"claude.ai","x":[}]}"#,
            r#"{"loggedIn":true,"authMethod":"claude.ai","x":[}}"#,
            r#"{"loggedIn":true,"authMethod":"claude.ai","x":["}"#,
            r#"{"loggedIn":true,"authMethod":"claude.ai","x":"\"#,
            "{\"loggedIn\":true,\"authMethod\":\"claude.ai\",\"x\":\"a\nb\"}",
            r#"{"loggedIn":true,"authMethod":"claude.ai"} more"#,
            r#"status: {"loggedIn":true,"authMethod":"claude.ai"}"#,
        ] {
            assert!(!matches(text), "{text}");
        }
        let stderr = output("", r#"{"loggedIn":true,"authMethod":"claude.ai"}"#);
        assert!(!shows(&FIELDS, &stderr, None));
    }

    /// The most that a check keeps, and more.
    #[test]
    fn deep_nesting_is_read_without_recursion() {
        for depth in [4_000, 100_000] {
            let (open, close) = ("[".repeat(depth), "]".repeat(depth));
            let fields = r#""loggedIn":true,"authMethod":"claude.ai""#;
            let text = format!("{{{fields},\"x\":{open}{close}}}");
            assert!(shows(&FIELDS, &output(&text, ""), None));
            let text = format!("{{{fields},\"x\":{open}");
            assert!(!shows(&FIELDS, &output(&text, ""), None));
        }
    }

    #[test]
    fn only_a_whole_line_of_error_output_matches() {
        let marker = SignInMarker::StderrLine("signed in");
        for text in ["signed in\n", "a\nsigned in\r\nb", "\n\nsigned in\n\n"] {
            assert!(shows(&marker, &output("", text), None), "{text:?}");
        }
        for text in [
            "",
            "signed in",
            "signed in\r",
            "a\nsigned in",
            " signed in\n",
            "signed in \n",
            "signed in\r\r\n",
            "Signed in\n",
            "signed  in\n",
            "signed in: sk-example\n",
            "not signed in\n",
        ] {
            assert!(!shows(&marker, &output("", text), None), "{text:?}");
        }
        assert!(!shows(&marker, &output("signed in\n", ""), None));
    }

    #[test]
    fn two_types_or_text_from_before_are_unknown() {
        let markers = [
            (SignInMarker::StderrLine("a"), SignInMethod::ClaudeAi),
            (SignInMarker::StderrLine("b"), SignInMethod::ClaudeAi),
            (SignInMarker::StderrLine("c"), SignInMethod::ChatGpt),
        ];
        let find = |text: &str, before: Option<&str>| {
            let before = before.map(|text| output("", text));
            sign_in_method(&markers, &output("", text), before.as_ref())
        };
        assert_eq!(find("a\n", None), SignInMethod::ClaudeAi);
        assert_eq!(find("b\na\n", Some("c\n")), SignInMethod::ClaudeAi);
        assert_eq!(find("c\n", Some("")), SignInMethod::ChatGpt);
        assert_eq!(find("a\nc\n", None), SignInMethod::Unknown);
        assert_eq!(find("d\n", None), SignInMethod::Unknown);
        assert_eq!(find("a\n", Some("a\n")), SignInMethod::Unknown);
        assert_eq!(find("a\nc\n", Some("a\n")), SignInMethod::ChatGpt);

        // Startup files print before the version too.
        let object = r#"{"loggedIn":true,"authMethod":"claude.ai"}"#;
        let shown = output(&format!("hi\n{object}\n"), "");
        for (before, expected) in [
            ("hi\n1.2.3\n".into(), true),
            (format!("hi\n{object}\n1.2.3\n"), false),
            (format!("{object}\n"), false),
        ] {
            let before = output(&before, "");
            let found = shows(&FIELDS, &shown, Some(&before));
            assert_eq!(found, expected, "{}", before.stdout);
        }
    }
}
