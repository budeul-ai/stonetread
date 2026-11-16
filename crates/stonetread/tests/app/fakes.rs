//! The application's services as tests replace them (examples/testing.md, tools.md): they
//! remember what they were asked and send nothing.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use stonetread::{AgentKey, Author, ThreadId, ToolError};
use tokio::sync::watch;

/// A fake service failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeError(pub String);

impl std::fmt::Display for FakeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for FakeError {}

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where a tool waits until the test lets it go. Cheap to clone.
#[derive(Clone)]
pub struct Hold {
    entered: watch::Sender<usize>,
    released: watch::Sender<bool>,
}

impl Default for Hold {
    fn default() -> Self {
        Self::new()
    }
}

impl Hold {
    pub fn new() -> Self {
        Self {
            entered: watch::Sender::new(0),
            released: watch::Sender::new(false),
        }
    }

    /// Resolves once something waits here (or has waited).
    pub async fn entered(&self) {
        let mut entered = self.entered.subscribe();
        let _ = entered.wait_for(|count| *count > 0).await;
    }

    /// How many times something came to wait here.
    pub fn times_entered(&self) -> usize {
        *self.entered.borrow()
    }

    /// Lets every waiter go, and every later one pass.
    pub fn release(&self) {
        self.released.send_replace(true);
    }

    /// Waits here until released.
    pub async fn wait(&self) {
        self.entered.send_modify(|count| *count += 1);
        let mut released = self.released.subscribe();
        let _ = released.wait_for(|released| *released).await;
    }
}

/// One mail the fake sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentMail {
    pub by: Option<Author>,
    pub to: String,
    pub subject: String,
    pub body: String,
}

/// A mail sender that remembers what it was asked to send.
#[derive(Clone, Default)]
pub struct Mailer {
    sent: Arc<Mutex<Vec<SentMail>>>,
    keys: Arc<Mutex<HashSet<String>>>,
    hold: Option<Hold>,
}

impl Mailer {
    pub fn fake() -> Self {
        Self::default()
    }

    /// Each send waits at `hold` first.
    pub fn holding(mut self, hold: Hold) -> Self {
        self.hold = Some(hold);
        self
    }

    pub fn sent(&self) -> Vec<SentMail> {
        locked(&self.sent).clone()
    }

    pub async fn send(
        &self,
        by: Option<&Author>,
        to: &str,
        subject: &str,
        body: &str,
    ) -> Result<(), FakeError> {
        if let Some(hold) = &self.hold {
            hold.wait().await;
        }
        locked(&self.sent).push(SentMail {
            by: by.cloned(),
            to: to.into(),
            subject: subject.into(),
            body: body.into(),
        });
        Ok(())
    }

    /// As `send`, but a second request with the same key sends nothing.
    pub async fn send_once(
        &self,
        key: &str,
        by: Option<&Author>,
        to: &str,
        subject: &str,
        body: &str,
    ) -> Result<(), FakeError> {
        if let Some(hold) = &self.hold {
            hold.wait().await;
        }
        if locked(&self.keys).insert(key.into()) {
            locked(&self.sent).push(SentMail {
                by: by.cloned(),
                to: to.into(),
                subject: subject.into(),
                body: body.into(),
            });
        }
        Ok(())
    }
}

/// One transfer the fake bank made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transfer {
    pub to: String,
    pub amount: u64,
    pub approver: Option<Author>,
}

#[derive(Clone, Default)]
pub struct Bank {
    transfers: Arc<Mutex<Vec<Transfer>>>,
}

impl Bank {
    pub fn fake() -> Self {
        Self::default()
    }

    pub fn transfers(&self) -> Vec<Transfer> {
        locked(&self.transfers).clone()
    }

    pub async fn transfer(
        &self,
        to: &str,
        amount: u64,
        approver: Option<&Author>,
    ) -> Result<(), FakeError> {
        locked(&self.transfers).push(Transfer {
            to: to.into(),
            amount,
            approver: approver.cloned(),
        });
        Ok(())
    }
}

#[derive(Clone, Default)]
pub struct Git {
    pushes: Arc<Mutex<Vec<(String, String)>>>,
}

impl Git {
    pub fn fake() -> Self {
        Self::default()
    }

    pub fn pushes(&self) -> Vec<(String, String)> {
        locked(&self.pushes).clone()
    }

    pub async fn push(&self, repo: &str, branch: &str) -> Result<(), FakeError> {
        locked(&self.pushes).push((repo.into(), branch.into()));
        Ok(())
    }
}

/// The project's documents, searched by the words they hold.
#[derive(Clone, Default)]
pub struct Docs {
    docs: Arc<Vec<String>>,
    searched: Arc<Mutex<Vec<(ThreadId, String, u32)>>>,
}

impl Docs {
    pub fn with<I, S>(docs: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            docs: Arc::new(docs.into_iter().map(Into::into).collect()),
            searched: Arc::default(),
        }
    }

    /// The searches made: the thread, the query and the limit.
    pub fn searched(&self) -> Vec<(ThreadId, String, u32)> {
        locked(&self.searched).clone()
    }

    pub async fn search(
        &self,
        thread: &ThreadId,
        query: &str,
        limit: u32,
    ) -> Result<Vec<String>, FakeError> {
        locked(&self.searched).push((thread.clone(), query.into(), limit));
        Ok(self
            .docs
            .iter()
            .filter(|doc| doc.contains(query))
            .take(limit as usize)
            .cloned()
            .collect())
    }
}

/// The tokens of the accounts instances are connected to.
#[derive(Clone, Default)]
pub struct Tokens {
    tokens: Arc<Mutex<HashMap<(AgentKey, String), String>>>,
}

impl Tokens {
    pub fn set(&self, agent: &str, service: &str, token: &str) {
        locked(&self.tokens).insert((agent.into(), service.into()), token.into());
    }

    /// The bearer token of `agent`'s account at `service`; `None`: none is connected
    /// (examples/skills-and-toolsets.md, 7.L9: `.credentials(f)` takes this type).
    pub async fn bearer_for(
        &self,
        agent: &AgentKey,
        service: &str,
    ) -> Result<Option<String>, ToolError> {
        Ok(locked(&self.tokens)
            .get(&(agent.clone(), service.to_owned()))
            .cloned())
    }
}
