//! An observer that records what it is told and can be told to fail or to hold its next call.

use std::collections::VecDeque;
use std::sync::Mutex;

use futures::future::BoxFuture;
use stonetread_core::{FinishedRun, ObserverError, RunFinishedHandler};

use super::hold::Hold;

enum Next {
    Fail,
    FailWith(String),
    Hold(Hold),
    Panic,
}

#[derive(Default)]
pub struct TestObserver {
    calls: Mutex<Vec<FinishedRun>>,
    next: Mutex<VecDeque<Next>>,
    always_fail: Mutex<bool>,
}

impl TestObserver {
    /// Every run it was told of, in the order the calls came.
    pub fn calls(&self) -> Vec<FinishedRun> {
        self.calls.lock().unwrap().clone()
    }

    pub fn count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    /// The next `n` calls fail.
    pub fn fail_next(&self, n: usize) {
        let mut next = self.next.lock().unwrap();
        for _ in 0..n {
            next.push_back(Next::Fail);
        }
    }

    /// The next call fails with this message.
    pub fn fail_next_with(&self, message: impl Into<String>) {
        self.next
            .lock()
            .unwrap()
            .push_back(Next::FailWith(message.into()));
    }

    pub fn fail_always(&self) {
        *self.always_fail.lock().unwrap() = true;
    }

    /// The next call panics.
    pub fn panic_next(&self) {
        self.next.lock().unwrap().push_back(Next::Panic);
    }

    /// The next call waits at the hold.
    pub fn hold_next(&self) -> Hold {
        let hold = Hold::new();
        self.next
            .lock()
            .unwrap()
            .push_back(Next::Hold(hold.clone()));
        hold
    }
}

impl RunFinishedHandler for TestObserver {
    fn run_finished<'a>(
        &'a self,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(run.clone());
            let next = self.next.lock().unwrap().pop_front();
            if *self.always_fail.lock().unwrap() {
                return Err(ObserverError::new("the observer is down"));
            }
            match next {
                Some(Next::Fail) => Err(ObserverError::new("the observer failed")),
                Some(Next::FailWith(message)) => Err(ObserverError::new(message)),
                Some(Next::Hold(hold)) => {
                    hold.wait().await;
                    Ok(())
                }
                Some(Next::Panic) => panic!("the observer panics, as asked"),
                None => Ok(()),
            }
        })
    }
}
