//! examples/multi-agent.md's `Handoff` (lines 214–258), verbatim. The rest of that block
//! (lines 260–271, statements) is `multi_agent_block_4_main` in `tests/example_multi_agent.rs`
//! (7.L4).

// Added: the application's own type, which the page assumes.
use super::Db;

use stonetread::prelude::*;
use stonetread::{FinishedRun, ObserverError, Outcome, RunObserver, callbacks::BoxFuture};

/// 인스턴스의 답이 다른 인스턴스를 부르면 그 인스턴스의 run을 시작한다.
#[derive(Clone)]
pub struct Handoff {
    db: Db,
}

impl Handoff {
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    async fn pass(&self, runtime: &Runtime, run: &FinishedRun) -> Result<(), ObserverError> {
        let Some(thread) = run.scope.conversation_id() else {
            return Ok(());
        };
        // 끝까지 답한 run만 넘긴다. 멈췄거나 실패한 run은 다음 agent를 부르지 않는다.
        if !matches!(run.outcome, Outcome::Succeeded) {
            return Ok(());
        }
        // 사람이 끼지 않고 넘긴 횟수를 센다. 둘이 서로를 끝없이 부르지 않게 한다.
        if self.db.handoffs_since_person(thread).await? >= 5 {
            return Ok(());
        }
        // 인스턴스의 말에서는 @이름만 센다. 자기 자신은 뺀다.
        for agent in self.db.called_in(thread, &run.agent, &run.text()).await? {
            let mut request = RunRequest::new(thread, agent.clone())
                // 두 번 불려도 run은 하나다. 같은 id의 run이 있으면 그 handle이 돌아오고 아무것도 시작하지 않는다.
                .run_id(format!("{}-{}", run.run_id, agent));
            if let Some(who) = &run.requested_by {
                request = request.requested_by(who.clone()); // 시킨 사람을 물려준다
            }
            runtime.run(request).await?;
        }
        Ok(())
    }
}

impl RunObserver for Handoff {
    fn run_finished<'a>(
        &'a self,
        runtime: &'a Runtime,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(self.pass(runtime, run))
    }
}
