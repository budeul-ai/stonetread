//! One-call attachment data. Only references may escape through a model event.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use stonetread_core::{
    ContentPart, FileRef, MAX_FILE_BYTES, MAX_FILE_COUNT, MAX_FILE_TOTAL, image_extension,
    limits::MAX_PAYLOAD_BYTES,
    model::{ChatMessage, FinishReason, ModelError, ModelEvent, ModelRequest, ModelToolContext},
    validate_files,
};

pub(crate) fn validate_inputs(
    request: &ModelRequest,
    context: &ModelToolContext,
) -> Result<(), ModelError> {
    if context.parts.is_empty() {
        return Ok(());
    }
    let invalid = || ModelError::Config("invalid model file binding".into());
    if context.is_compaction() {
        return Err(invalid());
    }
    for (&index, parts) in &context.parts {
        let message = request.messages.get(index).ok_or_else(invalid)?;
        let allowed = match message {
            ChatMessage::User {
                framework: None, ..
            } => true,
            ChatMessage::Tool {
                framework: None,
                tool_call_id,
                ..
            } => {
                // A result can follow other replies in a parallel turn.
                let caller = request.messages[..index]
                    .iter()
                    .rev()
                    .find(|m| !matches!(m, ChatMessage::Tool { .. }));
                matches!(caller, Some(ChatMessage::Assistant { tool_calls, .. })
                    if tool_calls.iter().any(|call| call.id == *tool_call_id))
            }
            _ => false,
        };
        if !allowed || parts.is_empty() {
            return Err(invalid());
        }
        ContentPart::validate(parts, message.text()).map_err(|_| invalid())?;
    }
    let files = context
        .parts
        .values()
        .flatten()
        .filter_map(ContentPart::as_file);
    validate_files(files).map_err(|_| invalid())
}

/// Inline the bytes after role selection. No URL or provider ID is accepted in lieu of a read.
pub(crate) async fn encode(
    context: &ModelToolContext,
    file: &FileRef,
    data_url: bool,
) -> Result<String, ModelError> {
    if !matches!(
        file.mime_type.as_str(),
        "application/pdf" | "image/png" | "image/jpeg" | "image/webp"
    ) {
        return Err(ModelError::Config(
            "unsupported file type, expected PDF, PNG, JPEG or WebP".into(),
        ));
    }
    let bytes = context.read_file(file).await?;
    let valid = if file.mime_type == "application/pdf" {
        bytes.starts_with(b"%PDF-")
    } else {
        image_extension(&file.mime_type, &bytes).is_some()
    };
    if !valid {
        return Err(ModelError::Config(
            "model file does not match its media type".into(),
        ));
    }
    let mut data = if data_url {
        format!("data:{};base64,", file.mime_type)
    } else {
        String::new()
    };
    STANDARD.encode_string(&bytes, &mut data);
    Ok(data)
}

#[derive(Clone)]
enum Source {
    Image {
        mime: String,
        extension: &'static str,
        bytes: Vec<u8>,
    },
    #[cfg(feature = "openai-responses")]
    Citation {
        provider: String,
        file_id: String,
        container_id: Option<String>,
        name: String,
    },
}

/// Hold the suffix following the first file until a successful terminal frame.
/// A missing finish, malformed trailing usage or filter must never publish a file.
#[derive(Default, Clone)]
pub(crate) struct Output {
    files: Vec<(usize, Source)>,
    suffix: Vec<ModelEvent>,
    suffix_bytes: usize,
    image_bytes: usize,
}

fn oversized() -> ModelError {
    ModelError::Protocol("model file output exceeds its limits".into())
}

impl Output {
    pub(crate) fn pending(&self) -> bool {
        !self.files.is_empty()
    }

    pub(crate) fn image(
        &mut self,
        mime: &str,
        data: &str,
        position: usize,
    ) -> Result<(), ModelError> {
        let remaining = MAX_FILE_BYTES.min(MAX_FILE_TOTAL - self.image_bytes);
        if self.files.len() >= MAX_FILE_COUNT || data.len() > remaining.div_ceil(3) * 4 {
            return Err(oversized());
        }
        let bytes = STANDARD
            .decode(data)
            .map_err(|_| ModelError::Protocol("invalid image data".into()))?;
        if bytes.len() > remaining {
            return Err(oversized());
        }
        let extension = image_extension(mime, &bytes)
            .ok_or_else(|| ModelError::Protocol("unsupported or invalid image data".into()))?;
        self.image_bytes += bytes.len();
        self.files.push((
            self.suffix.len() + position,
            Source::Image {
                mime: mime.to_owned(),
                extension,
                bytes,
            },
        ));
        Ok(())
    }

    #[cfg(feature = "openai-responses")]
    pub(crate) fn citation(
        &mut self,
        provider: &str,
        file_id: String,
        container_id: Option<String>,
        name: String,
        position: usize,
    ) -> Result<(), ModelError> {
        let valid_id = |s: &str| {
            !s.is_empty()
                && s.len() <= 256
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        };
        if !valid_id(&file_id)
            || container_id.as_deref().is_some_and(|id| !valid_id(id))
            || FileRef::validate_metadata(&name, "application/octet-stream").is_err()
        {
            return Err(ModelError::Protocol(
                "invalid Responses file reference".into(),
            ));
        }
        if self.files.iter().any(|(_, source)| {
            matches!(source, Source::Citation { file_id: id, container_id: container, .. }
                if id == &file_id && container == &container_id)
        }) {
            return Ok(());
        }
        if self.files.len() >= MAX_FILE_COUNT {
            return Err(oversized());
        }
        self.files.push((
            self.suffix.len() + position,
            Source::Citation {
                provider: provider.to_owned(),
                file_id,
                container_id,
                name,
            },
        ));
        Ok(())
    }

    pub(crate) fn defer(&mut self, events: &mut Vec<ModelEvent>) -> Result<(), ModelError> {
        if self.pending() {
            for event in events.iter() {
                self.suffix_bytes += std::mem::size_of::<ModelEvent>()
                    + match event {
                        ModelEvent::Reasoning(s) | ModelEvent::Text(s) => s.len(),
                        ModelEvent::Usage(_) => 0,
                        _ => {
                            return Err(ModelError::Protocol(
                                "cannot replay files with tool calls".into(),
                            ));
                        }
                    };
                if self.suffix_bytes > MAX_PAYLOAD_BYTES {
                    return Err(oversized());
                }
            }
            self.suffix.append(events);
        }
        Ok(())
    }

    pub(crate) async fn complete(
        self,
        context: &ModelToolContext,
        reason: &FinishReason,
    ) -> Result<Vec<ModelEvent>, ModelError> {
        let mut suffix = self.suffix;
        if *reason != FinishReason::Stop {
            return Ok(suffix);
        }
        let mut saved = Vec::new();
        for (index, (position, file)) in self.files.into_iter().enumerate() {
            let ordinal = u32::try_from(index).map_err(|_| oversized())?;
            let reference = match file {
                Source::Image {
                    mime,
                    extension,
                    bytes,
                } => {
                    let name = format!("image-{}.{extension}", ordinal + 1);
                    context.save_file(ordinal, &name, &mime, bytes).await?
                }
                #[cfg(feature = "openai-responses")]
                Source::Citation {
                    provider,
                    file_id,
                    container_id,
                    name,
                } => {
                    context
                        .import_file(ordinal, &provider, &file_id, container_id.as_deref(), &name)
                        .await?
                }
            };
            saved.push(reference.clone());
            suffix.insert(index + position, ModelEvent::File(reference));
        }
        validate_files(&saved).map_err(|_| oversized())?;
        Ok(suffix)
    }
}
