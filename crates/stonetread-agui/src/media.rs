//! Adapt multipart user input at the application boundary. There is deliberately
//! no default URL fetch or file resolver. The owner supplies that policy.
use ag_ui::{InputContent, ToolContent};
pub use ag_ui::{InputContentSource, MediaInputContent, UserContent};
use futures::future::BoxFuture;
use stonetread_core::{ContentPart, Error, FileRef, MAX_FILE_COUNT, Message};

/// Bound to the authenticated requester and route by the SDK. Only the
/// application can turn a client handle into an authorized, pinned reference.
#[doc(hidden)]
pub type FileResolver<'a> =
    dyn Fn(&'a str) -> BoxFuture<'a, stonetread_core::Result<FileRef>> + Send + Sync + 'a;

fn file_handle(part: &InputContent) -> Option<&str> {
    let media = match part {
        InputContent::Image(media)
        | InputContent::Document(media)
        | InputContent::Audio(media)
        | InputContent::Video(media) => media,
        InputContent::Text(_) | InputContent::Binary(_) => return None,
    };
    match &media.source {
        InputContentSource::File { value, .. } => Some(value),
        _ => None,
    }
}

pub(crate) async fn user_message<'a>(
    content: &'a UserContent,
    files: Option<&FileResolver<'a>>,
) -> stonetread_core::Result<Message> {
    let (UserContent::Parts(parts), Some(resolve)) = (content, files) else {
        return Ok(Message::user(content.to_text()));
    };
    // Retain the AG-UI text-only projection, including its newline separators.
    let count = parts
        .iter()
        .filter(|p| !matches!(p, InputContent::Text(_)))
        .count();
    if count == 0 {
        return Ok(Message::user(content.to_text()));
    }
    if count > MAX_FILE_COUNT {
        return Err(Error::invalid_argument("too many file attachments"));
    }
    let mut ordered = Vec::with_capacity(parts.len());
    for part in parts {
        if let InputContent::Text(text) = part {
            ordered.push(ContentPart::Text(text.text.clone()));
            continue;
        }
        // The client-supplied MIME type, provider and metadata cannot attest
        // to a file's identity or revision. Do not persist or fetch any of them.
        let handle = file_handle(part)
            .ok_or_else(|| Error::invalid_argument("AG-UI media requires a stored file handle"))?;
        FileRef::validate_id(handle)?;
        ordered.push(ContentPart::File(resolve(handle).await?));
    }
    let message = Message::user("").with_parts(ordered);
    message.validate_input_parts()?;
    Ok(message)
}

/// A pruned response can fall back to the client's history. Do not hold or
/// echo its media sources (including legacy data, URLs and part metadata).
pub(crate) fn redact_history(messages: &mut [ag_ui::Message]) {
    for message in messages {
        match message {
            ag_ui::Message::User(user) => {
                let UserContent::Parts(parts) = &user.content else {
                    continue;
                };
                if parts
                    .iter()
                    .all(|part| matches!(part, InputContent::Text(_)))
                {
                    continue;
                }
                if parts.iter().any(|part| file_handle(part).is_some()) {
                    let text: String = parts
                        .iter()
                        .filter_map(|part| match part {
                            InputContent::Text(text) => Some(text.text.as_str()),
                            _ => None,
                        })
                        .collect();
                    user.content = text.into();
                    user.metadata.get_or_insert_default().insert(
                        crate::wire::STONETREAD.into(),
                        serde_json::json!({"hasAttachments": true}),
                    );
                } else {
                    user.content = user.content.to_text().into();
                }
            }
            ag_ui::Message::Tool(tool)
                if matches!(&tool.content, ToolContent::Parts(parts)
                    if parts.iter().any(|part| !matches!(part, InputContent::Text(_)))) =>
            {
                tool.content = tool.content.to_text().into();
            }
            _ => {}
        }
    }
}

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
