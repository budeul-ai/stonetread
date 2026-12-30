//! Local files are trusted deployment inputs. API and database input cannot read files.
use super::{
    AgentRead, AgentSource, AgentSpec, AgentSpecError, CandidateRef, RunDefinition,
    RunDefinitionRead, Runtime, SpecResult, StoredAgent,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
    sync::{Arc, PoisonError, RwLock},
};
use stonetread_core::{
    AgentKey, RunStart,
    definition::{MAX_DEFINITION_BYTES, parse_value},
};

#[derive(Default)]
struct Records {
    live: BTreeMap<AgentKey, StoredAgent>,
    retired: BTreeSet<AgentKey>,
}

#[derive(Clone)]
pub struct AgentDir {
    path: PathBuf,
    rows: Arc<RwLock<Arc<Records>>>,
}
impl AgentDir {
    pub fn open(dir: impl AsRef<Path>) -> SpecResult<Self> {
        let root = dir.as_ref();
        if !fs::symlink_metadata(root)
            .map_err(AgentSpecError::invalid)?
            .is_dir()
        {
            return Err(AgentSpecError::invalid(
                "expected a directory, not a symlink",
            ));
        }
        let path = root.canonicalize().map_err(AgentSpecError::invalid)?;
        let mut rows = BTreeMap::new();
        for entry in fs::read_dir(&path).map_err(AgentSpecError::invalid)? {
            let entry = entry.map_err(AgentSpecError::invalid)?;
            let path = entry.path();
            let yaml = match path.extension().and_then(|e| e.to_str()) {
                Some("yaml" | "yml") => true,
                Some("json") => false,
                _ => continue,
            };
            let stored = read(&path, yaml).map_err(|mut e| {
                for issue in &mut e.issues {
                    issue.path = format!("{}:{}", path.display(), issue.path);
                }
                e
            })?;
            let key = stored.spec.key.clone();
            if rows.insert(key.clone(), stored).is_some() {
                return Err(AgentSpecError::one("key", "DUPLICATE_AGENT", key));
            }
        }
        Ok(Self {
            path,
            rows: Arc::new(RwLock::new(Arc::new(Records {
                live: rows,
                ..Records::default()
            }))),
        })
    }

    /// Keep the previous set live until every file and reference passes runtime validation.
    pub async fn reload(&self, runtime: &Runtime) -> SpecResult<()> {
        let defs = runtime
            .definitions()
            .ok_or_else(|| AgentSpecError::invalid("missing agent source"))?;
        let previous = self.snapshot();
        let path = self.path.clone();
        let candidate = tokio::task::spawn_blocking(move || Self::open(path))
            .await
            .map_err(AgentSpecError::invalid)??;
        defs.check_set(&candidate).await?;
        let next = candidate.snapshot().live.clone();
        if let Some(key) = next.keys().find(|key| previous.retired.contains(*key)) {
            return Err(AgentSpecError::one("key", "AGENT_ALREADY_EXISTS", key));
        }
        let mut retired = previous.retired.clone();
        retired.extend(
            previous
                .live
                .keys()
                .filter(|key| !next.contains_key(*key))
                .cloned(),
        );
        let mut guard = self.rows.write().unwrap_or_else(PoisonError::into_inner);
        if !Arc::ptr_eq(&guard, &previous) {
            return Err(AgentSpecError::one(
                "revision",
                "AGENT_REVISION_CONFLICT",
                "another reload committed first",
            ));
        }
        *guard = Arc::new(Records {
            live: next,
            retired,
        });
        Ok(())
    }
    fn snapshot(&self) -> Arc<Records> {
        self.rows
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl AgentSource for AgentDir {
    fn get<'a>(&'a self, key: &'a AgentKey) -> AgentRead<'a> {
        Box::pin(async move { Ok(self.snapshot().live.get(key).cloned()) })
    }
    fn get_for_run<'a>(&'a self, start: &'a RunStart) -> RunDefinitionRead<'a> {
        Box::pin(async move {
            let snapshot = self.snapshot();
            let Some(agent) = snapshot.live.get(start.agent()).cloned() else {
                return Ok(None);
            };
            let candidates = agent
                .spec
                .subagents
                .iter()
                .filter_map(|child| {
                    let row = snapshot.live.get(&child.key)?;
                    Some(CandidateRef {
                        key: row.spec.key.clone(),
                        revision: row.revision.clone(),
                        description: row.spec.description.clone(),
                    })
                })
                .collect();
            Ok(Some(RunDefinition {
                agent,
                candidates: Some(candidates),
            }))
        })
    }
    fn preloaded(&self) -> Vec<StoredAgent> {
        self.snapshot().live.values().cloned().collect()
    }
}
fn contents(path: &Path) -> SpecResult<Vec<u8>> {
    if !fs::symlink_metadata(path)
        .map_err(AgentSpecError::invalid)?
        .is_file()
    {
        return Err(AgentSpecError::invalid(
            "expected a regular file, not a symlink",
        ));
    }
    let mut bytes = vec![];
    fs::File::open(path)
        .map_err(AgentSpecError::invalid)?
        .take(MAX_DEFINITION_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(AgentSpecError::invalid)?;
    if bytes.len() > MAX_DEFINITION_BYTES {
        return Err(AgentSpecError::invalid("file exceeds 256 KiB"));
    }
    Ok(bytes)
}
fn read(path: &Path, yaml: bool) -> SpecResult<StoredAgent> {
    let mut value = parse_value(&contents(path)?, yaml)?;
    if let Some(obj) = value
        .get("instructions")
        .and_then(serde_json::Value::as_object)
    {
        let name = obj
            .get("file")
            .and_then(serde_json::Value::as_str)
            .filter(|_| obj.len() == 1)
            .ok_or_else(|| AgentSpecError::invalid("expected instructions.file"))?;
        let mut prompt = path.with_file_name("");
        for part in Path::new(name).components() {
            let Component::Normal(name) = part else {
                return Err(AgentSpecError::invalid("relative prompt path required"));
            };
            prompt.push(name);
            if prompt
                .symlink_metadata()
                .map_err(AgentSpecError::invalid)?
                .is_symlink()
            {
                return Err(AgentSpecError::invalid("symlink not allowed"));
            }
        }
        value["instructions"] = String::from_utf8(contents(&prompt)?)
            .map_err(AgentSpecError::invalid)?
            .into();
    }
    let spec = AgentSpec::from_value(value)?;
    let mut normalized = serde_json::to_value(&spec).map_err(AgentSpecError::invalid)?;
    normalized.sort_all_objects();
    let revision = hex::encode(Sha256::digest(normalized.to_string().as_bytes()));
    Ok(StoredAgent { spec, revision })
}
