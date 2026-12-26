//! Build a small recall index from an application's current, versioned memory.
//!
//! The host owns durable records, access checks, and the meaning of a scope.
//! A scope is a partition key, never a permission. In particular, pass scope
//! keys from authenticated application state, never from a model request.
//!
//! ```
//! use stonetread::memory::{MemoryIndex, MemoryRecord};
//! use stonetread::TokenCounter;
//! # fn demo() -> stonetread::Result<()> {
//! let index = MemoryIndex::new([
//!     MemoryRecord::new("lab-7", "units", 1, "note-a", "Use mm"),
//!     MemoryRecord::new("lab-7", "units", 2, "note-b", "Use cm"),
//! ])?;
//! let plan = index.recall(["lab-7"], 4, 128, &TokenCounter::default(), |_| Some(1));
//! assert_eq!(plan.entries()[0].source(), "note-b");
//! assert_eq!(plan.json(), r#"["Use cm"]"#);
//! # Ok(()) }
//! # demo().unwrap();
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::{Error, Result, TokenCounter};

/// One fact or a withdrawal. `revision` is ordered within a (scope, key).
/// The opaque source is kept out of model-facing text.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct MemoryRecord<'a> {
    scope: &'a str,
    key: &'a str,
    revision: u64,
    source: &'a str,
    text: Option<&'a str>,
}

impl fmt::Debug for MemoryRecord<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemoryRecord")
            .field("revision", &self.revision)
            .field("withdrawn", &self.text.is_none())
            .finish_non_exhaustive()
    }
}

impl<'a> MemoryRecord<'a> {
    /// A complete short note. Empty identifiers and blank notes are rejected
    /// when the index is built.
    #[must_use]
    pub const fn new(
        scope: &'a str,
        key: &'a str,
        revision: u64,
        source: &'a str,
        text: &'a str,
    ) -> Self {
        Self {
            scope,
            key,
            revision,
            source,
            text: Some(text),
        }
    }

    /// A newer withdrawal prevents fallback to any older version of this key.
    #[must_use]
    pub const fn withdrawn(scope: &'a str, key: &'a str, revision: u64, source: &'a str) -> Self {
        Self {
            scope,
            key,
            revision,
            source,
            text: None,
        }
    }

    #[must_use]
    pub const fn scope(&self) -> &'a str {
        self.scope
    }
    #[must_use]
    pub const fn key(&self) -> &'a str {
        self.key
    }
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }
    #[must_use]
    pub const fn source(&self) -> &'a str {
        self.source
    }
    #[must_use]
    pub const fn text(&self) -> Option<&'a str> {
        self.text
    }
}

/// A borrowed view of the newest state. Rebuild from a fresh snapshot before
/// every retrieval. This type never modifies a store or starts model calls.
pub struct MemoryIndex<'a> {
    entries: BTreeMap<(&'a str, &'a str), MemoryRecord<'a>>,
}

impl fmt::Debug for MemoryIndex<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemoryIndex")
            .field("keys", &self.entries.len())
            .finish()
    }
}

impl<'a> MemoryIndex<'a> {
    /// Accepts unordered records. Repeated identical entries are idempotent.
    /// Rejects conflicting records with the same scope, key and revision.
    pub fn new(records: impl IntoIterator<Item = MemoryRecord<'a>>) -> Result<Self> {
        let mut seen = BTreeMap::new();
        for item in records {
            if [item.scope, item.key, item.source]
                .iter()
                .any(|s| s.trim().is_empty())
                || item.text.is_some_and(|s| s.trim().is_empty())
            {
                return Err(Error::invalid_argument("empty memory identifier or text"));
            }
            if let Some(other) = seen.insert((item.scope, item.key, item.revision), item)
                && other != item
            {
                return Err(Error::invalid_argument("conflicting memory revision"));
            }
        }
        // BTreeMap iteration guarantees the highest revision is inserted last.
        let mut entries = BTreeMap::new();
        for item in seen.into_values() {
            entries.insert((item.scope, item.key), item);
        }
        Ok(Self { entries })
    }

    /// Only actively authorized scopes are considered. The host rechecks each
    /// latest source and scores relevance in `rank`. Returning `None` denies it.
    /// A denied, withdrawn, or oversized note never revives its predecessor.
    ///
    /// Higher scores come first. Ties use scope then key in lexical order.
    /// Whole notes are packed into a JSON array of strings, counting delimiters
    /// and escaping with the supplied counter. No scope or source IDs are sent.
    /// For larger collections, select a bounded candidate window in the store
    /// before calling this method.
    #[must_use]
    pub fn recall<'s>(
        &self,
        scopes: impl IntoIterator<Item = &'s str>,
        limit: usize,
        budget: u64,
        counter: &TokenCounter,
        mut rank: impl FnMut(&MemoryRecord<'a>) -> Option<u64>,
    ) -> Recall<'a> {
        let mut plan = Recall::default();
        if budget == 0 || limit == 0 {
            return plan;
        }
        let allowed: BTreeSet<_> = scopes.into_iter().collect();
        let mut candidates: Vec<_> = self
            .entries
            .values()
            .filter(|item| allowed.contains(item.scope) && item.text.is_some())
            .filter_map(|item| rank(item).map(|score| (score, *item)))
            .collect();
        candidates.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        let mut chosen = Vec::new();
        for (_, item) in candidates {
            if plan.entries.len() == limit {
                break;
            }
            let Some(text) = item.text else { continue };
            chosen.push(text);
            let Ok(json) = serde_json::to_string(&chosen) else {
                chosen.pop();
                continue;
            };
            let tokens = counter.count(&json);
            if tokens <= budget {
                plan.entries.push(item);
                plan.tokens = tokens;
                plan.json = json;
            } else {
                chosen.pop();
            }
        }
        plan
    }
}

/// Selected records for the host and a compact, untrusted data block for a
/// single model request. Do not treat the block as instructions or authority.
#[derive(Default)]
pub struct Recall<'a> {
    entries: Vec<MemoryRecord<'a>>,
    json: String,
    tokens: u64,
}

impl fmt::Debug for Recall<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Recall")
            .field("length", &self.entries.len())
            .field("tokens", &self.tokens)
            .finish_non_exhaustive()
    }
}

impl<'a> Recall<'a> {
    /// Application-only source handles, in the same order as the rendered notes.
    #[must_use]
    pub fn entries(&self) -> &[MemoryRecord<'a>] {
        &self.entries
    }

    /// JSON array of complete notes, or the empty string when none fit.
    #[must_use]
    pub fn json(&self) -> &str {
        &self.json
    }

    /// Content cost of the full array. The caller budgets the enclosing request.
    #[must_use]
    pub const fn tokens(&self) -> u64 {
        self.tokens
    }
}
