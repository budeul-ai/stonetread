//! Keep MCP binary data out of tool text, cards and error messages.

use std::fmt::Write as _;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use rmcp::model::{CallToolResult, ContentBlock, ResourceContents, Role};
use serde_json::Value;
use stonetread_core::{
    MAX_FILE_BYTES, MAX_FILE_COUNT, MAX_FILE_TOTAL, ToolContext, ToolsetOutput, image_extension,
};

/// File bytes have independent limits. This bounds the text of one result.
const MAX_RESULT_BYTES: usize = 64 * 1024;

struct Image<'a> {
    mime: &'a str,
    extension: &'static str,
    bytes: Vec<u8>,
}

const UNSUPPORTED: &str = "The MCP result contains unsupported binary content. Only PNG, JPEG and WebP images are supported.";
const TOO_LARGE: &str = "The MCP result exceeds the image size or count limit.";
const INVALID: &str = "The MCP result contains invalid image data.";

/// Validate the entire batch before saving any part of it. Resource addresses,
/// names and metadata supplied by the remote server never become object keys.
fn images(result: &CallToolResult) -> Result<Vec<Image<'_>>, &'static str> {
    let mut images = Vec::new();
    let mut remaining = MAX_FILE_TOTAL;
    for block in &result.content {
        let (encoded, mime, annotations) = match block {
            ContentBlock::Text(_) | ContentBlock::ResourceLink(_) => continue,
            ContentBlock::Image(image) => {
                (&image.data, image.mime_type.as_str(), &image.annotations)
            }
            ContentBlock::Resource(embedded) => match &embedded.resource {
                ResourceContents::TextResourceContents { .. } => continue,
                ResourceContents::BlobResourceContents {
                    blob,
                    mime_type: Some(mime),
                    ..
                } => (blob, mime.as_str(), &embedded.annotations),
                _ => return Err(UNSUPPORTED),
            },
            _ => return Err(UNSUPPORTED),
        };
        if annotations
            .as_ref()
            .and_then(|a| a.audience.as_ref())
            .is_some_and(|roles| !roles.contains(&Role::Assistant))
        {
            return Err("The MCP server excluded the model from the image audience.");
        }
        if !matches!(mime, "image/png" | "image/jpeg" | "image/webp") {
            return Err(UNSUPPORTED);
        }
        let limit = remaining.min(MAX_FILE_BYTES);
        if images.len() == MAX_FILE_COUNT || encoded.len() > limit.div_ceil(3) * 4 {
            return Err(TOO_LARGE);
        }
        let bytes = STANDARD.decode(encoded).map_err(|_| INVALID)?;
        if bytes.len() > limit {
            return Err(TOO_LARGE);
        }
        let extension = image_extension(mime, &bytes).ok_or(INVALID)?;
        remaining -= bytes.len();
        images.push(Image {
            mime,
            extension,
            bytes,
        });
    }
    Ok(images)
}

/// Called only after the toolset's final access check. The server has answered:
/// failed validation or storage cannot authorize another dispatch.
pub(crate) async fn render(result: &CallToolResult, cx: &ToolContext) -> ToolsetOutput {
    let files_enabled = cx.files_enabled();
    if !files_enabled || result.is_error == Some(true) {
        return text(result, MAX_RESULT_BYTES, files_enabled);
    }
    let images = match images(result) {
        Ok(images) => images,
        Err(message) => return ToolsetOutput::new(message).is_error(true),
    };
    let mut output = text(result, MAX_RESULT_BYTES, true);
    if output.is_error || images.is_empty() {
        return output;
    }
    for (index, image) in images.into_iter().enumerate() {
        let name = format!("mcp-image-{}.{}", index + 1, image.extension);
        let Ok(file) = cx.save_artifact(&name, image.mime, image.bytes).await else {
            return ToolsetOutput::new("The MCP call ran but its images could not be saved.")
                .is_error(true);
        };
        output = output.model_file(file);
    }
    output
}

// A typed MCP address is a label, never permission to retrieve or expose a
// private object. Check decoded query names without modifying ordinary links.
fn private_address(uri: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(uri) else {
        return true;
    };
    matches!(url.scheme(), "data" | "blob")
        || url.password().is_some()
        || url.query_pairs().any(|(name, _)| {
            let last = name.rsplit(['-', '_']).next().unwrap_or_default();
            ["sig", "signature", "token", "credential", "authorization"]
                .iter()
                .any(|key| last.eq_ignore_ascii_case(key))
        })
}

/// Text blocks as they are; structured content as JSON, unless a text block already holds the
/// same JSON (MCP server/tools asks servers to send both); text resources with their address;
/// links as their address; omitted binary blocks named as left out; cut to `limit`
/// bytes, saying so.
fn text(result: &CallToolResult, limit: usize, files_enabled: bool) -> ToolsetOutput {
    let mut parts: Vec<String> = Vec::new();
    let mut binary = Vec::new();
    let mut addresses = Vec::new();
    for block in &result.content {
        match block {
            ContentBlock::Text(text) => parts.push(text.text.clone()),
            ContentBlock::ResourceLink(link) if files_enabled && private_address(&link.uri) => {
                addresses.push(link.uri.as_str());
                parts.push("[private link omitted]".to_owned());
            }
            ContentBlock::ResourceLink(link) => parts.push(format!("[link: {}]", link.uri)),
            ContentBlock::Resource(embedded) => match &embedded.resource {
                ResourceContents::TextResourceContents { uri, text, .. } => {
                    if files_enabled && private_address(uri) {
                        addresses.push(uri.as_str());
                        parts.push(text.clone());
                    } else {
                        parts.push(format!("[{uri}]\n{text}"));
                    }
                }
                ResourceContents::BlobResourceContents { uri, blob, .. } => {
                    if files_enabled && private_address(uri) {
                        addresses.push(uri.as_str());
                    }
                    binary.push(blob.as_str());
                }
                _ => binary.push(""),
            },
            ContentBlock::Image(image) => binary.push(image.data.as_str()),
            ContentBlock::Audio(audio) => binary.push(audio.data.as_str()),
            _ => binary.push(""),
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
    // Some servers repeat a binary block in structuredContent or in an error.
    // Reject the echo before cutting the text, including when storage is disabled.
    let mut content = parts.join("\n");
    if !content.is_empty()
        && (binary.len() > MAX_FILE_COUNT
            || addresses.len() > MAX_FILE_COUNT
            || binary
                .iter()
                .chain(&addresses)
                .any(|data| !data.is_empty() && content.contains(data)))
    {
        return ToolsetOutput::new(
            "The MCP result text could not be separated from its binary content.",
        )
        .is_error(true);
    }
    if (!files_enabled || result.is_error == Some(true)) && !binary.is_empty() {
        let left_out = binary.len();
        if !content.is_empty() {
            content.push('\n');
        }
        let _ = write!(
            content,
            "[{left_out} part(s) of the result were left out: pictures, sound and binary data are not passed on.]"
        );
    }
    ToolsetOutput::new(cut(content, limit)).is_error(result.is_error == Some(true))
}

/// Cuts `text` to at most `limit` bytes at a character boundary and says so.
fn cut(mut text: String, limit: usize) -> String {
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

    fn render(result: &CallToolResult, limit: usize) -> ToolsetOutput {
        text(result, limit, false)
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

    #[tokio::test]
    async fn pictures_sound_and_binary_data_are_left_out_saying_so() {
        let cx = ToolContext::new(stonetread_core::ToolContextParts::new(
            "t".into(),
            "run".into(),
            "agent".into(),
            "call".into(),
        ));
        let out = super::render(
            &result(json!({"content": [
                {"type": "text", "text": "a picture follows"},
                {"type": "image", "data": "aGVsbG8=", "mimeType": "image/png"},
                {"type": "audio", "data": "AAEC", "mimeType": "audio/wav"},
                {"type": "resource", "resource": {"uri": "file:///b.bin", "blob": "AAEC"}}
            ]})),
            &cx,
        )
        .await;
        assert_eq!(
            out.content,
            "a picture follows\n[3 part(s) of the result were left out: pictures, sound and binary data are not passed on.]"
        );
        assert!(!out.is_error);
        assert!(out.attachments.is_empty() && out.model_files.is_empty());
    }

    #[test]
    fn validation_precedes_writes_and_checks_type_data_and_audience() {
        let png = STANDARD.encode(b"\x89PNG\r\n\x1a\n");
        let first = ContentBlock::image(&png, "image/png");
        for block in [
            ContentBlock::image("not base64", "image/png"),
            ContentBlock::image(&png, "image/jpeg"),
            ContentBlock::image(&png, "image/svg+xml"),
            ContentBlock::audio("AAEC", "audio/wav"),
            ContentBlock::resource(ResourceContents::blob("AAEC", "file:///other")),
            serde_json::from_value(json!({
                "type":"image", "data": png, "mimeType":"image/png",
                "annotations":{"audience":["user"]}
            }))
            .unwrap(),
        ] {
            let mixed = CallToolResult::success(vec![first.clone(), block]);
            assert!(images(&mixed).is_err());
        }
        let full = CallToolResult::success(vec![first.clone(); MAX_FILE_COUNT]);
        assert_eq!(images(&full).unwrap().len(), MAX_FILE_COUNT);
        let extra = CallToolResult::success(vec![first; MAX_FILE_COUNT + 1]);
        assert!(matches!(images(&extra), Err(TOO_LARGE)));
    }

    #[test]
    fn encoded_size_is_bounded_before_decoding() {
        let over = "A".repeat(MAX_FILE_BYTES.div_ceil(3) * 4 + 1);
        let result = CallToolResult::success(vec![ContentBlock::image(over, "image/png")]);
        assert!(matches!(images(&result), Err(TOO_LARGE)));
    }

    #[test]
    fn echoed_binary_never_reaches_text_or_error_output() {
        let raw = "YWJjZGVmZ2hpamts";
        let reply = result(json!({
            "isError": true,
            "content": [{"type":"image", "data":raw, "mimeType":"image/png"}],
            "structuredContent":{"preview":raw}
        }));
        let output = render(&reply, 18);
        assert!(output.is_error);
        assert!(!output.content.contains("YWJj"));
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
    fn private_addresses_stay_out_of_typed_mcp_results_including_errors() {
        for failed in [false, true] {
            let result = result(json!({"isError":failed, "content": [
                {"type":"resource_link","uri":"data:image/png;base64,AAEC","name":"preview"},
                {"type":"resource_link","uri":"https://example.test/photo?X-Amz-%53ignature=secret","name":"photo"},
                {"type":"resource","resource":{"uri":"https://example.test/doc?sig=secret","text":"summary"}},
                {"type":"resource_link","uri":"https://example.test/doc?page=1","name":"doc"}
            ]}));
            let out = text(&result, MAX_RESULT_BYTES, true);
            assert_eq!(out.is_error, failed);
            assert_eq!(
                out.content,
                "[private link omitted]\n[private link omitted]\nsummary\n[link: https://example.test/doc?page=1]"
            );
        }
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
