//! The head and the immutable revision commit in one transaction.
use super::{MysqlStore, Res, store_failed};
use crate::agents::{next, page, revision};
use sqlx::types::Json;
use std::sync::Arc;
use stonetread_core::{
    AgentKey, Author, Error, Result, RunStart, StoreFuture,
    definition::{
        AgentRead, AgentRevision, AgentSource, AgentSpec, AgentStore, CandidateRef, CheckedAgent,
        RunDefinition, RunDefinitionRead, StoredAgent,
    },
};

#[derive(Clone, Debug)]
pub struct MysqlAgents(MysqlStore);

impl MysqlStore {
    #[must_use]
    pub fn agents(&self) -> MysqlAgents {
        MysqlAgents(self.clone())
    }
}

impl MysqlAgents {
    async fn write(
        &self,
        key: &AgentKey,
        spec: Option<&AgentSpec>,
        expected: Option<&str>,
        by: &Author,
    ) -> Result<String> {
        key.validate()?;
        by.validate()?;
        if let Some(s) = spec {
            s.validate()?;
        }
        self.0
            .retry(|| Box::pin(self.transaction(key, spec, expected, by)))
            .await
    }

    async fn transaction(
        &self,
        key: &AgentKey,
        spec: Option<&AgentSpec>,
        expected: Option<&str>,
        by: &Author,
    ) -> Res<String> {
        let mut tx = self.0.pool.begin().await?;
        let id = key.as_str().as_bytes();
        let head: Option<(u64, bool)> = sqlx::query_as(
            "SELECT revision, deleted_at IS NULL FROM st_agents WHERE agent_key=? FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let n = next(head, expected)?;
        let now = super::tx::clock(&mut tx, self.0.clock.micros()).await?;
        let timestamp = time::OffsetDateTime::from(now);
        if let Some((old, _)) = head {
            let changed = sqlx::query(
                "UPDATE st_agents SET revision=?, spec=?, updated_at=?, deleted_at=?
                 WHERE agent_key=? AND revision=? AND deleted_at IS NULL",
            )
            .bind(n)
            .bind(spec.map(Json))
            .bind(timestamp)
            .bind(spec.is_none().then_some(timestamp))
            .bind(id)
            .bind(old)
            .execute(&mut *tx)
            .await?;
            if changed.rows_affected() != 1 {
                return Err(Error::store("locked agent revision disappeared").into());
            }
        } else {
            let insert = sqlx::query(
                "INSERT INTO st_agents(agent_key,revision,spec,updated_at) VALUES (?,?,?,?)",
            )
            .bind(id)
            .bind(n)
            .bind(spec.map(Json))
            .bind(timestamp)
            .execute(&mut *tx)
            .await;
            if let Err(err) = insert {
                if super::number(&err) == Some(1062) {
                    return Err(Error::new(
                        stonetread_core::ErrorCode::AgentAlreadyExists,
                        "agent key already allocated",
                    )
                    .into());
                }
                return Err(err.into());
            }
        }
        sqlx::query(
            "INSERT INTO st_agent_revisions(agent_key,revision,spec,changed_by,changed_at)
             VALUES(?,?,?,?,?)",
        )
        .bind(id)
        .bind(n)
        .bind(spec.map(Json))
        .bind(by.id().as_bytes())
        .bind(timestamp)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(n.to_string())
    }
    async fn save(
        &self,
        agent: CheckedAgent,
        expected: Option<&str>,
        by: &Author,
    ) -> Result<StoredAgent> {
        let spec = agent.into_spec();
        let revision = self.write(&spec.key, Some(&spec), expected, by).await?;
        Ok(StoredAgent { spec, revision })
    }
}
impl AgentSource for MysqlAgents {
    fn writable_store(&self) -> Option<Arc<dyn AgentStore>> {
        Some(Arc::new(self.clone()))
    }

    fn get_for_run<'a>(&'a self, start: &'a RunStart) -> RunDefinitionRead<'a> {
        Box::pin(async move {
            let Some(agent) = self.get(start.agent()).await? else {
                return Ok(None);
            };
            let mut candidates = Vec::new();
            if !agent.spec.subagents.is_empty() {
                // Preserve the byte-exact index lookup. Project only identity and
                // fallback description, never the candidates' instructions or tools.
                let keys = agent
                    .spec
                    .subagents
                    .iter()
                    .map(|s| s.key.to_string())
                    .collect::<Vec<_>>();
                let mut query = sqlx::QueryBuilder::<sqlx::MySql>::new(
                    "SELECT agent_key,revision,JSON_ARRAY(spec->'$.key',spec->'$.description')
                     FROM st_agents WHERE deleted_at IS NULL AND agent_key IN (",
                );
                super::reads::bind_text_list(&mut query, keys);
                let sql = query
                    .push(")")
                    .build_query_as::<(Vec<u8>, u64, Json<(AgentKey, Option<String>)>)>();
                let fail = || stonetread_core::ResolveError::new("failed to read agent candidates");
                for (id, revision, Json((key, description))) in
                    sql.fetch_all(&self.0.pool).await.map_err(|_| fail())?
                {
                    if key.as_str().as_bytes() != id {
                        return Err(fail());
                    }
                    candidates.push(CandidateRef {
                        key,
                        revision: revision.to_string(),
                        description,
                    });
                }
            }
            Ok(Some(RunDefinition {
                agent,
                candidates: Some(candidates),
            }))
        })
    }

    fn get<'a>(&'a self, key: &'a AgentKey) -> AgentRead<'a> {
        Box::pin(async move {
            key.validate()?;
            let row: Option<(u64, Json<AgentSpec>)> = sqlx::query_as(
                "SELECT revision,spec FROM st_agents WHERE agent_key=? AND deleted_at IS NULL",
            )
            .bind(key.as_str().as_bytes())
            .fetch_optional(&self.0.pool)
            .await
            .map_err(|_| stonetread_core::ResolveError::new("failed to read agent definition"))?;
            Ok(row.map(|(revision, Json(spec))| StoredAgent {
                revision: revision.to_string(),
                spec,
            }))
        })
    }
}
type Row = (u64, Option<Json<AgentSpec>>, Vec<u8>, time::OffsetDateTime);

fn decode_revision(key: &AgentKey, (n, spec, by, at): Row) -> Result<AgentRevision> {
    if spec.as_ref().is_some_and(|value| value.key != *key) {
        return Err(Error::store("agent history key mismatch"));
    }
    Ok(AgentRevision {
        key: key.clone(),
        revision: n.to_string(),
        spec: spec.map(|v| v.0),
        changed_by: String::from_utf8(by).map_err(|_| Error::store("invalid definition author"))?,
        changed_at: at.into(),
    })
}

impl AgentStore for MysqlAgents {
    fn create<'a>(&'a self, agent: CheckedAgent, by: &'a Author) -> StoreFuture<'a, StoredAgent> {
        Box::pin(async move { self.save(agent, None, by).await })
    }
    fn update<'a>(
        &'a self,
        agent: CheckedAgent,
        expected: &'a str,
        by: &'a Author,
    ) -> StoreFuture<'a, StoredAgent> {
        Box::pin(async move { self.save(agent, Some(expected), by).await })
    }
    fn delete<'a>(
        &'a self,
        key: &'a AgentKey,
        expected: &'a str,
        by: &'a Author,
    ) -> StoreFuture<'a, ()> {
        Box::pin(async move { self.write(key, None, Some(expected), by).await.map(drop) })
    }
    fn list<'a>(
        &'a self,
        after: Option<&'a AgentKey>,
        limit: u32,
    ) -> StoreFuture<'a, Vec<StoredAgent>> {
        Box::pin(async move {
            if let Some(key) = after {
                key.validate()?;
            }
            page(limit)?;
            let rows: Vec<(u64, Json<AgentSpec>)> = sqlx::query_as(
                "SELECT revision,spec FROM st_agents WHERE agent_key>? AND deleted_at IS NULL
                 ORDER BY agent_key LIMIT ?",
            )
            .bind(after.map_or("", AgentKey::as_str).as_bytes())
            .bind(limit)
            .fetch_all(&self.0.pool)
            .await
            .map_err(store_failed)?;
            Ok(rows
                .into_iter()
                .map(|(n, Json(spec))| StoredAgent {
                    spec,
                    revision: n.to_string(),
                })
                .collect())
        })
    }
    fn history<'a>(
        &'a self,
        key: &'a AgentKey,
        before: Option<&'a str>,
        limit: u32,
    ) -> StoreFuture<'a, Vec<AgentRevision>> {
        Box::pin(async move {
            key.validate()?;
            page(limit)?;
            let end = before.map(revision).transpose()?.unwrap_or(u64::MAX);

            let rows: Vec<Row> = sqlx::query_as(
                "SELECT revision,spec,changed_by,changed_at FROM st_agent_revisions
                 WHERE agent_key=? AND revision<? ORDER BY revision DESC LIMIT ?",
            )
            .bind(key.as_str().as_bytes())
            .bind(end)
            .bind(limit)
            .fetch_all(&self.0.pool)
            .await
            .map_err(store_failed)?;
            rows.into_iter()
                .map(|row| decode_revision(key, row))
                .collect()
        })
    }
    fn install_heads<'a>(
        &'a self,
        keys: &'a [AgentKey],
    ) -> StoreFuture<'a, std::collections::BTreeMap<AgentKey, StoredAgent>> {
        Box::pin(async move {
            let mut heads = std::collections::BTreeMap::new();
            // Keep full JSON rows bounded; use the binary primary key for exact matches.
            for batch in keys.chunks(64) {
                for key in batch {
                    key.validate()?;
                }
                let rows = sqlx::query_as::<_, (Vec<u8>, u64, Option<Json<AgentSpec>>, bool)>(
                    "SELECT agent_key, revision, spec, deleted_at IS NULL FROM st_agents
                     JOIN JSON_TABLE(?, '$[*]' COLUMNS (
                        id VARBINARY(128) PATH '$' ERROR ON ERROR
                     )) AS p ON p.id=agent_key",
                )
                .bind(Json(batch))
                .fetch_all(&self.0.pool)
                .await
                .map_err(store_failed)?;
                for (key, revision, spec, active) in rows {
                    let (Some(Json(spec)), true) = (spec, active) else {
                        return Err(Error::new(
                            stonetread_core::ErrorCode::AgentAlreadyExists,
                            "retired agent key",
                        ));
                    };
                    if spec.key.as_str().as_bytes() != key {
                        return Err(Error::store("agent key mismatch"));
                    }
                    heads.insert(
                        spec.key.clone(),
                        StoredAgent {
                            spec,
                            revision: revision.to_string(),
                        },
                    );
                }
            }
            Ok(heads)
        })
    }

    fn active_revisions<'a>(
        &'a self,
        pins: &'a [(AgentKey, String)],
    ) -> StoreFuture<'a, Vec<Option<StoredAgent>>> {
        Box::pin(async move {
            if pins.is_empty() {
                return Ok(Vec::new());
            }
            for (key, id) in pins {
                key.validate()?;
                revision(id)?;
            }
            // Ordinality retains repeats and avoids sorting large specs. A
            // single read checks retirement even when selecting an older pin.
            let rows = sqlx::query_as::<_, (u64, u64, Json<AgentSpec>)>(
                "SELECT CAST(p.pos AS UNSIGNED), r.revision, r.spec FROM st_agent_revisions r
                 JOIN st_agents a ON a.agent_key=r.agent_key
                 JOIN JSON_TABLE(?, '$[*]' COLUMNS (
                    pos FOR ORDINALITY, id VARBINARY(128) PATH '$[0]' ERROR ON ERROR,
                    rev BIGINT UNSIGNED PATH '$[1]' ERROR ON ERROR
                 )) AS p ON p.id=r.agent_key AND p.rev=r.revision
                 WHERE a.deleted_at IS NULL AND r.spec IS NOT NULL",
            )
            .bind(Json(pins))
            .fetch_all(&self.0.pool)
            .await
            .map_err(store_failed)?;
            let mut result = vec![None; pins.len()];
            for (pos, revision, Json(spec)) in rows {
                let i =
                    usize::try_from(pos - 1).map_err(|_| Error::store("invalid pin position"))?;
                let revision = revision.to_string();
                if !pins
                    .get(i)
                    .is_some_and(|(k, r)| *k == spec.key && *r == revision)
                {
                    return Err(Error::store("agent history mismatch"));
                }
                result[i] = Some(StoredAgent { spec, revision });
            }
            Ok(result)
        })
    }
    fn get_revision<'a>(
        &'a self,
        key: &'a AgentKey,
        id: &'a str,
    ) -> StoreFuture<'a, Option<AgentRevision>> {
        Box::pin(async move {
            key.validate()?;
            let row: Option<Row> = sqlx::query_as(
                "SELECT revision,spec,changed_by,changed_at FROM st_agent_revisions
                 WHERE agent_key=? AND revision=?",
            )
            .bind(key.as_str().as_bytes())
            .bind(revision(id)?)
            .fetch_optional(&self.0.pool)
            .await
            .map_err(store_failed)?;
            row.map(|r| decode_revision(key, r)).transpose()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{AgentSpec, Json, decode_revision};

    #[test]
    fn imported_history_must_match_the_record_key() {
        let spec = AgentSpec::from_yaml("key: wrong\nmodel: local\ninstructions: help")
            .expect("valid definition");
        let row = (
            1,
            Some(Json(spec)),
            b"editor".to_vec(),
            time::OffsetDateTime::UNIX_EPOCH,
        );
        let err = decode_revision(&"guide".into(), row).expect_err("wrong key");
        assert_eq!(err.code(), stonetread_core::ErrorCode::StoreFailed);
    }
}
