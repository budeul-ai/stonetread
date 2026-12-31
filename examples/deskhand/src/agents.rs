//! The two agents of a help desk thread, put together for each run: `support` talks to the
//! customer, `ops` acts on orders. Also the context source, the skills and the carrier
//! toolset (an MCP server).

use std::path::PathBuf;
use std::time::Duration;

use stonetread::mcp::McpToolset;
use stonetread::model::ModelParams;
use stonetread::prelude::*;
use stonetread::{
    AgentResolver, ContextAddition, ContextError, ContextSource, Instruction, RecentRuns,
    ResolveError, RunStart, callbacks::BoxFuture,
};

use crate::shop::Shop;
use crate::tools;

/// What the resolver needs besides the shop.
#[derive(Clone, Debug)]
pub struct DeskConfig {
    /// The model both agents use. `{agent}` in it becomes the agent's key, so a test can
    /// give each agent its own script (`scripted:{agent}`).
    pub model: String,
    /// Where the skill files are.
    pub skills_dir: PathBuf,
    /// The carrier's MCP server; no toolset when absent.
    pub carrier_url: Option<String>,
    /// The most output tokens per model request.
    pub max_tokens: u32,
}

/// The carrier accounts the help desk has connected, and the (demo) token of each. The token
/// is the application's: the framework asks for it on every call.
pub fn carrier_token(account: &str) -> Option<&'static str> {
    match account {
        "acme-east" => Some("demo-token-east-7f3a"),
        "acme-west" => Some("demo-token-west-91c2"),
        _ => None,
    }
}

/// Puts `support` and `ops` together for each run.
#[derive(Clone)]
pub struct Desk {
    pub shop: Shop,
    pub config: DeskConfig,
}

const SHOP_RULES: &str = "You work at the help desk of Teacup & Co, a small online shop that sells kitchenware. \
Two help desk agents share each thread: support (talks to the customer) and ops (acts on orders). \
Other participants' messages reach you as user messages that start with their name in brackets. \
Be brief: at most three sentences unless asked for more. Never invent order data; look it up.";

const SUPPORT: &str = "You are support. Answer the customer, look orders up, and confirm a shipping address with \
the confirm_address tool when the customer wants to change or check it. You cannot refund, add notes or touch \
stock. When an order needs an action (a refund, a note, a stock sync, a pickup), write one line that starts \
with @ops and says exactly what to do, with the order id and amount.";

const OPS: &str = "You are ops. You act on orders: refunds (refund_order, amounts in cents), order notes, stock \
syncs, reports, exports and carrier pickups (carrier__ tools). Do what was asked with the tools, then say in one \
or two sentences what you did. If a tool fails, say so plainly and do not retry more than once.";

impl Desk {
    async fn assemble(&self, start: &RunStart) -> Result<Agent, ResolveError> {
        let key = start.agent().as_str();
        let (name, role) = match key {
            "support" => ("Support", SUPPORT),
            "ops" => ("Ops", OPS),
            _ => return Err(ResolveError::not_found(start.agent())),
        };
        // A switch for S4: this agent's setup fails.
        if self.shop.flag_on(&format!("{key}_broken")).await {
            return Err(ResolveError::new(format!(
                "the configuration of {key} could not be read (switch {key}_broken)"
            )));
        }
        let max_steps = self
            .shop
            .flag(&format!("{key}_max_steps"))
            .await
            .ok()
            .flatten()
            .and_then(|v| v.parse().ok())
            .unwrap_or(20);
        let others: Vec<ThreadId> = match start.requested_by() {
            Some(who) => self
                .shop
                .threads_of(who.id())
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|t| {
                    start
                        .conversation_id()
                        .is_none_or(|thread| t != thread.as_str())
                })
                .map(ThreadId::from)
                .collect(),
            None => Vec::new(),
        };

        let mut agent = Agent::builder(start.agent().clone())
            .name(name)
            .model(self.config.model.replace("{agent}", key))
            // Thinking costs tokens of someone's plan; the help desk does not need it.
            .params(
                ModelParams::new()
                    .max_tokens(self.config.max_tokens)
                    .thinking(false),
            )
            .instruction(Instruction::new("shop", SHOP_RULES))
            .instruction(Instruction::new(
                "role",
                format!("{role}\nYour agent id is {key}."),
            ))
            .max_steps(max_steps)
            .context_source(Notices {
                shop: self.shop.clone(),
            })
            .tool(tools::lookup_order().with_target(self.shop.target().clone()))
            .tool(tools::check_warehouse)
            .tool(stonetread::tools::ask_user())
            // The person's other threads only: an empty list gives nothing.
            .context_source(RecentRuns::in_threads(others).limit(5));
        agent = match key {
            "support" => agent
                .tool(tools::list_orders().with_target(self.shop.target().clone()))
                .skills(self.skills()?),
            _ => {
                let ops = tools::OpsTools {
                    shop: self.shop.clone(),
                };
                agent = agent
                    .tool_group(ops.into_group())
                    .tool(tools::run_diagnostics);
                if let Some(url) = &self.config.carrier_url {
                    agent = agent.toolset(self.carrier(url).await?);
                }
                agent
            }
        };
        Ok(agent.build()?)
    }

    /// The support agent's skills: the refund policy is read lazily from its file when the
    /// model asks for it; the shipping FAQ is a skill directory.
    fn skills(&self) -> Result<Vec<Skill>, ResolveError> {
        let policy = self.config.skills_dir.join("refund-policy.md");
        let lazy = Skill::builder("refund-policy")
            .description("The shop's refund rules: who gets a refund, how much, and when. Read it before promising a refund.")
            .loader(move || {
                let policy = policy.clone();
                async move { tokio::fs::read_to_string(policy).await }
            })
            .build();
        let faq = Skill::from_dir(self.config.skills_dir.join("shipping-faq"))?;
        Ok(vec![lazy, faq])
    }

    /// The carrier's MCP server, on the account the help desk has switched to (app flag
    /// `carrier_account`). The account's owner approves the writes.
    async fn carrier(&self, url: &str) -> Result<McpToolset, ResolveError> {
        let account = self
            .shop
            .flag("carrier_account")
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| "acme-east".into());
        let owner = self
            .shop
            .flag("carrier_owner")
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| "user:sam".into());
        let token_account = account.clone();
        let label = account.clone();
        Ok(McpToolset::http("carrier", url)
            .account(&account)
            .account_owner(Author::new(owner))
            .credentials(move |_req| {
                let account = token_account.clone();
                async move { Ok::<_, ToolError>(carrier_token(&account).map(str::to_owned)) }
            })
            .gate(move |tool, _args, _cx| match tool.name() {
                "track_parcel" => PermissionDecision::Open,
                _ => PermissionDecision::approval(format!(
                    "Book a carrier pickup on account {label}?"
                ))
                .remember("carrier.write")
                .upto(stonetread::Remember::Always),
            })
            .idempotent(["track_parcel"])
            .timeout(Duration::from_secs(40))
            .build()?)
    }
}

impl AgentResolver for Desk {
    fn resolve<'a>(&'a self, start: &'a RunStart) -> BoxFuture<'a, Result<Agent, ResolveError>> {
        Box::pin(self.assemble(start))
    }
}

/// The shop's notices, as hidden messages. Fails while the switch `notices_broken` is on (S4).
pub struct Notices {
    pub shop: Shop,
}

impl ContextSource for Notices {
    fn before_run<'a>(
        &'a self,
        start: &'a RunStart,
    ) -> BoxFuture<'a, Result<ContextAddition, ContextError>> {
        Box::pin(async move {
            if self.shop.flag_on("notices_broken").await {
                return Err(ContextError::new(
                    "the notices service is down (switch notices_broken)",
                ));
            }
            let notice = self
                .shop
                .flag("notice")
                .await
                .map_err(ContextError::from_error)?;
            let messages = notice
                .map(|text| {
                    // The same id is given once per agent and thread, so returning it every time is fine.
                    let id: String = format!("notice-{}", text.len());
                    vec![Message::user(format!("Shop notice for {}: {text}", start.agent())).id(id)]
                })
                .unwrap_or_default();
            Ok(ContextAddition::new().messages(messages))
        })
    }
}
