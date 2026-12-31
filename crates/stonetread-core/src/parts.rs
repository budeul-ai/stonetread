//! Ordered text and versioned, host-owned file references.

use serde::{Deserialize, Deserializer, Serialize, de};

use crate::{Error, MAX_ID_LEN, Result};

/// Maximum bytes in one file. The host must also check the bytes it reads.
pub const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum bytes of files in a model request, counting repeated parts.
pub const MAX_FILE_TOTAL: usize = 32 * 1024 * 1024;
/// Maximum number of file parts in a model request.
pub const MAX_FILE_COUNT: usize = 16;

/// A supported image extension if the declared type agrees with the file
/// signature. This checks the header only. Decoding remains the host's job.
#[must_use]
pub fn image_extension(mime_type: &str, bytes: &[u8]) -> Option<&'static str> {
    match mime_type {
        "image/png" if bytes.starts_with(b"\x89PNG\r\n\x1a\n") => Some("png"),
        "image/jpeg" if bytes.starts_with(b"\xff\xd8\xff") => Some("jpg"),
        "image/webp" if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") => {
            Some("webp")
        }
        _ => None,
    }
}

/// A pinned edition of an object in the application's private store.
///
/// The host assigns a fresh, non-secret ID for each new object, even if it
/// reuses a deleted object's name. Recheck access before resolving, displaying
/// or downloading this edition. The reference itself grants no access.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct FileRef {
    /// Opaque object ID, independent of the display name.
    pub id: String,
    /// Exact revision. Zero also denotes a specific edition.
    pub revision: u32,
    /// Display name without a path.
    pub name: String,
    /// Media type and subtype without parameters.
    pub mime_type: String,
    /// Size of the original in bytes.
    pub size: u64,
}

impl FileRef {
    /// Build a reference after the application has selected a specific edition.
    pub fn new(
        id: impl Into<String>,
        revision: u32,
        name: impl Into<String>,
        mime_type: impl Into<String>,
        size: u64,
    ) -> Result<Self> {
        let file = Self {
            id: id.into(),
            revision,
            name: name.into(),
            mime_type: mime_type.into(),
            size,
        };
        file.validate()?;
        Ok(file)
    }

    /// Check the non-secret ID, metadata and declared size. This performs no I/O.
    pub fn validate(&self) -> Result<()> {
        Self::validate_id(&self.id)?;
        if self.size > MAX_FILE_BYTES as u64 {
            return Err(Error::invalid_argument("the file exceeds the byte limit"));
        }
        Self::validate_metadata(&self.name, &self.mime_type)
    }

    /// Check an opaque ID before asking the host to resolve it.
    pub fn validate_id(id: &str) -> Result<()> {
        if matches!(id, "" | "." | "..")
            || id.len() > MAX_ID_LEN
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
        {
            return Err(Error::invalid_argument(
                "a file needs an opaque object ID using ASCII letters, digits, '-', '_', '.' or ':'",
            ));
        }
        Ok(())
    }

    /// Check a display name and media type before saving any bytes. Errors
    /// intentionally omit the caller's values, which may contain a signed URL.
    pub fn validate_metadata(name: &str, mime_type: &str) -> Result<()> {
        if matches!(name, "" | "." | "..")
            || name.len() > 255
            || name.trim() != name
            || name.contains(['/', '\\', ':'])
            || name.chars().any(char::is_control)
        {
            return Err(Error::invalid_argument(
                "a file needs a display name of at most 255 bytes without a path or control characters",
            ));
        }
        if !mime_type
            .split_once('/')
            .is_some_and(|(kind, subtype)| media_token(kind) && media_token(subtype))
        {
            return Err(Error::invalid_argument(
                "a file needs a media type and subtype without parameters",
            ));
        }
        Ok(())
    }
}

fn media_token(value: &str) -> bool {
    value.len() <= 127
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#' | b'$' | b'&' | b'-' | b'^' | b'_' | b'.' | b'+'
                )
        })
}

impl<'de> Deserialize<'de> for FileRef {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Wire {
            id: String,
            revision: u32,
            name: String,
            mime_type: String,
            size: u64,
        }
        let wire = Wire::deserialize(d)?;
        Self::new(wire.id, wire.revision, wire.name, wire.mime_type, wire.size)
            .map_err(de::Error::custom)
    }
}

/// Check the files selected together for one message or model call.
pub fn validate_files<'a>(files: impl IntoIterator<Item = &'a FileRef>) -> Result<()> {
    let mut total = 0;
    for (index, file) in files.into_iter().enumerate() {
        if index >= MAX_FILE_COUNT {
            return Err(Error::invalid_argument("too many file attachments"));
        }
        file.validate()?;
        total += file.size;
        if total > MAX_FILE_TOTAL as u64 {
            return Err(Error::invalid_argument(
                "the files exceed the total byte limit",
            ));
        }
    }
    Ok(())
}

/// A piece of a message in its original order. File data lives with the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum ContentPart {
    /// Text, including any separators the author wrote.
    Text(String),
    /// The selected file edition.
    File(FileRef),
}

impl ContentPart {
    /// Validate the ordered parts and their text projection. An empty slice
    /// means the message was supplied as plain text.
    pub fn validate(parts: &[Self], text: &str) -> Result<()> {
        crate::limits::check_payload_text("a message's content", text)?;
        if parts.is_empty() {
            return Ok(());
        }
        let remaining = parts
            .iter()
            .filter_map(Self::as_text)
            .try_fold(text, str::strip_prefix);
        if remaining != Some("") {
            return Err(Error::invalid_argument(
                "the message text must match its ordered text parts",
            ));
        }
        validate_files(parts.iter().filter_map(Self::as_file))?;
        crate::limits::check_json_size("a message's parts", &parts)
    }

    /// The text, if any.
    #[must_use]
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            Self::File(_) => None,
        }
    }

    /// The file reference, if any.
    #[must_use]
    pub fn as_file(&self) -> Option<&FileRef> {
        match self {
            Self::File(file) => Some(file),
            Self::Text(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn image_headers_must_match_the_selected_media_type() {
        for (mime, content, extension) in [
            ("image/png", b"\x89PNG\r\n\x1a\n".as_slice(), "png"),
            ("image/jpeg", b"\xff\xd8\xff", "jpg"),
            ("image/webp", b"RIFF\0\0\0\0WEBP", "webp"),
        ] {
            assert_eq!(image_extension(mime, content), Some(extension));
            assert_eq!(image_extension(mime, &content[1..]), None);
            assert_eq!(image_extension("image/svg+xml", content), None);
        }
        assert_eq!(image_extension("image/png", b"\xff\xd8\xff"), None);
        assert_eq!(image_extension("image/webp", b"RIFF"), None);
    }

    #[test]
    fn a_reference_pins_the_exact_edition_without_inline_payloads() {
        let file = FileRef::new("obj:2-a", 0, "분석 결과.json", "application/ld+json", 0).unwrap();
        let mut wire = json!({
            "id":"obj:2-a", "revision":0, "name":"분석 결과.json",
            "mime_type":"application/ld+json", "size":0
        });
        assert_eq!(serde_json::to_value(&file).unwrap(), wire);
        assert_eq!(
            serde_json::from_value::<FileRef>(wire.clone()).unwrap(),
            file
        );
        wire["data"] = json!("inline");
        assert!(serde_json::from_value::<FileRef>(wire.clone()).is_err());
        wire.as_object_mut().unwrap().remove("data");
        wire.as_object_mut().unwrap().remove("revision");
        assert!(serde_json::from_value::<FileRef>(wire).is_err());
    }

    #[test]
    fn invalid_reference_metadata_is_rejected_without_echoing_values() {
        let url = "https://example.test/file?token=sensitive";
        for id in [
            "",
            ".",
            "..",
            "a/b",
            "a b",
            url,
            "data:image/png;base64,AA==",
            &"a".repeat(MAX_ID_LEN + 1),
        ] {
            let err = FileRef::validate_id(id).unwrap_err();
            assert!(!err.message().contains("sensitive"));
        }
        for name in [
            "",
            ".",
            "..",
            " file",
            "file ",
            "a/b",
            "a\\b",
            "\r\n",
            "a\0b",
            url,
            &"x".repeat(256),
        ] {
            let err = FileRef::validate_metadata(name, "text/csv").unwrap_err();
            assert!(!err.message().contains("sensitive"));
        }
        for mime in [
            "",
            "image",
            "/png",
            "image/",
            "image/*",
            "a/b/c",
            "text/csv; charset=utf-8",
            url,
        ] {
            let err = FileRef::validate_metadata("file", mime).unwrap_err();
            assert!(!err.message().contains("sensitive"));
        }
        let mut file = FileRef::new("a", 1, "test.csv", "text/csv", 10).unwrap();
        file.id = url.into();
        let err = serde_json::from_value::<FileRef>(json!(file)).unwrap_err();
        assert!(!err.to_string().contains("sensitive"));
    }

    #[test]
    fn byte_and_count_limits_include_every_occurrence() {
        let mut file = FileRef::new(
            "doc",
            1,
            "doc.pdf",
            "application/pdf",
            MAX_FILE_BYTES as u64,
        )
        .unwrap();
        let small = FileRef::new("one", 1, "a.bin", "application/octet-stream", 1).unwrap();
        validate_files([&file, &file]).unwrap();
        assert!(validate_files([&file, &file, &small]).is_err());
        validate_files([&small; MAX_FILE_COUNT]).unwrap();
        assert!(validate_files([&small; MAX_FILE_COUNT + 1]).is_err());
        file.size += 1;
        assert!(file.validate().is_err());
        file.size = u64::MAX;
        assert!(validate_files([&small, &file]).is_err());
    }

    #[test]
    fn escaped_parts_respect_the_stored_json_limit() {
        let text = "\u{0000}".repeat(crate::limits::MAX_PAYLOAD_BYTES / 6);
        ContentPart::validate(&[], &text).unwrap();
        assert!(ContentPart::validate(&[ContentPart::Text(text.clone())], &text).is_err());
    }
}
