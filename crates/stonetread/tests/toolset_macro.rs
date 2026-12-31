//! Method binding, typed inputs and state sharing through the public facade.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::tool_context;
use stonetread::{PermissionMode, PermissionSource, Remember, ToolTarget, ToolsetPolicy};

#[derive(serde::Deserialize, schemars::JsonSchema)]
struct Query {
    id: u32,
}

struct Service {
    target: ToolTarget,
    bindings: Arc<AtomicUsize>,
    calls: AtomicUsize,
}

#[toolset(name = "issues", description = "Issue operations", target = destination)]
impl Service {
    fn destination(&self) -> ToolTarget {
        self.bindings.fetch_add(1, Ordering::SeqCst);
        self.target.clone()
    }

    /// Search for issues.
    #[tool(name = "find", gate = Self::check_limit, idempotent)]
    async fn search(
        &self,
        cx: &ToolContext,
        prefix: Data<String>,
        /// Maximum result count.
        #[arg(default = 3, min = 1, max = 10)]
        limit: u32,
    ) -> ToolResult<String> {
        assert_eq!(cx.data::<String>(), &*prefix);
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        tokio::task::yield_now().await;
        Ok(format!("{}-{call}-{limit}", *prefix))
    }

    fn check_limit(args: &ServiceSearchArgs, _cx: &ToolContext) -> PermissionDecision {
        PermissionDecision::approval(format!("Search up to {} issues?", args.limit))
    }

    /// Resolve one issue.
    #[stonetread::tool(approval)]
    async fn resolve(&self, Input(query): Input<Query>) -> ToolResult<String> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        tokio::task::yield_now().await;
        Ok(format!("{}-{call}", query.id))
    }

    /// This disabled tool must not be registered or need an argument type.
    #[cfg(any())]
    #[tool(name = "find")]
    async fn disabled(&self, query: Input<Unavailable>) -> ToolResult<String> {
        unavailable()
    }
}

#[tokio::test]
async fn methods_keep_their_signatures_and_share_one_bound_instance() -> ToolResult<()> {
    let bindings = Arc::new(AtomicUsize::new(0));
    let target = ToolTarget::new("github", "org/repo").expect("valid destination");
    let service = Service {
        target: target.clone(),
        bindings: bindings.clone(),
        calls: AtomicUsize::new(0),
    };
    assert_eq!(service.resolve(Input(Query { id: 4 })).await?, "4-0");
    let tools = service
        .into_group()
        .defer(["resolve"])
        .expect("member exists")
        .into_tools();
    let [search, resolve] = tools.as_slice() else {
        panic!("expected only the two enabled tools");
    };
    assert_eq!(bindings.load(Ordering::SeqCst), 1);
    assert_eq!(search.target(), Some(&target));
    assert_eq!(resolve.target(), Some(&target));
    assert_eq!(search.name(), "issues__find");
    assert_eq!(search.description(), "Search for issues.");
    assert!(search.is_idempotent());
    assert_eq!(
        search.input_schema()["properties"],
        json!({"limit": {
            "type": "integer", "description": "Maximum result count.",
            "default": 3, "minimum": 1, "maximum": 10
        }})
    );
    assert_eq!(resolve.input_schema()["required"], json!(["id"]));
    assert!(resolve.member().expect("group metadata").deferred);
    let cx = tool_context("agent").data(String::from("v")).build();
    assert_eq!(
        search.check(&json!({}), &cx),
        PermissionDecision::approval("Search up to 3 issues?\nlimit=3 (default)")
    );
    assert!(search.call(cx.clone(), json!({"limit": 11})).await.is_err());
    assert_eq!(search.call(cx.clone(), json!({})).await?.content, "v-1-3");
    assert_eq!(
        search.call(cx.clone(), json!({"limit": 7})).await?.content,
        "v-2-7"
    );
    assert!(matches!(
        resolve.check(&json!({"id": 5}), &cx),
        PermissionDecision::Approval(_)
    ));
    assert_eq!(resolve.call(cx, json!({"id": 5})).await?.content, "5-3");
    assert_eq!(bindings.load(Ordering::SeqCst), 1);
    Ok(())
}

struct Legacy;

#[toolset(
    name = "legacy",
    description = "Legacy tools",
    flat_names = "preserve",
    stateless
)]
impl Legacy {
    /// Search.
    #[tool]
    async fn search(&self) -> ToolResult<&'static str> {
        tokio::task::yield_now().await;
        Ok("ready")
    }
}

#[tokio::test]
async fn migrating_a_function_can_preserve_its_public_name() -> ToolResult<()> {
    let tools = Legacy.into_tools();
    assert_eq!(tools[0].name(), "search");
    assert_eq!(tools[0].member().expect("group").namespace, "legacy");
    assert!(tools[0].target().is_none());
    assert_eq!(
        tools[0]
            .call(tool_context("agent").build(), json!({}))
            .await?
            .content,
        "ready"
    );
    Ok(())
}

struct Reports;

#[toolset(
    name = "reports",
    description = "Reports",
    stateless,
    approval(remember)
)]
#[allow(clippy::unused_async_trait_impl)] // The macro requires async methods.
impl Reports {
    /// Publish.
    #[tool]
    async fn publish(&self) -> ToolResult<String> {
        Ok("ok".into())
    }

    /// Inspect.
    #[tool(open)]
    async fn inspect(&self) -> ToolResult<String> {
        Ok("ok".into())
    }

    /// Review.
    #[tool(gate = Self::check)]
    async fn review(&self) -> ToolResult<String> {
        Ok("ok".into())
    }

    fn check(_: &ReportsReviewArgs, _: &ToolContext) -> PermissionDecision {
        PermissionDecision::Open
    }

    /// Archive.
    #[tool(approval)]
    async fn archive(&self) -> ToolResult<String> {
        Ok("ok".into())
    }
}

#[test]
fn group_defaults_use_final_names_and_only_undeclared_members() {
    let cx = tool_context("assistant").build();
    for (group, name) in [
        (Reports.into_group(), "reports__publish"),
        (Reports.into_group().preserve_names(), "publish"),
    ] {
        let tools = group.into_tools();
        let check = |i: usize| tools[i].check(&json!({}), &cx);
        let PermissionDecision::Approval(ask) = check(0) else {
            panic!("group approval")
        };
        assert_eq!(ask.offer().map(|offer| offer.key.as_str()), Some(name));
        assert_eq!(check(1), PermissionDecision::Open);
        assert_eq!(check(2), PermissionDecision::Open);
        let PermissionDecision::Approval(ask) = check(3) else {
            panic!("own approval")
        };
        assert!(ask.offer().is_none());
    }
}

#[test]
fn permission_inventory_distinguishes_declarations_and_key_candidates() -> stonetread::Result<()> {
    use stonetread::testing::ScriptedToolset;
    let set = ScriptedToolset::new("docs").policy(
        ToolsetPolicy::ask_with(Approval::new().remember_by_name())
            .open(["read"])
            .deny(["remove"], "no")
            .approval(
                ["create", "edit"],
                Approval::new()
                    .remember("write.v1:{tenant}:{project}")
                    .upto(Remember::Always),
            )
            .trust_read_only_hint(),
    );
    let app = Agent::builder("office")
        .model("scripted")
        .tool_group(Reports.into_group())
        .tool(Tool::builder("undecided").function(|_, _| async { Ok::<_, ToolError>("ok") }))
        .toolset(set.clone())
        .build()?;
    let entries = app.permissions();
    let one = |name: &str| {
        entries
            .iter()
            .find(|item| item.name == name)
            .expect("known policy")
    };
    assert_eq!(
        one("reports__publish").source,
        PermissionSource::Group("reports".into())
    );
    assert!(one("reports__publish").inherited);
    assert_eq!(
        one("reports__publish")
            .remember
            .as_ref()
            .expect("by name")
            .key,
        "reports__publish"
    );
    assert_eq!(one("reports__inspect").mode, PermissionMode::Open);
    assert_eq!(one("reports__review").mode, PermissionMode::Custom);
    assert_eq!(one("reports__archive").mode, PermissionMode::Approval);
    assert!(!one("reports__archive").inherited);
    assert_eq!(one("undecided").mode, PermissionMode::Undeclared);
    assert_eq!(one("docs__remove").mode, PermissionMode::Deny);
    assert_eq!(one("docs__read").mode, PermissionMode::Open);
    assert!(one("docs__*").trust_read_only_hint);
    assert!(
        one("docs__*")
            .remember
            .as_ref()
            .expect("by name")
            .matches_key("docs__other")
    );
    let matches: Vec<_> = entries
        .iter()
        .filter(|entry| {
            entry
                .remember
                .as_ref()
                .is_some_and(|info| info.matches_key("write.v1:i=12:site"))
        })
        .map(|e| e.name.as_str())
        .collect();
    assert_eq!(matches, ["docs__create", "docs__edit"]);
    let key = one("docs__edit").remember.as_ref().expect("template");
    for bad in [
        "write.v1:site",
        "write.v1:i=01:site",
        "write.v1:i=1:",
        "write.v1:t:x:y",
        "write.v1:i=0:팀",
    ] {
        assert!(!key.matches_key(bad), "{bad}");
    }
    assert_eq!(set.calls().len(), 0);
    Ok(())
}
