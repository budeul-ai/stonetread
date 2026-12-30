//! Skills: Markdown that says how to do a kind of work, in the Agent Skills format
//! (`SKILL.md`), attached to an agent (skills-and-toolsets.md "스킬"; api.md "스킬").
//!
//! The model sees only the list in its instructions and reads a body and its files with two
//! tools when it needs them. A skill made from a directory is read and checked once, when it
//! is made; a lazy skill fetches its body each time it is read.

use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::io::Read as _;
use std::path::{Component, Path};
use std::sync::Arc;

use futures::future::{BoxFuture, FutureExt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yaml_rust2::{Yaml, YamlLoader};

use crate::error::{Error, Result};
use crate::{Approval, Ask, JsonObject};

/// The most bytes of a skill's body (skills-and-toolsets.md "스킬이란", hcx-adk's value).
const MAX_BODY_BYTES: usize = 256 * 1024;
/// The most bytes of one of a skill's files.
const MAX_FILE_BYTES: usize = 256 * 1024;
/// The longest skill name, in characters.
const MAX_NAME_CHARS: usize = 64;
/// The longest description, in characters.
const MAX_DESCRIPTION_CHARS: usize = 1024;

type LoaderFn = dyn Fn() -> BoxFuture<'static, std::result::Result<String, String>> + Send + Sync;

/// A skill: a name, a description, a body and possibly files. Cheap to clone.
#[derive(Clone)]
pub struct Skill {
    name: String,
    description: String,
    source: Source,
    access: Access,
    preload: bool,
    tool_refs: Vec<String>,
    /// The front matter's keys other than `name` and `description`, preserved as supplied.
    front_matter: Arc<JsonObject>,
}

#[derive(Clone, Default)]
struct Access {
    approval: Option<Approval>,
    pin_content: bool,
    revision: Option<String>,
}

#[derive(Clone)]
enum Source {
    /// Made in code or read from a directory: the content is known.
    Read(Arc<ReadContent>),
    /// The body is fetched when it is read.
    Lazy(Arc<LoaderFn>),
}

struct ReadContent {
    body: String,
    /// Sorted by path.
    files: Vec<SkillFile>,
    fingerprint: String,
}

/// Loads immediate child directories containing `SKILL.md`, in directory-name order.
/// Hides dot directories and skips symlinked children. A malformed skill fails the collection.
pub fn load_skills_from_dir(path: impl AsRef<Path>) -> Result<Vec<Skill>> {
    let root = path.as_ref();
    let io = |error: std::io::Error| {
        Error::invalid_argument(format!(
            "cannot discover skills under `{}`: {error}",
            root.display()
        ))
    };
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(root).map_err(io)? {
        let entry = entry.map_err(io)?;
        if entry.file_name().as_encoded_bytes().starts_with(b".")
            || !entry.file_type().map_err(io)?.is_dir()
        {
            continue;
        }
        let dir = entry.path();
        match std::fs::symlink_metadata(dir.join("SKILL.md")) {
            Ok(_) => paths.push(dir),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io(error)),
        }
    }
    paths.sort();
    paths.into_iter().map(Skill::from_dir).collect()
}

impl Skill {
    /// Starts a skill made in code, by its name. It has no files.
    pub fn builder(name: impl Into<String>) -> SkillBuilder {
        SkillBuilder {
            name: name.into(),
            description: String::new(),
            body: BuilderBody::Known(String::new()),
            access: Access::default(),
            tool_refs: Vec::new(),
        }
    }

    /// Reads and checks `SKILL.md` and the text files under the directory. Anything that
    /// breaks a rule refuses the whole skill (`INVALID_ARGUMENT`, the message says which).
    ///
    /// Links are not followed and are not listed, nor is a file or directory whose name
    /// starts with `.`. A file that is not valid UTF-8 is not text and is not listed. Files under `scripts/` are listed like any text file and never run.
    pub fn from_dir(path: impl AsRef<Path>) -> Result<Self> {
        let root = path.as_ref();
        let refuse = |rule: String| {
            Error::invalid_argument(format!(
                "the skill at `{}` is refused: {rule}",
                root.display()
            ))
        };
        let canonical_root = std::fs::canonicalize(root)
            .map_err(|error| refuse(format!("its directory cannot be read: {error}")))?;
        if !canonical_root.is_dir() {
            return Err(refuse("it is not a directory".into()));
        }
        let dir_name = root
            .file_name()
            .or_else(|| canonical_root.file_name())
            .and_then(|name| name.to_str())
            .ok_or_else(|| refuse("its directory has no name".into()))?
            .to_owned();

        let skill_md = root.join("SKILL.md");
        match std::fs::symlink_metadata(&skill_md) {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => return Err(refuse("`SKILL.md` must be a file, not a link".into())),
            Err(_) => return Err(refuse("it has no `SKILL.md`".into())),
        }
        let text = std::fs::read_to_string(&skill_md)
            .map_err(|error| refuse(format!("`SKILL.md` cannot be read as text: {error}")))?;
        let document = read_skill_md(&text).map_err(refuse)?;
        if document.name != dir_name {
            return Err(refuse(format!(
                "its name `{}` is not the name of its directory, `{dir_name}`",
                document.name
            )));
        }
        let mut files = Vec::new();
        collect_files(root, &canonical_root, root, &mut files).map_err(refuse)?;
        Self::from_parts(document, files, refuse)
    }

    /// Load a static `SKILL.md` and its UTF-8 attachments without accessing the filesystem.
    ///
    /// This uses the same parser, tool references and content fingerprint as [`Self::from_dir`].
    /// Supply the Markdown separately. Each file needs a unique relative path with `/` separators.
    /// Hidden components, directory traversal, a file used as a directory and a second `SKILL.md`
    /// are refused. The body and each file may contain at most 256 KiB.
    pub fn from_document(
        markdown: &str,
        files: impl IntoIterator<Item = SkillFile>,
    ) -> Result<Self> {
        let document = read_skill_md(markdown).map_err(Error::invalid_argument)?;
        let files: Vec<_> = files.into_iter().collect();
        let mut paths = BTreeSet::new();
        for file in &files {
            let path = file.path.as_str();
            if path.contains(['\\', ':'])
                || path.chars().any(char::is_control)
                || path
                    .split('/')
                    .any(|part| part.is_empty() || part.starts_with('.'))
                || path
                    .split('/')
                    .next()
                    .is_some_and(|part| part.eq_ignore_ascii_case("SKILL.md"))
                || !paths.insert(path)
            {
                return Err(Error::invalid_argument(
                    "invalid or duplicate skill file path",
                ));
            }
            if file.text.len() > MAX_FILE_BYTES {
                return Err(Error::invalid_argument(format!(
                    "skill file is over {MAX_FILE_BYTES} bytes"
                )));
            }
        }
        // One prefix lookup per file, even for deeply nested paths.
        for path in &paths {
            let prefix = format!("{path}/");
            if paths
                .range(prefix.as_str()..)
                .next()
                .is_some_and(|other| other.starts_with(&prefix))
            {
                return Err(Error::invalid_argument(
                    "a skill file cannot also be a directory",
                ));
            }
        }
        Self::from_parts(document, files, Error::invalid_argument)
    }

    /// Register this skill under another valid name, keeping its content, files and policy.
    /// Approval keys derived from the skill name use the new name.
    pub fn with_name(mut self, name: impl Into<String>) -> Result<Self> {
        self.name = name.into();
        self.validate()?;
        Ok(self)
    }

    fn from_parts(
        document: SkillMd,
        mut files: Vec<SkillFile>,
        refuse: impl Fn(String) -> Error,
    ) -> Result<Self> {
        let SkillMd {
            name,
            description,
            body,
            front_matter,
        } = document;
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let fingerprint = fingerprint(&body, &files);
        let tool_refs = match front_matter
            .get("metadata")
            .and_then(|metadata| metadata.get("adk_additional_tools"))
        {
            Some(names) => serde_json::from_value::<Vec<String>>(names.clone()).map_err(|_| {
                refuse("`metadata.adk_additional_tools` must be a list of tool names".to_owned())
            })?,
            None => Vec::new(),
        };
        let skill = Self {
            name,
            description,
            source: Source::Read(Arc::new(ReadContent {
                body,
                files,
                fingerprint,
            })),
            preload: false,
            access: Access::default(),
            tool_refs: distinct_tool_refs(tool_refs),
            front_matter: Arc::new(front_matter),
        };
        skill
            .validate()
            .map_err(|error| refuse(error.message().to_owned()))?;
        Ok(skill)
    }

    /// Require approval when the model reads this skill.
    #[must_use]
    pub fn approval(mut self, approval: Approval) -> Self {
        self.access.approval = Some(approval);
        self
    }

    /// Scope reusable grants to this exact version of a static skill.
    #[must_use]
    pub fn pin_content(mut self) -> Self {
        self.access.pin_content = true;
        self
    }

    /// Immutable application version fetched by a lazy loader.
    #[must_use]
    pub fn revision(mut self, id: impl Into<String>) -> Self {
        self.access.revision = Some(id.into());
        self
    }

    /// The loader's declared version. The application binds this to the actual fetch.
    #[must_use]
    pub fn revision_id(&self) -> Option<&str> {
        self.access.revision.as_deref()
    }

    /// Resolve the public name and optional content pin in one place for both
    /// the inventory and the engine. No loader is run to construct a question.
    #[doc(hidden)]
    #[must_use]
    pub fn read_approval(&self) -> Option<Ask> {
        let policy = self.access.approval.as_ref()?;
        let mut ask = policy.ask(
            &format!("skill.{}", self.name()),
            || {
                format!(
                    "Read skill {}? {}",
                    self.name(),
                    crate::tool::first_paragraph(self.description())
                )
            },
            |_| None,
        );
        if self.access.pin_content
            && let Some(offer) = &mut ask.remember
            && let Some(digest) = self.fingerprint()
        {
            let hash = digest.strip_prefix("v2:").unwrap_or(digest);
            offer.key.push(':');
            offer.key.push_str(&hash[..32]);
        }
        Some(ask)
    }

    /// The declaration is distinct from the content fingerprint. Even an
    /// unpinned one-off answer must refer to the version originally requested.
    #[doc(hidden)]
    pub fn approval_fingerprint(&self) -> Result<Option<String>> {
        let Some(policy) = self.access.approval.as_ref() else {
            return Ok(None);
        };
        let encoded = serde_json::to_vec(&(policy, self.access.pin_content))
            .map_err(|_| Error::invalid_argument("cannot serialize skill approval"))?;
        Ok(Some(hex::encode(Sha256::digest(encoded))))
    }

    fn check_access(&self) -> Result<()> {
        if let Some(revision) = self.revision_id()
            && (!self.is_lazy() || revision.trim().is_empty())
        {
            return Err(Error::invalid_argument(
                "revision needs a lazy skill and a non-empty ID",
            ));
        }
        if let Some(policy) = &self.access.approval {
            if self.is_preloaded() {
                return Err(Error::invalid_argument(
                    "a preloaded skill cannot require approval",
                ));
            }
            if self.is_lazy() && self.revision_id().is_none() {
                return Err(Error::invalid_argument(
                    "a lazy skill requiring approval needs a revision",
                ));
            }
            policy.check_schema(Some(&serde_json::Value::Null))?;
        }
        if self.access.pin_content {
            if self.is_lazy() {
                return Err(Error::invalid_argument(
                    "pin_content requires a static skill",
                ));
            }
            let Some(offer) = self.read_approval().and_then(|ask| ask.remember) else {
                return Err(Error::invalid_argument(
                    "pin_content requires a remembered approval",
                ));
            };
            crate::check_grant_key(&offer.key)?;
        }
        Ok(())
    }

    /// The body goes into the instructions and the skill leaves the list. Not on a lazy skill:
    /// `Agent::build()` refuses that.
    #[must_use]
    pub fn preload(mut self) -> Self {
        self.preload = true;
        self
    }

    /// The name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The description: what the model reads in the list.
    #[must_use]
    pub fn description(&self) -> &str {
        &self.description
    }

    /// Additional front matter as supplied, including any `metadata.adk_additional_tools`.
    /// Empty for a skill made in code. The `allowed-tools` field is informational.
    #[must_use]
    pub fn front_matter(&self) -> &JsonObject {
        &self.front_matter
    }

    /// Names selected from the agent's skill-only tools, including `toolset__member` names.
    #[must_use]
    pub fn tool_refs(&self) -> &[String] {
        &self.tool_refs
    }

    /// Whether the body goes into the instructions.
    #[must_use]
    pub fn is_preloaded(&self) -> bool {
        self.preload
    }

    /// Whether the body is fetched when it is read.
    pub(crate) fn is_lazy(&self) -> bool {
        matches!(self.source, Source::Lazy(_))
    }

    /// The runtime can offer file reads without invoking a lazy body loader.
    #[doc(hidden)]
    #[must_use]
    pub fn has_files(&self) -> bool {
        matches!(&self.source, Source::Read(content) if !content.files.is_empty())
    }

    /// The fingerprint of the content as it was read. `None` for a lazy skill, whose
    /// fingerprint is known only once [`load`](Self::load) fetched the body.
    #[must_use]
    pub fn fingerprint(&self) -> Option<&str> {
        match &self.source {
            Source::Read(content) => Some(&content.fingerprint),
            Source::Lazy(_) => None,
        }
    }

    /// The body, the paths of the readable text files, and the fingerprint of this version.
    /// The error is a message for the model to read.
    pub fn load(&self) -> BoxFuture<'_, std::result::Result<SkillContent, String>> {
        match &self.source {
            Source::Read(content) => futures::future::ready(Ok(SkillContent {
                body: content.body.clone(),
                files: content.files.iter().map(|file| file.path.clone()).collect(),
                fingerprint: content.fingerprint.clone(),
            }))
            .boxed(),
            Source::Lazy(loader) => {
                let loading = loader();
                async move {
                    let body = loading.await?;
                    if body.len() > MAX_BODY_BYTES {
                        return Err(format!("the skill's body is over {MAX_BODY_BYTES} bytes"));
                    }
                    let fingerprint = fingerprint(&body, &[]);
                    Ok(SkillContent {
                        body,
                        files: Vec::new(),
                        fingerprint,
                    })
                }
                .boxed()
            }
        }
    }

    /// One text file by a path listed in [`SkillContent::files`]. Looked up in the list made
    /// when the skill was read: a model's path never reaches the file system.
    #[must_use]
    pub fn file(&self, path: &str) -> Option<&SkillFile> {
        match &self.source {
            Source::Read(content) => content
                .files
                .binary_search_by(|file| file.path.as_str().cmp(path))
                .ok()
                .map(|index| &content.files[index]),
            Source::Lazy(_) => None,
        }
    }

    /// Checks the name (lowercase ASCII letters, digits and hyphens, 1 to 64), the description
    /// (not empty, at most 1,024 characters) and a known body (at most 256 KiB).
    /// `INVALID_ARGUMENT` otherwise.
    pub fn validate(&self) -> Result<()> {
        let name_fits = !self.name.is_empty() && self.name.chars().count() <= MAX_NAME_CHARS;
        let name_chars = self
            .name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
        if !(name_fits && name_chars) {
            return Err(Error::invalid_argument(format!(
                "skill name `{}` must be 1 to 64 lowercase letters, digits and hyphens",
                self.name
            )));
        }
        if self.description.trim().is_empty() {
            return Err(Error::invalid_argument(format!(
                "skill `{}` needs a description",
                self.name
            )));
        }
        if self.description.chars().count() > MAX_DESCRIPTION_CHARS {
            return Err(Error::invalid_argument(format!(
                "the description of skill `{}` is over {MAX_DESCRIPTION_CHARS} characters",
                self.name
            )));
        }
        self.check_access()?;
        for name in &self.tool_refs {
            crate::limits::check_tool_name(name)?;
        }
        if let Source::Read(content) = &self.source {
            if content.body.trim().is_empty() {
                return Err(Error::invalid_argument(format!(
                    "skill `{}` needs a body",
                    self.name
                )));
            }
            if content.body.len() > MAX_BODY_BYTES {
                return Err(Error::invalid_argument(format!(
                    "the body of skill `{}` is over {MAX_BODY_BYTES} bytes",
                    self.name
                )));
            }
        }
        Ok(())
    }
}

/// Builds a [`Skill`] made in code. Without `.description(..)` the description is empty, and
/// without `.body(..)` or `.loader(..)` the body is empty; `Agent::build()` refuses either.
#[derive(Clone)]
pub struct SkillBuilder {
    name: String,
    description: String,
    body: BuilderBody,
    access: Access,
    tool_refs: Vec<String>,
}

/// The body a [`SkillBuilder`] was given: known now, or fetched when it is read.
#[derive(Clone)]
enum BuilderBody {
    Known(String),
    Loader(Arc<LoaderFn>),
}

impl SkillBuilder {
    /// Require approval when the model reads this skill.
    #[must_use]
    pub fn approval(mut self, approval: Approval) -> Self {
        self.access.approval = Some(approval);
        self
    }

    /// Scope reusable grants to this exact version of a static skill.
    #[must_use]
    pub fn pin_content(mut self) -> Self {
        self.access.pin_content = true;
        self
    }

    /// Immutable application version fetched by a lazy loader.
    #[must_use]
    pub fn revision(mut self, id: impl Into<String>) -> Self {
        self.access.revision = Some(id.into());
        self
    }

    /// Selects tools from the agent's skill-only candidates when this skill is active.
    /// Remote members use their model-facing names, such as `calendar__next_slot`.
    #[must_use]
    pub fn tool_refs(mut self, names: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.tool_refs.extend(names.into_iter().map(Into::into));
        self
    }

    /// What the model reads in the list of skills.
    #[must_use]
    pub fn description(mut self, text: impl Into<String>) -> Self {
        self.description = text.into();
        self
    }

    /// The instructions, known now. Replaces a loader given before.
    #[must_use]
    pub fn body(mut self, text: impl Into<String>) -> Self {
        self.body = BuilderBody::Known(text.into());
        self
    }

    /// The instructions are fetched by `loader` each time the skill is read, from the
    /// application's own store. Replaces a body given before.
    #[must_use]
    pub fn loader<F, Fut, E>(mut self, loader: F) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = std::result::Result<String, E>> + Send + 'static,
        E: fmt::Display,
    {
        let loader: Arc<LoaderFn> = Arc::new(move || {
            loader()
                .map(|loaded| loaded.map_err(|error| error.to_string()))
                .boxed()
        });
        self.body = BuilderBody::Loader(loader);
        self
    }

    /// The skill. Nothing is checked here: `Agent::build()` checks it with [`Skill::validate`].
    #[must_use]
    pub fn build(self) -> Skill {
        let source = match self.body {
            BuilderBody::Known(body) => {
                let fingerprint = fingerprint(&body, &[]);
                Source::Read(Arc::new(ReadContent {
                    body,
                    files: Vec::new(),
                    fingerprint,
                }))
            }
            BuilderBody::Loader(loader) => Source::Lazy(loader),
        };
        Skill {
            name: self.name,
            description: self.description,
            source,
            access: self.access,
            preload: false,
            tool_refs: distinct_tool_refs(self.tool_refs),
            front_matter: Arc::default(),
        }
    }
}

/// A skill selects a set of names. Keep the declaration order for introspection.
fn distinct_tool_refs(mut names: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    names.retain(|name| seen.insert(name.clone()));
    names
}

impl fmt::Debug for SkillBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SkillBuilder")
            .field("name", &self.name)
            .field("lazy", &matches!(self.body, BuilderBody::Loader(_)))
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for Skill {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Skill")
            .field("name", &self.name)
            .field("lazy", &self.is_lazy())
            .field("preload", &self.preload)
            .finish_non_exhaustive()
    }
}

/// One readable text file of a skill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillFile {
    /// The path inside the skill's directory, with `/` between parts
    /// (`references/format.md`).
    pub path: String,
    /// The text.
    pub text: String,
}

/// What `read_skill` returns: the body, the readable text files, and the fingerprint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillContent {
    /// The instructions.
    pub body: String,
    /// The paths of the readable text files, in order.
    pub files: Vec<String>,
    /// A SHA-256 content fingerprint, version-tagged for file-backed skills.
    pub fingerprint: String,
}

/// What a run's agent snapshot keeps of a skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillSnapshot {
    /// The name.
    pub name: String,
    /// The description.
    pub description: String,
    /// The fingerprint when the run started. `None`: a lazy skill not loaded yet.
    pub fingerprint: Option<String>,
    /// Static or per-load declaration identity for approval and restoration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_fingerprint: Option<String>,
    /// The application-assigned immutable revision, before fetching a lazy skill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// Whether a new load can supply different content.
    #[serde(default)]
    pub lazy: bool,
    /// Runtime policy can guard this skill even without a skill-level declaration.
    #[serde(default)]
    pub runtime_gate: bool,
    /// Whether its body was in the instructions.
    pub preloaded: bool,
    /// Exact model-facing names of local tools and individual toolset members selected by this skill.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// Toolset names explicitly bound by the application.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub toolsets: Vec<String>,
    /// First thread sequence at which this binding was active when this run began.
    /// Zero represents an explicit pick or preload. Successful reads in this run are durable tool results.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_from: Option<u64>,
    /// Run whose matching skill body and bound tool declarations authorized this continuation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_from: Option<crate::RunId>,
}

impl SkillSnapshot {
    /// A previously authorized version is required to read an attachment.
    #[must_use]
    pub fn guarded(&self) -> bool {
        self.approval_fingerprint.is_some() || self.runtime_gate
    }
}

/// A plain body without NUL has one unambiguous legacy encoding. File-backed
/// skills and NUL-containing bodies use length-delimited fields and a version tag.
fn fingerprint(body: &str, files: &[SkillFile]) -> String {
    let mut hasher = Sha256::new();
    let plain = files.is_empty() && !body.contains('\0');
    if plain {
        hasher.update(body.as_bytes());
    } else {
        let mut field = |text: &str| {
            hasher.update(
                u64::try_from(text.len())
                    .expect("a string length fits in u64")
                    .to_be_bytes(),
            );
            hasher.update(text.as_bytes());
        };
        field(body);
        for file in files {
            field(&file.path);
            field(&file.text);
        }
    }
    let hash = hex::encode(hasher.finalize());
    if plain { hash } else { format!("v2:{hash}") }
}

/// What a `SKILL.md` holds.
struct SkillMd {
    name: String,
    description: String,
    body: String,
    /// Keys other than `name` and `description`, including the original package metadata.
    front_matter: JsonObject,
}

/// Reads a `SKILL.md`: front matter between `---` lines, then the body.
fn read_skill_md(text: &str) -> std::result::Result<SkillMd, String> {
    let (front, body) = split_front_matter(text)
        .ok_or_else(|| "`SKILL.md` must start with front matter between `---` lines".to_owned())?;
    let docs = YamlLoader::load_from_str(front)
        .map_err(|error| format!("its front matter is not YAML: {error}"))?;
    let front = docs
        .first()
        .filter(|doc| doc.as_hash().is_some())
        .ok_or_else(|| "its front matter must be a mapping".to_owned())?;
    let field = |key: &str| match &front[key] {
        Yaml::String(value) => Ok(value.clone()),
        Yaml::BadValue => Err(format!("its front matter has no `{key}`")),
        _ => Err(format!("`{key}` in its front matter must be a string")),
    };
    let name = field("name")?;
    let description = field("description")?;
    let body = body.trim_start_matches(['\r', '\n']);
    if body.len() > MAX_BODY_BYTES {
        return Err(format!("its body is over {MAX_BODY_BYTES} bytes"));
    }
    let mut front_matter = JsonObject::new();
    if let Some(hash) = front.as_hash() {
        for (key, value) in hash {
            let Some(key) = yaml_key(key) else { continue };
            if key != "name" && key != "description" {
                front_matter.insert(key, yaml_to_json(value));
            }
        }
    }
    Ok(SkillMd {
        name,
        description,
        body: body.to_owned(),
        front_matter,
    })
}

/// A mapping key as a JSON key: a scalar's text. `None` for a key that is a list or a mapping.
fn yaml_key(key: &Yaml) -> Option<String> {
    match key {
        Yaml::String(text) | Yaml::Real(text) => Some(text.clone()),
        Yaml::Integer(number) => Some(number.to_string()),
        Yaml::Boolean(flag) => Some(flag.to_string()),
        Yaml::Null => Some("null".to_owned()),
        _ => None,
    }
}

/// A YAML value as JSON. A real number JSON cannot hold (`.inf`, `.nan`) stays text; an alias
/// is null.
pub(crate) fn yaml_to_json(value: &Yaml) -> serde_json::Value {
    use serde_json::Value;
    match value {
        Yaml::String(text) => Value::String(text.clone()),
        Yaml::Integer(number) => Value::from(*number),
        Yaml::Real(text) => text
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map_or_else(|| Value::String(text.clone()), Value::Number),
        Yaml::Boolean(flag) => Value::Bool(*flag),
        Yaml::Array(items) => Value::Array(items.iter().map(yaml_to_json).collect()),
        Yaml::Hash(hash) => Value::Object(
            hash.iter()
                .filter_map(|(key, value)| Some((yaml_key(key)?, yaml_to_json(value))))
                .collect(),
        ),
        Yaml::Null | Yaml::Alias(_) | Yaml::BadValue => Value::Null,
    }
}

/// Splits `---\n<yaml>---\n<body>`. `None` when the text does not start with front matter.
fn split_front_matter(text: &str) -> Option<(&str, &str)> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let rest = text.strip_prefix("---")?;
    let rest = rest
        .strip_prefix("\r\n")
        .or_else(|| rest.strip_prefix('\n'))?;
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']) == "---" {
            return Some((&rest[..offset], &rest[offset + line.len()..]));
        }
        offset += line.len();
    }
    None
}

/// Adds the readable text files under `dir` to `files`. Links are not followed; a file must
/// lie inside the skill's directory (skills-and-toolsets.md "스킬이란").
fn collect_files(
    root: &Path,
    canonical_root: &Path,
    dir: &Path,
    files: &mut Vec<SkillFile>,
) -> std::result::Result<(), String> {
    let entries = std::fs::read_dir(dir)
        .map_err(|error| format!("`{}` cannot be read: {error}", dir.display()))?;
    for entry in entries {
        let entry =
            entry.map_err(|error| format!("`{}` cannot be read: {error}", dir.display()))?;
        // Hidden files and directories (`.git`, `.DS_Store`) are not walked and not listed.
        if entry.file_name().as_encoded_bytes().starts_with(b".") {
            continue;
        }
        let path = entry.path();
        // `file_type` of a directory entry does not follow a link.
        let file_type = entry
            .file_type()
            .map_err(|error| format!("`{}` cannot be read: {error}", path.display()))?;
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            collect_files(root, canonical_root, &path, files)?;
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        let Some(relative) = relative_path(root, &path) else {
            continue;
        };
        if relative == "SKILL.md" {
            continue;
        }
        let canonical = std::fs::canonicalize(&path)
            .map_err(|error| format!("`{relative}` cannot be read: {error}"))?;
        if !canonical.starts_with(canonical_root) {
            return Err(format!("`{relative}` lies outside the skill's directory"));
        }
        if let Some(text) = read_text_file(&path, &relative)? {
            files.push(SkillFile {
                path: relative,
                text,
            });
        }
    }
    Ok(())
}

/// The path under the skill's directory with `/` between parts, or `None` when a part is not
/// valid UTF-8 (such a file cannot be named in a listing).
fn relative_path(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_str()?),
            _ => return None,
        }
    }
    Some(parts.join("/"))
}

/// The file's text, or `None` when it is not valid UTF-8 and so not a text file. A text file
/// over the size limit refuses the skill. At most one byte more than the limit is read, so a
/// large file that is not text is skipped without being read whole.
fn read_text_file(path: &Path, relative: &str) -> std::result::Result<Option<String>, String> {
    let file = std::fs::File::open(path)
        .map_err(|error| format!("`{relative}` cannot be read: {error}"))?;
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("`{relative}` cannot be read: {error}"))?;
    let too_large = bytes.len() > MAX_FILE_BYTES;
    match String::from_utf8(bytes) {
        Ok(_) if too_large => Err(format!("`{relative}` is over {MAX_FILE_BYTES} bytes")),
        Ok(text) => Ok(Some(text)),
        // Cut in the middle of a character: text that goes on past the limit.
        Err(error) if too_large && error.utf8_error().error_len().is_none() => {
            Err(format!("`{relative}` is over {MAX_FILE_BYTES} bytes"))
        }
        Err(_) => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crate::error::ErrorCode;

    use super::*;

    /// A directory under the system's temporary directory, removed when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("stonetread-skill-{}", uuid::Uuid::now_v7()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn skill(&self, name: &str, skill_md: &str) -> PathBuf {
            let dir = self.0.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("SKILL.md"), skill_md).unwrap();
            dir
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const MEETING_NOTES: &str = "---\nname: meeting-notes\ndescription: How to write up a meeting.\n---\n\n# Meeting notes\n\nWrite who came first.\n";

    fn write(dir: &Path, path: &str, contents: &[u8]) {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    fn load(skill: &Skill) -> SkillContent {
        futures::executor::block_on(skill.load()).unwrap()
    }

    #[test]
    fn collection_reads_only_immediate_skill_directories_in_name_order() {
        let temp = TempDir::new();
        for name in ["zulu", "alpha", ".hidden", "nested/child"] {
            temp.skill(
                name,
                &format!("---\nname: {name}\ndescription: An example.\n---\nBody"),
            );
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(temp.0.join("alpha"), temp.0.join("linked")).unwrap();
        let loaded = load_skills_from_dir(&temp.0).unwrap();
        assert_eq!(
            loaded.iter().map(Skill::name).collect::<Vec<_>>(),
            ["alpha", "zulu"]
        );
        temp.skill("broken", "invalid");
        assert!(load_skills_from_dir(&temp.0).is_err());
    }

    #[test]
    fn stored_document_matches_directory_and_registration_keeps_content() {
        let temp = TempDir::new();
        let markdown = "---\nname: notes\ndescription: Record a meeting\nmetadata:\n  adk_additional_tools: [clock, clock, rooms__list]\n---\nFollow the format.";
        let dir = temp.skill("notes", markdown);
        let files = [("z.md", "Last"), ("references/format.md", "회의록")];
        for (path, text) in files {
            write(&dir, path, text.as_bytes());
        }
        let disk = Skill::from_dir(dir).unwrap();
        let stored = Skill::from_document(
            markdown,
            files.map(|(path, text)| SkillFile {
                path: path.into(),
                text: text.into(),
            }),
        )
        .unwrap();
        assert_eq!(load(&stored), load(&disk));
        assert_eq!(stored.front_matter(), disk.front_matter());
        assert_eq!(stored.tool_refs(), &["clock", "rooms__list"]);
        assert_eq!(stored.file(files[1].0), disk.file(files[1].0));
        assert!(stored.clone().with_name("Not valid").is_err());
        let guarded = stored
            .approval(Approval::new().remember_by_name())
            .pin_content();
        let prior = guarded.read_approval().unwrap().remember.unwrap().key;
        let alias = guarded.with_name("notes-v2").unwrap();
        assert_ne!(prior, alias.read_approval().unwrap().remember.unwrap().key);
        assert_eq!(alias.name(), "notes-v2");
        assert_eq!(load(&alias), load(&disk));
        assert_eq!(alias.front_matter(), disk.front_matter());
        assert_eq!(alias.tool_refs(), disk.tool_refs());
    }

    #[test]
    fn explicit_files_are_checked_as_a_complete_package() {
        let file = |path: &str| SkillFile {
            path: path.into(),
            text: String::new(),
        };
        for path in [
            "",
            ".",
            "/root",
            "x/",
            "x//a",
            "x/./a",
            "x/../a",
            "x/.hidden",
            "C:/x",
            "x\\a",
            "x\0a",
            "SKILL.md",
            "SKILL.md/file",
            "skill.md",
        ] {
            assert!(
                Skill::from_document(MEETING_NOTES, [file(path)]).is_err(),
                "{path:?}"
            );
        }
        for paths in [["dup", "dup"], ["a/b", "a"], ["a", "a/b/c"]] {
            assert!(Skill::from_document(MEETING_NOTES, paths.map(file)).is_err());
        }
        let mut large = file("limit");
        large.text = "x".repeat(MAX_FILE_BYTES);
        let ok = Skill::from_document(MEETING_NOTES, [large.clone()]).unwrap();
        large.text.push('x');
        assert!(Skill::from_document(MEETING_NOTES, [large]).is_err());
        assert_ne!(
            ok.fingerprint(),
            Skill::from_document(MEETING_NOTES, [])
                .unwrap()
                .fingerprint()
        );
        assert!(Skill::from_document("invalid", []).is_err());
        assert!(Skill::from_document(&MEETING_NOTES.replace("meeting-notes", "BAD"), []).is_err());
    }

    #[test]
    fn from_dir_reads_skill_md_and_its_text_files() {
        let temp = TempDir::new();
        let dir = temp.skill("meeting-notes", MEETING_NOTES);
        write(&dir, "references/format.md", b"# Format\n");
        write(&dir, "scripts/tidy.py", b"print('tidy')\n");
        write(&dir, "assets/template.txt", "회의록".as_bytes());

        let skill = Skill::from_dir(&dir).unwrap();
        assert_eq!(skill.name(), "meeting-notes");
        assert_eq!(skill.description(), "How to write up a meeting.");
        let content = load(&skill);
        assert_eq!(content.body, "# Meeting notes\n\nWrite who came first.\n");
        assert_eq!(
            content.files,
            [
                "assets/template.txt",
                "references/format.md",
                "scripts/tidy.py"
            ]
        );
        assert_eq!(
            skill.file("references/format.md").unwrap().text,
            "# Format\n"
        );
        assert_eq!(content.fingerprint.strip_prefix("v2:").unwrap().len(), 64);
        assert_eq!(skill.fingerprint(), Some(content.fingerprint.as_str()));
    }

    #[test]
    fn the_name_must_match_the_directory() {
        let temp = TempDir::new();
        let dir = temp.skill("notes", MEETING_NOTES);
        let error = Skill::from_dir(&dir).unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidArgument);
        assert!(error.message().contains("not the name of its directory"));
    }

    #[test]
    fn a_name_is_lowercase_letters_digits_and_hyphens_up_to_64() {
        for good in ["tone", "meeting-notes", "v2", &"a".repeat(64)] {
            Skill::builder(good)
                .description("d")
                .body("b")
                .build()
                .validate()
                .unwrap();
        }
        for bad in ["", "Tone", "meeting_notes", "회의", "a b", &"a".repeat(65)] {
            let error = Skill::builder(bad)
                .description("d")
                .body("b")
                .build()
                .validate()
                .unwrap_err();
            assert_eq!(error.code(), ErrorCode::InvalidArgument, "{bad:?}");
        }
    }

    #[test]
    fn a_description_is_required_and_at_most_1024_characters() {
        assert!(Skill::builder("tone").body("b").build().validate().is_err());
        assert!(
            Skill::builder("tone")
                .description("  ")
                .body("b")
                .build()
                .validate()
                .is_err()
        );
        Skill::builder("tone")
            .description("말".repeat(1024))
            .body("b")
            .build()
            .validate()
            .unwrap();
        assert!(
            Skill::builder("tone")
                .description("말".repeat(1025))
                .body("b")
                .build()
                .validate()
                .is_err()
        );

        let temp = TempDir::new();
        let dir = temp.skill("tone", "---\nname: tone\n---\nbody\n");
        assert!(
            Skill::from_dir(&dir)
                .unwrap_err()
                .message()
                .contains("description")
        );
    }

    #[test]
    fn a_body_over_256_kib_is_refused() {
        let body = "x".repeat(MAX_BODY_BYTES + 1);
        assert!(
            Skill::builder("tone")
                .description("d")
                .body(body.clone())
                .build()
                .validate()
                .is_err()
        );
        Skill::builder("tone")
            .description("d")
            .body("x".repeat(MAX_BODY_BYTES))
            .build()
            .validate()
            .unwrap();

        let temp = TempDir::new();
        let dir = temp.skill(
            "tone",
            &format!("---\nname: tone\ndescription: d\n---\n{body}"),
        );
        assert_eq!(
            Skill::from_dir(&dir).unwrap_err().code(),
            ErrorCode::InvalidArgument
        );
    }

    #[test]
    fn a_text_file_over_256_kib_is_refused() {
        let temp = TempDir::new();
        let dir = temp.skill("meeting-notes", MEETING_NOTES);
        write(
            &dir,
            "references/big.md",
            "x".repeat(MAX_FILE_BYTES + 1).as_bytes(),
        );
        let error = Skill::from_dir(&dir).unwrap_err();
        assert!(error.message().contains("references/big.md"));
    }

    #[test]
    fn unknown_front_matter_keys_are_accepted() {
        let temp = TempDir::new();
        let dir = temp.skill(
            "release",
            "---\nname: release\ndescription: How to ship a release.\nlicense: MIT\nallowed-tools: Bash(git:*)\ncompatibility: claude-code\nmetadata:\n  owner: platform\n---\nShip it.\n",
        );
        let skill = Skill::from_dir(&dir).unwrap();
        assert_eq!(load(&skill).body, "Ship it.\n");
        assert_eq!(
            serde_json::Value::Object(skill.front_matter().clone()),
            serde_json::json!({
                "license": "MIT",
                "allowed-tools": "Bash(git:*)",
                "compatibility": "claude-code",
                "metadata": { "owner": "platform" },
            })
        );
        assert!(
            Skill::builder("tone")
                .description("d")
                .body("b")
                .build()
                .front_matter()
                .is_empty()
        );
    }

    #[test]
    fn a_package_can_select_candidate_tools_by_name() {
        let temp = TempDir::new();
        let dir = temp.skill(
            "room",
            "---\nname: room\ndescription: Calendar\nmetadata:\n  adk_additional_tools: [lookup, calendar__next_slot, lookup]\n---\nLook up a room.",
        );
        let skill = Skill::from_dir(dir).unwrap();
        assert_eq!(skill.tool_refs(), ["lookup", "calendar__next_slot"]);
        assert_eq!(
            skill.front_matter()["metadata"]["adk_additional_tools"],
            serde_json::json!(["lookup", "calendar__next_slot", "lookup"])
        );
    }

    #[test]
    fn invalid_tool_references_in_a_package_are_refused_when_loading() {
        for refs in ["lookup", "[lookup, 42]", "['name with spaces']"] {
            let temp = TempDir::new();
            let dir = temp.skill(
                "room",
                &format!("---\nname: room\ndescription: Calendar\nmetadata:\n  adk_additional_tools: {refs}\n---\nLook up a room."),
            );
            assert_eq!(
                Skill::from_dir(dir).unwrap_err().code(),
                ErrorCode::InvalidArgument
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_is_not_followed() {
        let temp = TempDir::new();
        let outside = temp.0.join("secret.txt");
        std::fs::write(&outside, "secret").unwrap();
        let dir = temp.skill("meeting-notes", MEETING_NOTES);
        std::os::unix::fs::symlink(&outside, dir.join("link.txt")).unwrap();
        std::os::unix::fs::symlink(&temp.0, dir.join("up")).unwrap();

        let skill = Skill::from_dir(&dir).unwrap();
        assert_eq!(load(&skill).files, Vec::<String>::new());
        assert!(skill.file("link.txt").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_skill_md_that_is_a_link_is_refused() {
        let temp = TempDir::new();
        let real = temp.0.join("real.md");
        std::fs::write(&real, MEETING_NOTES).unwrap();
        let dir = temp.0.join("meeting-notes");
        std::fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink(&real, dir.join("SKILL.md")).unwrap();
        assert!(Skill::from_dir(&dir).is_err());
    }

    #[test]
    fn a_file_that_is_not_utf8_is_not_listed() {
        let temp = TempDir::new();
        let dir = temp.skill("meeting-notes", MEETING_NOTES);
        write(
            &dir,
            "assets/logo.png",
            &[0x89, b'P', b'N', b'G', 0xff, 0xfe, 0x00],
        );
        let mut large = vec![0xff_u8; MAX_FILE_BYTES + 10];
        large[0] = b'x';
        write(&dir, "assets/large.bin", &large);
        write(&dir, "notes.md", b"text");
        let skill = Skill::from_dir(&dir).unwrap();
        assert_eq!(load(&skill).files, ["notes.md"]);
    }

    #[test]
    fn a_file_or_directory_whose_name_starts_with_a_dot_is_skipped() {
        let temp = TempDir::new();
        let dir = temp.skill("meeting-notes", MEETING_NOTES);
        write(&dir, ".DS_Store", b"text");
        write(&dir, ".git/config", b"[core]\n");
        write(&dir, "references/.draft.md", b"draft");
        write(&dir, "references/format.md", b"# Format\n");
        let skill = Skill::from_dir(&dir).unwrap();
        assert_eq!(load(&skill).files, ["references/format.md"]);
        assert!(skill.file(".git/config").is_none());
    }

    #[test]
    fn a_file_is_found_only_by_a_listed_path() {
        let temp = TempDir::new();
        let dir = temp.skill("meeting-notes", MEETING_NOTES);
        write(&dir, "references/format.md", b"# Format\n");
        let skill = Skill::from_dir(&dir).unwrap();
        assert!(skill.file("references/format.md").is_some());
        assert!(
            skill
                .file("../meeting-notes/references/format.md")
                .is_none()
        );
        assert!(skill.file("./references/format.md").is_none());
        assert!(skill.file("SKILL.md").is_none());
        let absolute = dir.join("references/format.md");
        assert!(skill.file(absolute.to_str().unwrap()).is_none());
        assert!(skill.file("../x").is_none());
    }

    #[test]
    fn the_fingerprint_is_stable_and_changes_with_the_content() {
        let temp = TempDir::new();
        let dir = temp.skill("meeting-notes", MEETING_NOTES);
        write(&dir, "references/format.md", b"# Format\n");
        let first = load(&Skill::from_dir(&dir).unwrap()).fingerprint;
        let again = load(&Skill::from_dir(&dir).unwrap()).fingerprint;
        assert_eq!(first, again);

        write(&dir, "references/format.md", b"# Format, changed\n");
        let changed = load(&Skill::from_dir(&dir).unwrap()).fingerprint;
        assert_ne!(first, changed);

        let code = Skill::builder("tone").description("d").body("body").build();
        assert_eq!(
            load(&code).fingerprint,
            load(
                &Skill::builder("other")
                    .description("e")
                    .body("body")
                    .build()
            )
            .fingerprint
        );
        assert_ne!(
            load(&code).fingerprint,
            load(
                &Skill::builder("tone")
                    .description("d")
                    .body("body!")
                    .build()
            )
            .fingerprint
        );
        assert!(
            load(&code)
                .fingerprint
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
    }

    #[test]
    fn the_fingerprint_is_sha256_over_the_body_then_each_path_and_text() {
        // printf 'body' | shasum -a 256
        assert_eq!(
            load(&Skill::builder("tone").description("d").body("body").build()).fingerprint,
            "230d8358dc8e8890b4c58deeb62912ee2f20357ae92a5cc861b98e68fe31acb5"
        );
        // Each path and text has its own fixed-width length; boundaries cannot move.
        let temp = TempDir::new();
        let dir = temp.skill("notes", "---\nname: notes\ndescription: d\n---\nbody");
        write(&dir, "ref.md", b"text");
        assert_eq!(
            load(&Skill::from_dir(&dir).unwrap()).fingerprint,
            "v2:1724286673bb8b8254714e6c88cf2c40941e03437d2dcbe6e02638fb6b686fae"
        );
    }

    #[test]
    fn a_lazy_skill_loads_its_body_and_has_no_files() {
        let skill = Skill::builder("release")
            .description("How to ship a release.")
            .loader(|| async { Ok::<_, std::io::Error>("Ship it.".to_owned()) })
            .build();
        assert_eq!(skill.fingerprint(), None);
        let content = load(&skill);
        assert_eq!(content.body, "Ship it.");
        assert_eq!(content.files, Vec::<String>::new());
        assert_eq!(
            content.fingerprint,
            load(
                &Skill::builder("x")
                    .description("y")
                    .body("Ship it.")
                    .build()
            )
            .fingerprint
        );
        assert!(skill.file("anything").is_none());
    }

    #[test]
    fn a_lazy_skill_whose_loader_fails_reports_the_message() {
        let skill = Skill::builder("release")
            .description("How to ship a release.")
            .loader(|| async { Err::<String, _>("the skill store did not answer") })
            .build();
        let error = futures::executor::block_on(skill.load()).unwrap_err();
        assert_eq!(error, "the skill store did not answer");
    }

    #[test]
    fn a_skill_md_without_front_matter_is_refused() {
        let temp = TempDir::new();
        let dir = temp.skill("tone", "# Tone\n");
        assert!(
            Skill::from_dir(&dir)
                .unwrap_err()
                .message()
                .contains("front matter")
        );
        let missing = temp.0.join("missing");
        std::fs::create_dir_all(&missing).unwrap();
        assert!(
            Skill::from_dir(&missing)
                .unwrap_err()
                .message()
                .contains("SKILL.md")
        );
    }

    #[test]
    fn a_skill_builder_fills_the_defaults() {
        let skill = Skill::builder("tone").build();
        assert_eq!(skill.name(), "tone");
        assert_eq!(skill.description(), "");
        let content = load(&skill);
        assert_eq!(content.body, "");
        assert_eq!(content.files, Vec::<String>::new());
        assert!(skill.fingerprint().is_some());
        assert!(!skill.is_lazy());
        assert!(!skill.is_preloaded());
    }

    #[test]
    fn a_skill_without_a_description_is_refused_when_validated() {
        assert_eq!(
            Skill::builder("tone")
                .build()
                .validate()
                .unwrap_err()
                .code(),
            crate::error::ErrorCode::InvalidArgument
        );
        Skill::builder("tone")
            .description("d")
            .body("존댓말로 답한다.")
            .build()
            .validate()
            .unwrap();
    }

    #[test]
    fn a_skill_without_a_body_is_refused_when_validated() {
        for body in ["", "  \n\t "] {
            let error = Skill::builder("tone")
                .description("d")
                .body(body)
                .build()
                .validate()
                .unwrap_err();
            assert_eq!(error.code(), crate::error::ErrorCode::InvalidArgument);
            assert!(
                error.message().contains("needs a body"),
                "{}",
                error.message()
            );
        }
        // A lazy skill's body is not known until it is read, so it is not checked here.
        Skill::builder("release")
            .description("d")
            .loader(|| async { Ok::<_, std::io::Error>(String::new()) })
            .build()
            .validate()
            .unwrap();
    }

    #[test]
    fn the_last_of_body_and_loader_wins() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let loader_wins = Skill::builder("release")
            .description("d")
            .body("a")
            .loader(|| async { Ok::<_, std::io::Error>("from the loader".to_owned()) })
            .build();
        assert_eq!(loader_wins.fingerprint(), None);
        assert_eq!(load(&loader_wins).body, "from the loader");

        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let body_wins = Skill::builder("release")
            .description("d")
            .loader(move || {
                counted.fetch_add(1, Ordering::SeqCst);
                async { Ok::<_, std::io::Error>("from the loader".to_owned()) }
            })
            .body("a")
            .build();
        assert!(body_wins.fingerprint().is_some());
        assert_eq!(load(&body_wins).body, "a");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}
