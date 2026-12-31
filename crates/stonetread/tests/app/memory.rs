//! The application's agent assembly and memory policy: examples/memory.md's four blocks
//! (lines 26–73, 146–165, 211–256, 399–422) and examples/skills-and-toolsets.md's `Instances`
//! blocks (lines 79–124, 303–342, 425–441), verbatim, in one module.
//!
//! The pages' `impl Instances` blocks read the private field `self.db`, and lines 117–124 call the
//! private methods `skills` and `toolsets`; Rust allows that only within one module.

// Added: the application's own types, which the pages assume.
use super::{ConnectorRow, Db, FeedItem, FeedKind, Instance, ProjectId};

// ---- examples/memory.md lines 26–73 ----

use stonetread::prelude::*;
use stonetread::{
    AgentResolver, ContextAddition, ContextError, ContextSource, FinishedRun, Instruction,
    ObserverError, Outcome, RecentRuns, ResolveError, RunObserver, RunStart, callbacks::BoxFuture,
};

/// Agent Navigator의 인스턴스를 run마다 agent로 조립한다.
#[derive(Clone)]
pub struct Instances {
    db: Db,
}

impl Instances {
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    async fn assemble(&self, start: &RunStart) -> Result<Agent, ResolveError> {
        // 지웠거나 멈춘 인스턴스는 찾지 못한다(규칙 2).
        let Some(inst) = self.db.active_instance(start.agent().as_str()).await? else {
            return Err(ResolveError::not_found(start.agent()));
        };
        let base = self.db.agent(&inst.agent_id).await?; // 설치된 Agent의 기본값
        let thread = start
            .conversation_id()
            .ok_or_else(|| ResolveError::new("대화가 필요하다"))?;
        let project = self.db.project_of(thread).await?; // thread는 프로젝트 하나에 속한다
        let workspace = self.db.workspace(&project.workspace_id).await?;
        let index = self.db.memory_index(&project.id).await?; // MEMORY.md
        let others: Vec<ThreadId> = self
            .db
            .threads_of(&project.id)
            .await?
            .into_iter()
            .filter(|t| t != thread) // 이 thread의 일은 이미 대화에 있다
            .collect();

        Ok(Agent::builder(start.agent().clone())
            .name(&inst.name) // 표시 이름. "AA"
            .model(inst.model.as_deref().unwrap_or(&base.model))
            // 층은 이 순서로 쌓인다. 부딪칠 때 무엇을 따를지는 첫 층이 모델에게 알린다.
            .instruction(Instruction::new("workspace", workspace.preamble(&project)))
            .instruction(Instruction::new("agent", &base.instructions))
            .instruction(Instruction::new("instance", &inst.instructions))
            .instruction(Instruction::new("project", &project.instructions))
            .instruction(Instruction::new("memory", index))
            .tools([memory_read, memory_write])
            // 같은 프로젝트의 다른 thread에서 이 인스턴스가 끝낸 run들의 run 요약
            .context_source(RecentRuns::in_threads(others).limit(20))
            .build()?)
    }
}

impl AgentResolver for Instances {
    fn resolve<'a>(&'a self, start: &'a RunStart) -> BoxFuture<'a, Result<Agent, ResolveError>> {
        Box::pin(self.assemble(start))
    }
}

// ---- examples/memory.md lines 146–165 ----

/// 프로젝트 메모리의 문서 하나를 읽는다. path는 MEMORY.md 색인에 있는 이름이다.
#[tool(idempotent)]
async fn memory_read(cx: &ToolContext, path: String) -> ToolResult<String> {
    let db = cx.data::<Db>();
    let thread = cx
        .conversation_id()
        .ok_or_else(|| ToolError::new("대화가 필요하다"))?;
    let project = db.project_of(thread).await?;
    match db.memory_doc(&project.id, &path).await? {
        Some(doc) => Ok(doc.body),
        None => Err(ToolError::new(format!(
            "{path}는 이 프로젝트의 메모리에 없다"
        ))),
    }
}

/// 프로젝트 메모리의 문서 하나를 쓴다. 새 문서면 MEMORY.md 색인에 summary를 한 줄로 더한다.
#[tool(idempotent)]
async fn memory_write(
    cx: &ToolContext,
    path: String,
    body: String,
    summary: String,
) -> ToolResult<String> {
    let db = cx.data::<Db>();
    let thread = cx
        .conversation_id()
        .ok_or_else(|| ToolError::new("대화가 필요하다"))?;
    let project = db.project_of(thread).await?;
    // 판마다 누가(agent), 어느 run에서 고쳤는지 남긴다. 내용이 같으면 새 판을 만들지 않는다.
    let rev = db
        .write_memory(&project.id, &path, &body, &summary, cx.agent(), cx.run_id())
        .await?;
    Ok(format!("{path}를 {rev}판으로 저장했다"))
}

// ---- examples/memory.md lines 211–256 ----

/// 끝난 run을 시킨 사람의 피드에 "작업 완료"로 올린다.
#[derive(Clone)]
pub struct Feed {
    db: Db,
}

impl Feed {
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    async fn write(&self, run: &FinishedRun) -> Result<(), ObserverError> {
        let Some(thread) = run.scope.conversation_id() else {
            return Ok(());
        };
        // 끝까지 답한 run만 올린다. 승인을 기다리는 run은 "승인 요청" 항목이 따로 있다.
        if !matches!(run.outcome, Outcome::Succeeded) {
            return Ok(());
        }
        // 사람이 시키지 않은 run과, run 요약을 끈 agent의 run은 올리지 않는다.
        let (Some(to), Some(summary)) = (&run.requested_by, &run.run_summary) else {
            return Ok(());
        };
        // feed_items에는 (thread_id, run_id) 고유 키가 있다. 같은 run을 다시 전달해도 한 번만 저장한다.
        self.db
            .insert_feed_once(FeedItem {
                run: run.run_id.clone(),
                to: to.clone(),
                kind: FeedKind::Answer, // 화면 이름 "내 요청에 대한 답변"
                thread: thread.clone(),
                by: run.agent.clone(),
                request: summary.request.clone(),
                response: summary.response.clone(),
                at: run.finished_at,
            })
            .await?;
        Ok(())
    }
}

impl RunObserver for Feed {
    fn run_finished<'a>(
        &'a self,
        _runtime: &'a Runtime, // 피드를 쓰는 데는 필요 없다
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(self.write(run))
    }
}

// ---- examples/memory.md lines 399–422 ----

/// 프로젝트의 최근 공지를 숨은 메시지로 준다.
pub struct Notices {
    db: Db,
    project: ProjectId,
}

impl ContextSource for Notices {
    fn before_run<'a>(
        &'a self,
        _start: &'a RunStart,
    ) -> BoxFuture<'a, Result<ContextAddition, ContextError>> {
        Box::pin(async move {
            let notices = self.db.notices(&self.project, 10).await?;
            let messages = notices
                .into_iter()
                // 같은 id는 한 번만 들어간다. 그래서 매번 최근 것을 다 돌려줘도 된다.
                .map(|n| {
                    Message::user(format!("프로젝트 공지 ({}): {}", n.posted_at, n.body))
                        .id(format!("notice-{}", n.id))
                });
            Ok(ContextAddition::new().messages(messages))
        })
    }
}

// Instances::assemble에서 붙인다.
// .context_source(Notices { db: self.db.clone(), project: project.id.clone() })

/// `Notices` for the tests: its fields are private and the page builds it inside
/// `Instances::assemble` (line 422, a comment).
pub fn notices(db: Db, project: ProjectId) -> Notices {
    Notices { db, project }
}

// ---- examples/skills-and-toolsets.md lines 79–115 ----

use std::collections::BTreeMap;

/// 이 workspace에서 언제나 지킬 것. 짧아서 지침에 미리 싣는다.
fn house_rules() -> Skill {
    Skill::builder("house-rules")
        .description("이 workspace에서 지킬 것")
        .body("사람의 연락처와 계좌 번호는 적지 않는다.")
        .build()
        .preload()
}

impl Instances {
    async fn skills(&self, inst: &Instance) -> Result<Vec<Skill>, ResolveError> {
        let mut by_name = BTreeMap::new();

        // Agent의 기본 스킬. Agent를 만든 쪽이 디렉터리로 낸다.
        for dir in self.db.agent_skill_dirs(&inst.agent_id).await? {
            let skill = Skill::from_dir(dir)?;
            by_name.insert(skill.name().to_owned(), skill);
        }

        // 인스턴스가 더한 스킬. 이름과 설명만 읽어 두고, 본문은 모델이 읽을 때 가져온다.
        // 기본 스킬과 이름이 같으면 인스턴스의 것이 이긴다.
        for row in self.db.instance_skills(&inst.id).await? {
            let (db, id) = (self.db.clone(), row.id.clone());
            let skill = Skill::builder(&row.name)
                .description(&row.description)
                .loader(move || {
                    let (db, id) = (db.clone(), id.clone());
                    async move { db.skill_body(id).await }
                })
                .build();
            by_name.insert(row.name, skill);
        }

        // 앱의 규칙은 마지막에 넣어서 인스턴스가 덮지 못하게 한다.
        let rules = house_rules();
        by_name.insert(rules.name().to_owned(), rules);

        // 프레임워크는 같은 이름이 둘이면 거절한다. 그래서 하나로 정한 목록을 넘긴다.
        Ok(by_name.into_values().collect())
    }
}

// ---- examples/skills-and-toolsets.md lines 117–124 ----
// They cannot stand at item level (7.L7): the body of a method taking what they name.

impl Instances {
    pub async fn skills_block_1(
        &self,
        start: &RunStart,
        inst: Instance,
        base: super::AgentRow,
    ) -> Result<Agent, ResolveError> {
        // Instances::assemble 안에서. inst와 base(설치된 Agent의 기본값)는 앱의 기억 정책 페이지와 같다.
        Ok(Agent::builder(start.agent().clone())
            .name(&inst.name)
            .model(inst.model.as_deref().unwrap_or(&base.model)) // 모델이 없으면 build()가 받지 않는다
            // ... 지침과 메모리 도구는 앱의 기억 정책 페이지와 같다
            .skills(self.skills(&inst).await?)
            .toolsets(self.toolsets(&inst).await?) // 아래 "toolset"
            .build()?)
    }
}

// ---- examples/skills-and-toolsets.md lines 303–342 ----

use std::time::Duration;
use stonetread::mcp::McpToolset;

const NOTION_MCP: &str = "https://mcp.notion.example/mcp";

impl Instances {
    /// 인스턴스의 커넥터(소유자가 연결한 계정)마다 toolset 하나.
    async fn toolsets(&self, inst: &Instance) -> Result<Vec<McpToolset>, ResolveError> {
        let mut out = Vec::new();
        for conn in self.db.connectors(&inst.id).await? {
            if conn.kind != "notion" {
                continue;
            }
            let tokens = self.db.tokens();
            let account = conn.account.clone(); // "jiyoung@example.com"
            out.push(
                McpToolset::http("notion", NOTION_MCP)
                    .account(&conn.account) // 질문과 tool call에 실리고, 실행 직전에 다시 견준다
                    .account_owner(Author::new(&conn.owner)) // "user:jiyoung". 승인은 기본으로 이 사람이 한다
                    // 토큰은 앱이 갖고 있다. 이 agent(인스턴스)에 연결된 계정의 것을 호출마다 준다.
                    .credentials(move |req| {
                        let tokens = tokens.clone();
                        // Result<Option<String>, ToolError>을 돌려준다. None이면 토큰 없이 보낸다
                        async move { tokens.bearer_for(req.agent(), "notion").await }
                    })
                    .tools(["search", "fetch", "create_page"]) // 이 셋만 모델에 보인다
                    .gate(move |tool, _args, _cx| match tool.name() {
                        "search" | "fetch" => PermissionDecision::Open, // 읽기는 묻지 않는다
                        // 쓰는 도구는 묻는다. 키 하나를 나눠 쓰므로 한 번 "계속"이라고 하면 함께 묻지 않는다.
                        _ => PermissionDecision::approval(format!(
                            "{account}의 Notion 계정으로 {}을 실행할까요?",
                            tool.name()
                        ))
                        .remember("notion.write"),
                    })
                    .idempotent(["search", "fetch"]) // 결과를 모를 때 다시 불러도 되는 것
                    .timeout(Duration::from_secs(30))
                    .build()?,
            );
        }
        Ok(out)
    }
}

// ---- examples/skills-and-toolsets.md lines 425–441 ----

const GITHUB_MCP: &str = "https://api.githubcopilot.com/mcp/";

fn github(db: &Db, conn: &ConnectorRow) -> Result<McpToolset, ResolveError> {
    let tokens = db.tokens();
    Ok(McpToolset::http("github", GITHUB_MCP)
        .account(&conn.account) // "jiyoung"
        .account_owner(Author::new(&conn.owner))
        // 개인 액세스 토큰을 bearer 토큰으로 싣는다. 비밀은 credentials로만 준다.
        .credentials(move |req| {
            let tokens = tokens.clone();
            async move { tokens.bearer_for(req.agent(), "github").await }
        })
        .header("X-MCP-Toolsets", "repos,issues") // 이 두 묶음의 도구만 받는다
        .header("X-MCP-Readonly", "true") // 읽기만 하는 도구
        .gate(|_tool, _args, _cx| PermissionDecision::Open) // 읽기 전용이라 묻지 않는다
        .build()?)
}

/// `github` for the tests: the page's function is private.
pub fn github_toolset(db: &Db, conn: &ConnectorRow) -> Result<McpToolset, ResolveError> {
    github(db, conn)
}

/// The pages' private methods, for the tests.
impl Instances {
    pub async fn skills_of(&self, inst: &Instance) -> Result<Vec<Skill>, ResolveError> {
        self.skills(inst).await
    }

    pub async fn toolsets_of(&self, inst: &Instance) -> Result<Vec<McpToolset>, ResolveError> {
        self.toolsets(inst).await
    }
}
