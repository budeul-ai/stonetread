//! Races between the two handles (`store` and `second`), each a bounded loop of `tokio::join!`
//! on a multi-thread runtime: R3, O2, O6, V3, A2, G3, K3. They pass trivially on a store with
//! one lock and give a database store's locking real cases. What only a database has (lock
//! waits, deadlock retries) is that store's own test.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use stonetread_core::{
    Answer, Fenced, GrantQuery, NewGrant, NotStartable, QuestionStatus, Remember, RequestOutcome,
    RunFinish, RunStatus, StartOutcome, ThreadId, ToolCallStarted, ToolCallStatus,
};

use super::Harness;
use super::build::{
    AGENT, KIM, LEASE, LEE, OBSERVER_HOLD, OTHER_AGENT, POD_1, POD_2, answering,
    approval_remembering, by_approval, call_of, draft, ended_on, events, finish, input, messages,
    new_run, queued, queued_runs, quiet, run, run_ref, running, said, start, start_by, thread,
};

/// How many times each race is run.
const ROUNDS: usize = 8;

/// R3: two requests for one thread, agent and requester at once: one queued run, one request
/// queued and the other absorbed, and both messages stored.
pub async fn r3_two_requests_of_one_person_make_one_queued_run(h: &Harness) {
    for round in 0..ROUNDS {
        let id = format!("t-{round}");
        let mut first = new_run(&id, "r-a", AGENT, Some(KIM));
        first.messages.push(said("m-a", "하나"));
        let mut second = new_run(&id, "r-b", AGENT, Some(KIM));
        second.messages.push(said("m-b", "둘"));
        let (x, y) = tokio::join!(
            h.store.request_run(first, &quiet),
            h.second.request_run(second, &quiet),
        );
        let mut hows = [x.unwrap().how, y.unwrap().how];
        hows.sort_by_key(|how| *how == RequestOutcome::Absorbed);
        assert_eq!(
            hows,
            [RequestOutcome::Queued, RequestOutcome::Absorbed],
            "round {round}"
        );
        assert_eq!(queued_runs(h, &id).await.len(), 1, "round {round}");
        assert_eq!(messages(h, &id).await.len(), 2, "round {round}");
    }
}

/// O2: two starts of two queued runs of one thread at once: one starts, the other is
/// `ThreadBusy`, and the thread names the one that started.
pub async fn o2_of_two_starts_in_one_thread_exactly_one_runs(h: &Harness) {
    for round in 0..ROUNDS {
        let id = format!("t-{round}");
        queued(h, &id, "r-a", AGENT, Some(KIM)).await;
        queued(h, &id, "r-b", OTHER_AGENT, Some(KIM)).await;
        let (ra, rb) = (run_ref(&id, "r-a"), run_ref(&id, "r-b"));
        let (x, y) = tokio::join!(
            h.store.start_run(&ra, start_by(POD_1)),
            h.second.start_run(&rb, start_by(POD_2)),
        );
        let (x, y) = (x.unwrap(), y.unwrap());
        let busy = StartOutcome::NotStartable(NotStartable::ThreadBusy);
        let winner = match (&x, &y) {
            (StartOutcome::Started(won), other) | (other, StartOutcome::Started(won))
                if *other == busy =>
            {
                won.run_id.clone()
            }
            _ => panic!("round {round}: {x:?} and {y:?}"),
        };
        let head = h.store.thread(&thread(&id)).await.unwrap().unwrap();
        assert_eq!(head.running_run, Some(winner), "round {round}");
    }
}

/// O6: two take-overs of a run whose lease passed at once: exactly one gets it.
pub async fn o6_of_two_take_overs_exactly_one_gets_the_run(h: &Harness) {
    for round in 0..ROUNDS {
        let id = format!("t-{round}");
        running(h, &id, "r-1", AGENT, Some(KIM)).await;
        h.advance(LEASE + Duration::from_secs(1));
        let taken = run_ref(&id, "r-1");
        let (x, y) = tokio::join!(
            h.store.take_over(&taken, POD_2, LEASE),
            h.second.take_over(&taken, "pod-3", LEASE),
        );
        let got = usize::from(x.unwrap().is_some()) + usize::from(y.unwrap().is_some());
        assert_eq!(got, 1, "round {round}");
        assert_eq!(run(h, &id, "r-1").await.attempt, 2, "round {round}");
    }
}

/// V3: two claims of one due observer row at once: one gets it.
pub async fn v3_of_two_claims_of_a_due_row_one_gets_it(h: &Harness) {
    for round in 0..ROUNDS {
        let id = format!("t-{round}");
        let mut writer = running(h, &id, "r-1", AGENT, Some(KIM)).await;
        let done = RunFinish {
            observers: vec!["feed".into()],
            ..finish(RunStatus::Succeeded)
        };
        writer.finish(&*h.store, done).await;
        h.advance(OBSERVER_HOLD + Duration::from_secs(1));
        let (x, y) = tokio::join!(
            h.store
                .claim_observer(&writer.run, "feed", Duration::from_secs(60)),
            h.second
                .claim_observer(&writer.run, "feed", Duration::from_secs(60)),
        );
        let got = usize::from(x.unwrap()) + usize::from(y.unwrap());
        assert_eq!(got, 1, "round {round}");
        h.store
            .observer_delivered(&writer.run, "feed")
            .await
            .unwrap();
    }
}

/// A2: two answers to one pending approval at once, both remembering: one is taken and the
/// other skipped, one live grant, the call approved; then two starts of the call with the same
/// fence: exactly one `Started`.
pub async fn a2_of_two_answers_one_is_taken_and_the_call_starts_once(h: &Harness) {
    for round in 0..ROUNDS {
        let id = format!("t-{round}");
        let asked = approval_remembering("call-1", &format!("mail.send.{round}"), false);
        ended_on(h, &id, "r-1", Some(KIM), "call-1", asked).await;
        let remember = || Answer::approve("call-1").remember(Remember::Thread);
        let (x, y) = tokio::join!(
            h.store
                .record_input(answering(&id, "user:jiyoung", vec![remember()]), &quiet),
            h.second
                .record_input(answering(&id, "user:hana", vec![remember()]), &quiet),
        );
        let (x, y) = (x.unwrap(), y.unwrap());
        assert_eq!(x.answered.len() + y.answered.len(), 1, "round {round}");
        assert_eq!(x.skipped.len() + y.skipped.len(), 1, "round {round}");
        let query = GrantQuery::new().thread(&ThreadId::from(&id));
        assert_eq!(
            h.store.grants(&query).await.unwrap().len(),
            1,
            "round {round}"
        );
        assert_eq!(
            call_of(h, &id, "call-1").await.status,
            ToolCallStatus::Approved
        );
        let carrier = x.continued.first().or(y.continued.first()).unwrap();
        let writer = start(h, &id, carrier.run_id.as_str()).await;
        let (x, y) = tokio::join!(
            h.store
                .start_tool_calls(&writer.run, writer.fence, vec![by_approval("call-1")]),
            h.second
                .start_tool_calls(&writer.run, writer.fence, vec![by_approval("call-1")]),
        );
        let started = [x.unwrap(), y.unwrap()]
            .into_iter()
            .filter(|out| *out == Fenced::Applied(vec![ToolCallStarted::Started]))
            .count();
        assert_eq!(started, 1, "round {round}");
    }
}

/// G3: two `put_grant` of the same five things at once: both succeed and one live row stays.
pub async fn g3_two_grants_of_the_same_five_things_make_one_live_row(h: &Harness) {
    queued(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    for round in 0..ROUNDS {
        let grant = |by: &str| {
            NewGrant::new(AGENT, format!("mail.send.{round}"))
                .requested_by(KIM)
                .thread(&ThreadId::from("t-1"))
                .granted_by(by)
        };
        let (x, y) = tokio::join!(
            h.store.put_grant(grant("user:jiyoung")),
            h.second.put_grant(grant("user:hana")),
        );
        let (x, y) = (x.unwrap(), y.unwrap());
        assert_eq!(x.id, y.id, "round {round}");
    }
    assert_eq!(
        h.store.grants(&GrantQuery::new()).await.unwrap().len(),
        ROUNDS
    );
}

/// K3: while one handle appends events and the other stores messages in one thread, a reader
/// never sees an event number before every lower one, and both logs end with no gap.
pub async fn k3_a_reader_never_sees_a_gap(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(LEE)).await;
    let done = AtomicBool::new(false);
    let reader = async {
        let mut reads = 0_u32;
        while !done.load(Ordering::SeqCst) {
            let seqs: Vec<u64> = h
                .store
                .events(&thread("t-1"), 0, None, 100_000)
                .await
                .unwrap()
                .iter()
                .map(|event| event.seq)
                .collect();
            assert_eq!(
                seqs,
                (1..=u64::try_from(seqs.len()).unwrap()).collect::<Vec<_>>()
            );
            reads += 1;
            tokio::task::yield_now().await;
        }
        reads
    };
    let writers = async {
        let events = async {
            for _ in 0..20 {
                writer
                    .flush(
                        &*h.store,
                        vec![draft("TEXT_MESSAGE_CONTENT"), draft("CUSTOM")],
                    )
                    .await;
            }
        };
        let news = async {
            for i in 0..10 {
                let mut sent = input("t-1", KIM);
                sent.messages.push(said(&format!("m-{i}"), "끼어든 말"));
                h.second.record_input(sent, &quiet).await.unwrap();
            }
        };
        tokio::join!(events, news);
        done.store(true, Ordering::SeqCst);
    };
    let (reads, ()) = tokio::join!(reader, writers);

    assert!(reads > 0);
    let all = events(h, "t-1").await;
    assert_eq!(
        all.iter().map(|event| event.seq).collect::<Vec<_>>(),
        (1..=u64::try_from(all.len()).unwrap()).collect::<Vec<_>>()
    );
    let stored: Vec<u64> = messages(h, "t-1")
        .await
        .iter()
        .map(|message| message.seq)
        .collect();
    assert_eq!(stored, (1..=10).collect::<Vec<u64>>());
}

/// RD8: while the second handle finishes runs that posted cards and answers those cards, every
/// `conversation` read on the first is one moment: the thread row's last message is the last
/// message read, every answered card's answer message is among the messages, and every answer
/// message read has its card answered.
pub async fn rd8_a_conversation_is_read_at_one_moment(h: &Harness) {
    let store = &*h.second;
    let done = AtomicBool::new(false);
    let writer = async {
        for round in 0..ROUNDS * 2 {
            let requester = format!("user:{round}");
            let run_id = format!("r-{round}");
            let call = format!("call-{round}");
            store
                .request_run(new_run("t-1", &run_id, AGENT, Some(&requester)), &quiet)
                .await
                .unwrap();
            let StartOutcome::Started(record) = store
                .start_run(&run_ref("t-1", &run_id), start_by(POD_2))
                .await
                .unwrap()
            else {
                panic!("{run_id} did not start");
            };
            let mut writer = super::build::Writer::of(&record);
            writer.call(store, &format!("a-{round}"), &[&call]).await;
            writer.post(store, super::build::posted(&call, 1)).await;
            writer.finish(store, finish(RunStatus::Succeeded)).await;
            let mut sent = input("t-1", &requester);
            sent.messages.push(super::build::answer_message(
                &format!("ans-{round}"),
                &format!("{call}:q1"),
                "네",
            ));
            store.record_input(sent, &quiet).await.unwrap();
            // A store that never waits would finish the loop before the reader runs once.
            tokio::task::yield_now().await;
        }
        done.store(true, Ordering::SeqCst);
    };
    let reader = async {
        let mut reads = 0_u32;
        loop {
            let finished = done.load(Ordering::SeqCst);
            if let Ok(read) = h.store.conversation(&thread("t-1")).await {
                let last = read.messages.last().map_or(0, |message| message.seq);
                assert_eq!(read.thread.last_message_seq, last);
                for question in &read.questions {
                    let answer = read.messages.iter().find(|message| {
                        message.question_id.as_ref() == Some(&question.question_id)
                    });
                    match question.status {
                        QuestionStatus::Answered => {
                            let answer = answer.unwrap();
                            assert_eq!(question.answer_message_seq, Some(answer.seq));
                        }
                        _ => assert!(answer.is_none(), "{:?}", question.question_id),
                    }
                }
                reads += 1;
            }
            if finished {
                break reads;
            }
            tokio::task::yield_now().await;
        }
    };
    let ((), reads) = tokio::join!(writer, reader);

    assert!(reads > 0);
    let read = h.store.conversation(&thread("t-1")).await.unwrap();
    assert_eq!(read.questions.len(), ROUNDS * 2);
    assert!(
        read.questions
            .iter()
            .all(|question| question.status == QuestionStatus::Answered)
    );
}
