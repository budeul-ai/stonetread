//! Adapt multipart user input at the application boundary. There is deliberately
//! no default URL fetch or file resolver. The owner supplies that policy.
use ag_ui::InputContent;
pub use ag_ui::{InputContentSource, MediaInputContent, UserContent};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MediaKind {
    Image,
    Document,
    Audio,
    Video,
}

/// Preserve text and media order, including media-only requests. The caller
/// supplies durable references for the model, never an implicit URL download.
pub fn map_content<E>(
    content: &UserContent,
    mut media: impl FnMut(MediaKind, &MediaInputContent) -> Result<String, E>,
    unsupported: impl Fn() -> E,
) -> Result<String, E> {
    let UserContent::Parts(parts) = content else {
        return Ok(content.to_text());
    };
    parts
        .iter()
        .map(|part| match part {
            InputContent::Text(text) => Ok(text.text.clone()),
            InputContent::Image(item) => media(MediaKind::Image, item),
            InputContent::Document(item) => media(MediaKind::Document, item),
            InputContent::Audio(item) => media(MediaKind::Audio, item),
            InputContent::Video(item) => media(MediaKind::Video, item),
            InputContent::Binary(_) => Err(unsupported()),
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|lines| lines.join("\n"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ordered_media_and_explicit_rejection() {
        let parts = serde_json::from_value(serde_json::json!([
            {"type":"text","text":"before"},
            {"type":"image","source":{"type":"file","value":"a"}},
            {"type":"text","text":"after"}
        ]))
        .unwrap();
        assert_eq!(
            super::map_content(&parts, |_, _| Ok("image".into()), || ()),
            Ok("before\nimage\nafter".into())
        );
        assert_eq!(
            super::map_content(&parts, |_, _| Err("no"), || "unsupported"),
            Err("no")
        );
    }

    #[test]
    fn media_only_and_plain_text() {
        let parts = serde_json::from_value(serde_json::json!([
            {"type":"document","source":{"type":"file","value":"doc"}}
        ]))
        .unwrap();
        assert_eq!(
            super::map_content(
                &parts,
                |kind, item| {
                    assert_eq!(kind, super::MediaKind::Document);
                    match &item.source {
                        super::InputContentSource::File { value, .. } => Ok(value.clone()),
                        _ => Err(()),
                    }
                },
                || ()
            ),
            Ok("doc".into())
        );
        assert_eq!(
            super::map_content(&"hello".into(), |_, _| Err(()), || ()),
            Ok("hello".into())
        );
    }
}
