//! A tool result as the text the model reads (skills-and-toolsets.md "규칙", "결과의 모양").

use std::fmt::Write as _;

use rmcp::model::{CallToolResult, ContentBlock, ResourceContents};
use serde_json::Value;
use stonetread_core::ToolsetOutput;

/// The most text one result gives the model (ruling 6 of the phase 8 brief; no design page
/// gives a number).
pub(crate) const MAX_RESULT_BYTES: usize = 64 * 1024;

/// Text blocks as they are; structured content as JSON, unless a text block already holds the
/// same JSON (MCP server/tools asks servers to send both); text resources with their address;
/// links as their address; pictures, sound and binary data named as left out; cut to `limit`
/// bytes, saying so.
pub(crate) fn render(result: &CallToolResult, limit: usize) -> ToolsetOutput {
    let mut parts: Vec<String> = Vec::new();
    let mut left_out = 0usize;
    for block in &result.content {
        match block {
            ContentBlock::Text(text) => parts.push(text.text.clone()),
            ContentBlock::ResourceLink(link) => parts.push(format!("[link: {}]", link.uri)),
            ContentBlock::Resource(embedded) => match &embedded.resource {
                ResourceContents::TextResourceContents { uri, text, .. } => {
                    parts.push(format!("[{uri}]\n{text}"));
                }
                _ => left_out += 1,
            },
            // Pictures and sound are not passed on in the first implementation.
            _ => left_out += 1,
        }
    }
    if let Some(structured) = &result.structured_content {
        let already_said = parts
            .iter()
            .any(|part| serde_json::from_str::<Value>(part).is_ok_and(|v| &v == structured));
        if !already_said {
            parts.push(structured.to_string());
        }
    }
    if left_out > 0 {
        parts.push(format!(
            "[{left_out} part(s) of the result were left out: pictures, sound and binary data are not passed on.]"
        ));
    }
    ToolsetOutput {
        content: cut(parts.join("\n"), limit),
        is_error: result.is_error == Some(true),
    }
}

/// Cuts `text` to at most `limit` bytes at a character boundary and says so.
pub(crate) fn cut(mut text: String, limit: usize) -> String {
    if text.len() <= limit {
        return text;
    }
    let total = text.len();
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    let _ = write!(
        text,
        "\n[The result was cut: it has {total} bytes and only the first {end} are shown.]"
    );
    text
}

#[cfg(test)]
mod tests {
    use rmcp::model::{CallToolResult, ContentBlock};
    use serde_json::json;

    use super::*;

    fn result(value: Value) -> CallToolResult {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn text_is_passed_as_it_is() {
        let out = render(
            &CallToolResult::success(vec![ContentBlock::text("hi")]),
            100,
        );
        assert_eq!(out.content, "hi");
        assert!(!out.is_error);
    }

    #[test]
    fn structured_content_is_added_as_json() {
        let out = render(
            &result(json!({"content": [], "structuredContent": {"id": 7}})),
            100,
        );
        assert_eq!(out.content, "{\"id\":7}");
    }

    #[test]
    fn structured_content_already_in_a_text_block_is_not_repeated() {
        let out = render(
            &result(json!({
                "content": [{"type": "text", "text": "{\"id\": 7}"}],
                "structuredContent": {"id": 7}
            })),
            100,
        );
        assert_eq!(out.content, "{\"id\": 7}");
    }

    #[test]
    fn pictures_sound_and_binary_data_are_left_out_saying_so() {
        let out = render(
            &result(json!({"content": [
                {"type": "text", "text": "a picture follows"},
                {"type": "image", "data": "aGVsbG8=", "mimeType": "image/png"},
                {"type": "audio", "data": "AAEC", "mimeType": "audio/wav"},
                {"type": "resource", "resource": {"uri": "file:///b.bin", "blob": "AAEC"}}
            ]})),
            1000,
        );
        assert_eq!(
            out.content,
            "a picture follows\n[3 part(s) of the result were left out: pictures, sound and binary data are not passed on.]"
        );
    }

    #[test]
    fn text_resources_and_links_keep_their_address() {
        let out = render(
            &result(json!({"content": [
                {"type": "resource_link", "uri": "https://example.com/doc/1", "name": "doc 1"},
                {"type": "resource", "resource": {"uri": "file:///a.txt", "text": "inside"}}
            ]})),
            1000,
        );
        assert_eq!(
            out.content,
            "[link: https://example.com/doc/1]\n[file:///a.txt]\ninside"
        );
    }

    #[test]
    fn a_failed_tool_is_an_error_output() {
        let out = render(&CallToolResult::error(vec![ContentBlock::text("no")]), 100);
        assert!(out.is_error);
        assert_eq!(out.content, "no");
    }

    #[test]
    fn an_absent_is_error_is_no_error() {
        let out = render(
            &result(json!({"content": [{"type": "text", "text": "x"}]})),
            100,
        );
        assert!(!out.is_error);
    }

    #[test]
    fn a_long_result_is_cut_at_a_character_boundary_saying_so() {
        let text = "é".repeat(10); // 20 bytes
        assert_eq!(
            cut(text, 5),
            "éé\n[The result was cut: it has 20 bytes and only the first 4 are shown.]"
        );
    }
}
