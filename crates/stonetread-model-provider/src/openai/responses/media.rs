//! Translate inline inputs, and accept only authoritative terminal file outputs.

use std::collections::BTreeMap;

use async_openai::types::responses::{self as wire, Annotation, InputContent, OutputItem};
use sha2::{Digest, Sha256};
use stonetread_core::{
    ContentPart, MAX_FILE_COUNT,
    model::{ModelError, ModelToolContext},
};

use crate::files::{Output, encode};

pub(super) async fn input(
    context: &ModelToolContext,
    parts: &[ContentPart],
) -> Result<Vec<InputContent>, ModelError> {
    let mut values = Vec::with_capacity(parts.len());
    for part in parts {
        values.push(match part {
            ContentPart::Text(text) => InputContent::InputText(wire::InputTextContent {
                text: text.clone(),
                ..Default::default()
            }),
            ContentPart::File(file) => {
                let url = encode(context, file, true).await?;
                if file.mime_type == "application/pdf" {
                    InputContent::InputFile(wire::InputFileContent {
                        filename: Some(file.name.clone()),
                        file_data: Some(url),
                        ..Default::default()
                    })
                } else {
                    InputContent::InputImage(wire::InputImageContent {
                        image_url: Some(url),
                        ..Default::default()
                    })
                }
            }
        });
    }
    Ok(values)
}

fn invalid() -> ModelError {
    ModelError::Protocol("invalid or incomplete Responses file output".into())
}

#[derive(Clone, Default)]
pub(super) struct Media {
    provider: String,
    pub context: ModelToolContext,
    enabled: bool,
    pub files: Output,
    first_message: Option<u32>,
    // Never hold an entire base64 preview in addition to the final image.
    announced: BTreeMap<u32, (String, Option<[u8; 32]>)>,
}

impl Media {
    pub fn new(provider: &str, context: ModelToolContext, enabled: bool) -> Self {
        Self {
            provider: provider.into(),
            context,
            enabled,
            ..Self::default()
        }
    }

    pub fn start_message(&mut self, index: u32) {
        self.first_message.get_or_insert(index);
    }

    /// Earlier parts can gain citations in the terminal snapshot. Stream
    /// the first part, then merge any later text in authoritative order.
    pub fn defer_text(&mut self, index: u32, part: u32) -> bool {
        self.start_message(index);
        self.context.has_file_store()
            && (part != 0
                || self.first_message != Some(index)
                || self.announced.range(..index).next().is_some())
    }

    pub fn announce(
        &mut self,
        index: u32,
        image: &wire::ImageGenToolCall,
    ) -> Result<(), ModelError> {
        if !self.enabled || image.id.is_empty() || image.id.len() > 256 {
            return Err(invalid());
        }
        let hash = image
            .result
            .as_ref()
            .map(|result| Sha256::digest(result).into());
        let (id, previous) = self
            .announced
            .entry(index)
            .or_insert_with(|| (image.id.clone(), None));
        if id != &image.id || (previous.is_some() && *previous != hash) {
            return Err(invalid());
        }
        *previous = hash;
        if self.announced.len() > MAX_FILE_COUNT {
            return Err(invalid());
        }
        Ok(())
    }

    pub fn check(&self, output: &[OutputItem]) -> Result<(), ModelError> {
        for (&index, (id, hash)) in &self.announced {
            let Some(OutputItem::ImageGenerationCall(image)) = output.get(index as usize) else {
                return Err(invalid());
            };
            if image.id != *id
                || hash.is_some_and(|h| {
                    image
                        .result
                        .as_ref()
                        .is_none_or(|data| <[u8; 32]>::from(Sha256::digest(data)) != h)
                })
            {
                return Err(invalid());
            }
        }
        Ok(())
    }

    pub fn image(&mut self, image: wire::ImageGenToolCall, at: usize) -> Result<(), ModelError> {
        if !self.enabled
            || image.error.is_some()
            || image.status != wire::ImageGenToolCallStatus::Completed
        {
            return Err(invalid());
        }
        let mime = match image.output_format.unwrap_or_default() {
            wire::ImageGenToolOutputFormat::Png => "image/png",
            wire::ImageGenToolOutputFormat::Webp => "image/webp",
            wire::ImageGenToolOutputFormat::Jpeg => "image/jpeg",
        };
        self.files
            .image(mime, image.result.as_deref().ok_or_else(invalid)?, at)
    }

    pub fn citations(&mut self, annotations: &[Annotation], at: usize) -> Result<(), ModelError> {
        for item in annotations {
            if matches!(item, Annotation::UrlCitation(_)) {
                continue;
            }
            // async-openai keeps citation fields private. Read only its typed
            // file annotations. Never treat a URL or model text as a file ID.
            let fields = serde_json::to_value(item).map_err(|_| invalid())?;
            self.files.citation(
                &self.provider,
                fields["file_id"].as_str().ok_or_else(invalid)?.to_owned(),
                fields["container_id"].as_str().map(str::to_owned),
                fields["filename"].as_str().unwrap_or("file.bin").to_owned(),
                at,
            )?;
        }
        Ok(())
    }
}
