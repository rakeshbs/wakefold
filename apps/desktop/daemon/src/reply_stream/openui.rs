//! Read the presentation program from the prefix of a dispatcher call.
use serde::Deserialize;
use serde::de::IgnoredAny;
use wakefold_chat_ui::{OpenUi, OpenUiDraft};

use crate::chat_ui::{OPENUI_LEGACY_TOOL, OPENUI_TOOL};

// JSON can escape each byte of both the program and fallback as six bytes.
const MAX_ARGUMENT_BYTES: usize = 256 * 1024;

#[derive(Default)]
pub(super) struct Arguments {
    source: String,
    ignored: bool,
}

impl Arguments {
    pub(super) fn append(&mut self, call_id: &str, delta: &str) -> Option<OpenUiDraft> {
        if self.ignored || delta.len() > MAX_ARGUMENT_BYTES - self.source.len() {
            self.ignored = true;
            self.source.clear();
            return None;
        }
        self.source.push_str(delta);
        let (name, _) = read_value::<String>(field(&self.source, "tool_name")?)?;
        if !matches!(name.as_str(), OPENUI_TOOL | OPENUI_LEGACY_TOOL) {
            self.ignored = true;
            self.source.clear();
            return None;
        }
        let arguments = field(&self.source, "arguments")?;
        let (id, _) = read_value::<String>(field(arguments, "id")?)?;
        if !OpenUi::valid_id(&id) {
            return None;
        }
        let program = prefix_string(field(arguments, "program")?)?;
        (!program.trim().is_empty() && program.len() <= OpenUi::MAX_PROGRAM_BYTES).then(|| {
            OpenUiDraft {
                call_id: call_id.to_owned(),
                id,
                program,
            }
        })
    }
}

// Each lookup stays within one JSON object. Complete preceding values are
// consumed by serde, which handles nested objects, arrays, and string escapes.
fn field<'a>(source: &'a str, wanted: &str) -> Option<&'a str> {
    let mut rest = source.trim_start().strip_prefix('{')?;
    loop {
        let (name, after_key) = read_value::<String>(rest)?;
        let value = after_key.trim_start().strip_prefix(':')?.trim_start();
        if name == wanted {
            return Some(value);
        }
        let (_, after_value) = read_value::<IgnoredAny>(value)?;
        rest = after_value.trim_start().strip_prefix(',')?;
    }
}

fn read_value<'a, T: Deserialize<'a>>(source: &'a str) -> Option<(T, &'a str)> {
    let mut values = serde_json::Deserializer::from_str(source).into_iter::<T>();
    let value = values.next()?.ok()?;
    Some((value, &source[values.byte_offset()..]))
}

fn prefix_string(source: &str) -> Option<String> {
    if let Some((full, _)) = read_value::<String>(source) {
        return Some(full);
    }
    source.strip_prefix('"')?;

    // The final fragment can split an escape, including a 12-byte surrogate
    // pair. Close the longest suffix that serde can decode as a JSON string.
    let mut candidate = source.to_owned();
    for _ in 0..=12 {
        candidate.push('"');
        if let Ok(decoded) = serde_json::from_str(&candidate) {
            return Some(decoded);
        }
        candidate.pop();
        candidate.pop()?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_json_fragments_through_a_split_surrogate_pair() {
        let mut call = Arguments::default();
        assert!(call.append("c1", r#"{"tool_name":"openui.ren"#).is_none());
        assert_eq!(
            call.append(
                "c1",
                r#"der","arguments":{"id":"diagram","program":"root = Card([\uD83D"#
            )
            .unwrap()
            .program,
            "root = Card(["
        );
        assert_eq!(
            call.append("c1", r#"\uDE80])\n","fallback":"Details"}}"#)
                .unwrap()
                .program,
            "root = Card([🚀])\n"
        );
    }

    #[test]
    fn never_projects_other_tools_or_nested_fields_with_matching_names() {
        let mut call = Arguments::default();
        assert!(
            call.append(
                "c1",
                r#"{"tool_name":"files.edit","arguments":{"id":"draft","program":"secret"}}"#
            )
            .is_none()
        );
        assert!(
            call.append(
                "c1",
                r#"{"tool_name":"openui.render","arguments":{"id":"draft","program":"ignored"}}"#
            )
            .is_none()
        );
        assert!(
            Arguments::default()
                .append(
                    "c2",
                    r#"{"arguments":{"tool_name":"openui.render","id":"draft","program":"secret"}}"#
                )
                .is_none()
        );
    }

    #[test]
    fn accepts_a_complete_dispatch_when_tool_name_is_last() {
        let mut call = Arguments::default();
        assert!(
            call.append(
                "c1",
                r#"{"arguments":{"id":"steps","program":"root = Card([])"}, "#
            )
            .is_none()
        );
        assert_eq!(
            call.append("c1", r#""tool_name":"openui.render"}"#)
                .unwrap()
                .program,
            "root = Card([])"
        );
    }
}
