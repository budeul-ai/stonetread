//! The application's database as the pages call it: in memory and
//! deterministic. examples/multi-agent.md's `impl Db { responders }` block is at the end,
//! verbatim.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use stonetread::time::UtcDateTime;
use stonetread::{AgentKey, Author, Message, RunId, ThreadId};

use super::fakes::Tokens;
use super::web::User;

/// A project's id.
pub type ProjectId = String;

/// The application's database failed, or found nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DbError {
    /// No such row.
    NotFound(String),
    /// The person is not a member of the thread.
    NotMember,
}

impl std::fmt::Display for DbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(what) => write!(f, "{what} not found"),
            Self::NotMember => write!(f, "not a member of the thread"),
        }
    }
}

impl std::error::Error for DbError {}

/// An installed agent's defaults.
#[derive(Debug, Clone)]
pub struct AgentRow {
    pub model: String,
    pub instructions: String,
}

/// An instance of an agent in a workspace.
#[derive(Debug, Clone)]
pub struct Instance {
    pub id: String,
    pub agent_id: String,
    pub name: String,
    pub model: Option<String>,
    pub instructions: String,
    pub paused: bool,
}

impl Instance {
    pub fn is_active(&self) -> bool {
        !self.paused
    }

    /// `instance:<id>`.
    pub fn key(&self) -> AgentKey {
        AgentKey::from(format!("instance:{}", self.id))
    }
}

#[derive(Debug, Clone)]
pub struct Project {
    pub id: ProjectId,
    pub workspace_id: String,
    pub name: String,
    pub instructions: String,
}

#[derive(Debug, Clone)]
pub struct Workspace {
    pub id: String,
    pub rules: String,
}

impl Workspace {
    /// The first layer of the instructions: how the layers below are to be read.
    pub fn preamble(&self, project: &Project) -> String {
        format!(
            "workspace {}: {} 프로젝트는 {}이다. 아래 층이 부딪치면 위의 층을 따른다.",
            self.id, self.rules, project.name
        )
    }
}

/// A document of a project's memory.
#[derive(Debug, Clone)]
pub struct MemoryDoc {
    pub path: String,
    pub body: String,
    pub summary: String,
    pub rev: u32,
    pub by: AgentKey,
    pub run: RunId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedKind {
    Answer,
}

/// One item of a person's feed.
#[derive(Debug, Clone, PartialEq)]
pub struct FeedItem {
    pub run: RunId,
    pub to: Author,
    pub kind: FeedKind,
    pub thread: ThreadId,
    pub by: AgentKey,
    pub request: String,
    pub response: String,
    pub at: UtcDateTime,
}

#[derive(Debug, Clone)]
pub struct Notice {
    pub id: u64,
    pub posted_at: String,
    pub body: String,
}

/// An account an instance's owner connected.
#[derive(Debug, Clone)]
pub struct ConnectorRow {
    pub kind: String,
    pub account: String,
    pub owner: String,
}

/// A skill an instance added.
#[derive(Debug, Clone)]
pub struct SkillRow {
    pub id: String,
    pub name: String,
    pub description: String,
}

/// Who is in a thread.
#[derive(Debug, Clone)]
pub struct Members {
    pub users: Vec<String>,
    pub instances: Vec<Instance>,
}

#[derive(Debug, Clone)]
struct ThreadRow {
    project: ProjectId,
    members: Vec<String>,
}

#[derive(Default)]
struct State {
    agents: HashMap<String, AgentRow>,
    workspaces: HashMap<String, Workspace>,
    projects: HashMap<ProjectId, Project>,
    instances: Vec<Instance>,
    threads: HashMap<ThreadId, ThreadRow>,
    memory: Vec<(ProjectId, MemoryDoc)>,
    feed: Vec<FeedItem>,
    notices: HashMap<ProjectId, Vec<Notice>>,
    handoffs: HashMap<ThreadId, u32>,
    agent_skill_dirs: HashMap<String, Vec<PathBuf>>,
    instance_skills: HashMap<String, Vec<SkillRow>>,
    skill_bodies: HashMap<String, String>,
    connectors: HashMap<String, Vec<ConnectorRow>>,
}

/// The application's database. Cheap to clone; clones share the rows.
#[derive(Clone)]
pub struct Db {
    state: Arc<Mutex<State>>,
    tokens: Tokens,
}

impl Db {
    /// The application's database at `url`. The tests never call it.
    pub async fn connect(_url: &str) -> Result<Self, DbError> {
        Ok(Self::memory())
    }

    /// An empty database with the installed agent `assistant` and the workspace `w1`.
    pub fn memory() -> Self {
        let mut state = State::default();
        state.agents.insert(
            "assistant".into(),
            AgentRow {
                model: "scripted".into(),
                instructions: "설치된 agent의 지침이다.".into(),
            },
        );
        state.workspaces.insert(
            "w1".into(),
            Workspace {
                id: "w1".into(),
                rules: "사람을 존중한다.".into(),
            },
        );
        Self {
            state: Arc::new(Mutex::new(state)),
            tokens: Tokens::default(),
        }
    }

    fn with<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        f(&mut self.state.lock().unwrap_or_else(PoisonError::into_inner))
    }

    // ---- setting up ----

    pub async fn add_project(&self, id: &str, name: &str, instructions: &str) {
        self.with(|state| {
            state.projects.insert(
                id.into(),
                Project {
                    id: id.into(),
                    workspace_id: "w1".into(),
                    name: name.into(),
                    instructions: instructions.into(),
                },
            );
        });
    }

    pub async fn add_instance(&self, id: &str, name: &str, model: &str, instructions: &str) {
        self.with(|state| {
            state.instances.push(Instance {
                id: id.into(),
                agent_id: "assistant".into(),
                name: name.into(),
                model: Some(model.into()),
                instructions: instructions.into(),
                paused: false,
            });
        });
    }

    pub async fn add_thread<'a>(
        &self,
        id: &str,
        project: &str,
        members: impl IntoIterator<Item = &'a str>,
    ) {
        let members = members.into_iter().map(str::to_owned).collect();
        self.with(|state| {
            state.threads.insert(
                ThreadId::from(id),
                ThreadRow {
                    project: project.into(),
                    members,
                },
            );
        });
    }

    pub async fn pause_instance(&self, id: &str) {
        self.with(|state| {
            for instance in state.instances.iter_mut().filter(|i| i.id == id) {
                instance.paused = true;
            }
        });
    }

    pub async fn add_notice(&self, project: &str, id: u64, body: &str) {
        self.with(|state| {
            state
                .notices
                .entry(project.into())
                .or_default()
                .push(Notice {
                    id,
                    posted_at: "2026-11-16".into(),
                    body: body.into(),
                });
        });
    }

    pub async fn add_agent_skill_dir(&self, agent: &str, dir: PathBuf) {
        self.with(|state| {
            state
                .agent_skill_dirs
                .entry(agent.into())
                .or_default()
                .push(dir);
        });
    }

    pub async fn add_instance_skill(&self, instance: &str, row: SkillRow, body: &str) {
        self.with(|state| {
            state.skill_bodies.insert(row.id.clone(), body.into());
            state
                .instance_skills
                .entry(instance.into())
                .or_default()
                .push(row);
        });
    }

    pub async fn add_connector(&self, instance: &str, row: ConnectorRow) {
        self.with(|state| {
            state
                .connectors
                .entry(instance.into())
                .or_default()
                .push(row);
        });
    }

    // ---- what the pages call ----

    /// The instance whose agent key is `key`, unless it is paused.
    pub async fn active_instance(&self, key: &str) -> Result<Option<Instance>, DbError> {
        Ok(self.with(|state| {
            state
                .instances
                .iter()
                .find(|instance| instance.key() == key && instance.is_active())
                .cloned()
        }))
    }

    pub async fn agent(&self, id: &str) -> Result<AgentRow, DbError> {
        self.with(|state| state.agents.get(id).cloned())
            .ok_or_else(|| DbError::NotFound(format!("agent {id}")))
    }

    pub async fn project_of(&self, thread: &ThreadId) -> Result<Project, DbError> {
        self.with(|state| {
            let row = state.threads.get(thread)?;
            state.projects.get(&row.project).cloned()
        })
        .ok_or_else(|| DbError::NotFound(format!("the project of thread {thread}")))
    }

    pub async fn workspace(&self, id: &str) -> Result<Workspace, DbError> {
        self.with(|state| state.workspaces.get(id).cloned())
            .ok_or_else(|| DbError::NotFound(format!("workspace {id}")))
    }

    /// The project's MEMORY.md: one line per document.
    pub async fn memory_index(&self, project: &ProjectId) -> Result<String, DbError> {
        Ok(self.with(|state| {
            let lines: Vec<String> = state
                .memory
                .iter()
                .filter(|(of, _)| of == project)
                .map(|(_, doc)| format!("- {}: {}", doc.path, doc.summary))
                .collect();
            format!("MEMORY.md\n{}", lines.join("\n"))
        }))
    }

    pub async fn threads_of(&self, project: &ProjectId) -> Result<Vec<ThreadId>, DbError> {
        Ok(self.with(|state| {
            let mut threads: Vec<ThreadId> = state
                .threads
                .iter()
                .filter(|(_, row)| &row.project == project)
                .map(|(id, _)| id.clone())
                .collect();
            threads.sort_by(|a, b| a.as_str().cmp(b.as_str()));
            threads
        }))
    }

    pub async fn memory_doc(
        &self,
        project: &ProjectId,
        path: &str,
    ) -> Result<Option<MemoryDoc>, DbError> {
        Ok(self.with(|state| {
            state
                .memory
                .iter()
                .find(|(of, doc)| of == project && doc.path == path)
                .map(|(_, doc)| doc.clone())
        }))
    }

    /// Writes a document; a body like the last one makes no new revision. The revision.
    pub async fn write_memory(
        &self,
        project: &ProjectId,
        path: &str,
        body: &str,
        summary: &str,
        by: &AgentKey,
        run: &RunId,
    ) -> Result<u32, DbError> {
        Ok(self.with(|state| {
            if let Some((_, doc)) = state
                .memory
                .iter_mut()
                .find(|(of, doc)| of == project && doc.path == path)
            {
                if doc.body != body {
                    doc.rev += 1;
                    doc.body = body.into();
                    doc.by = by.clone();
                    doc.run = run.clone();
                }
                return doc.rev;
            }
            state.memory.push((
                project.clone(),
                MemoryDoc {
                    path: path.into(),
                    body: body.into(),
                    summary: summary.into(),
                    rev: 1,
                    by: by.clone(),
                    run: run.clone(),
                },
            ));
            1
        }))
    }

    /// Adds the item unless one of the same run is there (`INSERT IGNORE` on the run's key).
    pub async fn insert_feed_once(&self, item: FeedItem) -> Result<(), DbError> {
        self.with(|state| {
            if !state
                .feed
                .iter()
                .any(|old| old.thread == item.thread && old.run == item.run)
            {
                state.feed.push(item);
            }
        });
        Ok(())
    }

    pub async fn feed_for(&self, user: &str) -> Vec<FeedItem> {
        self.with(|state| {
            state
                .feed
                .iter()
                .filter(|item| item.to.id() == user)
                .cloned()
                .collect()
        })
    }

    pub async fn notices(&self, project: &ProjectId, limit: usize) -> Result<Vec<Notice>, DbError> {
        Ok(self.with(|state| {
            let notices = state.notices.get(project).cloned().unwrap_or_default();
            notices.into_iter().rev().take(limit).rev().collect()
        }))
    }

    pub async fn require_member(&self, thread: &ThreadId, me: &User) -> Result<(), DbError> {
        if self.is_member(thread, &me.author()).await {
            Ok(())
        } else {
            Err(DbError::NotMember)
        }
    }

    pub async fn is_member(&self, thread: &ThreadId, who: &Author) -> bool {
        self.with(|state| {
            state
                .threads
                .get(thread)
                .is_some_and(|row| row.members.iter().any(|member| member == who.id()))
        })
    }

    pub async fn thread_members(&self, thread: &ThreadId) -> Result<Members, DbError> {
        self.with(|state| {
            let row = state.threads.get(thread)?;
            let users = row
                .members
                .iter()
                .filter(|member| member.starts_with("user:"))
                .cloned()
                .collect();
            let instances = row
                .members
                .iter()
                .filter_map(|member| {
                    state
                        .instances
                        .iter()
                        .find(|instance| instance.key() == member.as_str())
                        .cloned()
                })
                .collect();
            Some(Members { users, instances })
        })
        .ok_or_else(|| DbError::NotFound(format!("thread {thread}")))
    }

    /// A thread of one person and the assistant instance `budeul`.
    pub async fn is_assistant_thread(&self, thread: &ThreadId, me: &User) -> Result<bool, DbError> {
        let members = self.thread_members(thread).await?;
        Ok(members.users == [me.author().id().to_owned()]
            && members.instances.len() == 1
            && members.instances[0].id == "budeul")
    }

    /// How many runs were handed on without a person since the last person's message.
    pub async fn handoffs_since_person(&self, thread: &ThreadId) -> Result<u32, DbError> {
        Ok(self.with(|state| state.handoffs.get(thread).copied().unwrap_or(0)))
    }

    /// The thread's other instances named `@name` in `text`, in the order they appear.
    pub async fn called_in(
        &self,
        thread: &ThreadId,
        by: &AgentKey,
        text: &str,
    ) -> Result<Vec<AgentKey>, DbError> {
        let members = self.thread_members(thread).await?;
        let mut called: Vec<(usize, AgentKey)> = members
            .instances
            .iter()
            .filter(|instance| instance.is_active() && &instance.key() != by)
            .filter_map(|instance| {
                text.find(&format!("@{}", instance.name))
                    .map(|at| (at, instance.key()))
            })
            .collect();
        called.sort_by_key(|(at, _)| *at);
        if !called.is_empty() {
            self.with(|state| *state.handoffs.entry(thread.clone()).or_default() += 1);
        }
        Ok(called.into_iter().map(|(_, key)| key).collect())
    }

    pub async fn agent_skill_dirs(&self, agent: &str) -> Result<Vec<PathBuf>, DbError> {
        Ok(self.with(|state| {
            state
                .agent_skill_dirs
                .get(agent)
                .cloned()
                .unwrap_or_default()
        }))
    }

    pub async fn instance_skills(&self, instance: &str) -> Result<Vec<SkillRow>, DbError> {
        Ok(self.with(|state| {
            state
                .instance_skills
                .get(instance)
                .cloned()
                .unwrap_or_default()
        }))
    }

    /// A skill's body, read when the model reads the skill (examples/skills-and-toolsets.md
    /// lines 100–104; `Db: Clone`, so the loader clones it into its `async move` block).
    pub async fn skill_body(&self, id: String) -> Result<String, DbError> {
        self.with(|state| state.skill_bodies.get(&id).cloned())
            .ok_or(DbError::NotFound(format!("skill {id}")))
    }

    pub async fn connectors(&self, instance: &str) -> Result<Vec<ConnectorRow>, DbError> {
        Ok(self.with(|state| state.connectors.get(instance).cloned().unwrap_or_default()))
    }

    pub fn tokens(&self) -> Tokens {
        self.tokens.clone()
    }
}

// ---- examples/multi-agent.md lines 22–42, verbatim ----

#[rustfmt::skip] // added: the page's lines stay as written
impl Db {
    /// 사람의 새 메시지에 답할 인스턴스를, 불린 순서대로 고른다.
    pub async fn responders(&self, thread: &ThreadId, messages: &[Message]) -> Result<Vec<AgentKey>, DbError> {
        let members = self.thread_members(thread).await?;
        let live: Vec<&Instance> = members.instances.iter().filter(|i| i.is_active()).collect();

        // 사람 1명과 인스턴스 1개뿐이면 호명 없이 답한다. 새 메시지가 없으면(같은 요청이 다시 왔다) 아무도 답하지 않는다.
        if members.users.len() == 1 && members.instances.len() == 1 && !messages.is_empty() {
            return Ok(live.iter().map(|i| i.key()).collect());
        }

        // 그 밖에는 @이름으로 불린 인스턴스만, 메시지에 나온 순서대로.
        let text = messages.iter().map(Message::text).collect::<Vec<_>>().join("\n");
        let mut called: Vec<(usize, AgentKey)> = live
            .iter()
            .filter_map(|i| text.find(&format!("@{}", i.name)).map(|at| (at, i.key())))
            .collect();
        called.sort_by_key(|(at, _)| *at);
        Ok(called.into_iter().map(|(_, key)| key).collect())
    }
}
