//! Lets streamed text out at a steady rate.
//!
//! A model sends text in bursts. The pacer holds what a run emits in a queue and releases
//! it in order: an event that is not text goes out as soon as it reaches the front, and
//! text goes out a few characters at a time, as many as the pace allows since the last
//! tick. Order never changes, so a tool call that follows an answer appears after the
//! answer has been written out.
//!
//! The pacer does not sleep or read a clock. Its owner calls [`Pacer::tick`] with the time
//! that has passed, which keeps this file testable without waiting.

use std::collections::VecDeque;
use std::time::Duration;

use stonetread_core::event::RunEvent;
use stonetread_core::id::{MessageId, SubagentId};
use stonetread_core::streaming::{Pace, StreamingConfig};
use unicode_segmentation::UnicodeSegmentation;

/// Something to do, in order.
#[derive(Debug, PartialEq)]
pub(crate) enum Step {
    /// Publish this event.
    Emit(Option<SubagentId>, RunEvent),
    /// Everything pushed before the barrier with this token has been released.
    Barrier(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Text,
    Reasoning,
}

#[derive(Debug)]
enum Entry {
    Ready(Option<SubagentId>, RunEvent),
    Barrier(u64),
    /// Text of one message that is waiting to be let out.
    Paced { kind: Kind, subagent: Option<SubagentId>, message: MessageId, text: String, chars: usize },
}

/// Text that arrived together, and when the last of it has to be out.
#[derive(Debug, Clone, Copy)]
struct Batch {
    chars: usize,
    due: Duration,
}

#[derive(Debug)]
pub(crate) struct Pacer {
    text: Pace,
    reasoning: Pace,
    queue: VecDeque<Entry>,
    /// Characters earned and not yet let out. Below one between ticks.
    credit: f64,
    hurried: bool,
    /// Time as the pacer has been told it passed. Only differences matter.
    now: Duration,
    /// What is waiting of each kind, oldest first, with its deadline.
    due_text: VecDeque<Batch>,
    due_reasoning: VecDeque<Batch>,
}

impl Pacer {
    pub(crate) fn new(config: StreamingConfig) -> Self {
        Self {
            text: config.text,
            reasoning: config.reasoning,
            queue: VecDeque::new(),
            credit: 0.0,
            hurried: false,
            now: Duration::ZERO,
            due_text: VecDeque::new(),
            due_reasoning: VecDeque::new(),
        }
    }

    fn due(&mut self, kind: Kind) -> &mut VecDeque<Batch> {
        match kind {
            Kind::Text => &mut self.due_text,
            Kind::Reasoning => &mut self.due_reasoning,
        }
    }

    /// Takes `count` characters off the deadlines of `kind`, oldest first.
    fn settle(&mut self, kind: Kind, mut count: usize) {
        let due = self.due(kind);
        while count > 0 {
            let Some(front) = due.front_mut() else { break };
            let taken = front.chars.min(count);
            front.chars -= taken;
            count -= taken;
            if front.chars == 0 {
                due.pop_front();
            }
        }
    }

    fn pace(&self, kind: Kind) -> Pace {
        match kind {
            Kind::Text => self.text,
            Kind::Reasoning => self.reasoning,
        }
    }

    /// Adds an event to the end of the queue.
    pub(crate) fn push(&mut self, subagent: Option<SubagentId>, event: RunEvent) {
        let (kind, message, delta) = match event {
            RunEvent::TextDelta { message, delta } => (Kind::Text, message, delta),
            RunEvent::ReasoningDelta { message, delta } => (Kind::Reasoning, message, delta),
            other => return self.queue.push_back(Entry::Ready(subagent, other)),
        };
        if self.hurried || self.pace(kind) == Pace::Immediate {
            return self.queue.push_back(Entry::Ready(subagent, delta_event(kind, message, delta)));
        }
        let chars = delta.graphemes(true).count();
        if let Pace::Steady { max_lag, .. } = self.pace(kind) {
            let due = self.now + max_lag;
            self.due(kind).push_back(Batch { chars, due });
        }
        // More of the message that is already waiting at the back joins it.
        if let Some(Entry::Paced { kind: back_kind, subagent: back_subagent, message: back, text, chars: total }) =
            self.queue.back_mut()
            && *back_kind == kind
            && *back == message
            && *back_subagent == subagent
        {
            text.push_str(&delta);
            *total += chars;
            return;
        }
        self.queue.push_back(Entry::Paced { kind, subagent, message, text: delta, chars });
    }

    /// Adds a marker. [`Step::Barrier`] with this token comes out once everything before
    /// it has.
    pub(crate) fn barrier(&mut self, token: u64) {
        self.queue.push_back(Entry::Barrier(token));
    }

    /// Stops pacing: what is waiting goes out at the next call, and so does what comes
    /// after. Used when a run is stopped, so a person does not watch text that was already
    /// written trickle out.
    pub(crate) fn hurry(&mut self) {
        self.hurried = true;
    }

    /// Whether text is waiting at the front, so that time has to pass before more comes out.
    pub(crate) fn waiting(&self) -> bool {
        matches!(self.queue.front(), Some(Entry::Paced { .. })) && !self.hurried
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// What can go out now without waiting: everything up to the first text that is paced.
    pub(crate) fn ready(&mut self) -> Vec<Step> {
        let mut steps = Vec::new();
        loop {
            match self.queue.front() {
                Some(Entry::Paced { .. }) if !self.hurried => break,
                None => break,
                Some(_) => {}
            }
            match self.queue.pop_front() {
                Some(Entry::Ready(subagent, event)) => steps.push(Step::Emit(subagent, event)),
                Some(Entry::Barrier(token)) => steps.push(Step::Barrier(token)),
                Some(Entry::Paced { kind, subagent, message, text, chars }) => {
                    self.settle(kind, chars);
                    steps.push(Step::Emit(subagent, delta_event(kind, message, text)));
                }
                None => break,
            }
        }
        if self.queue.is_empty() {
            self.credit = 0.0;
            self.due_text.clear();
            self.due_reasoning.clear();
        }
        steps
    }

    /// Characters a second for the text at the front: its pace, or as much faster as it
    /// takes for everything waiting to be out by its deadline. Text that arrives at the
    /// pace is never hurried; a burst is, and only for as long as it takes to catch up.
    fn rate(&self, kind: Kind, step: Duration) -> f64 {
        let Pace::Steady { chars_per_second, .. } = self.pace(kind) else {
            return f64::INFINITY;
        };
        let due = match kind {
            Kind::Text => &self.due_text,
            Kind::Reasoning => &self.due_reasoning,
        };
        let mut ahead = 0usize;
        let mut needed = chars_per_second;
        for batch in due {
            ahead += batch.chars;
            // What is already late is let out over the coming step, not all at once.
            let left = batch.due.saturating_sub(self.now).max(step).as_secs_f64();
            #[allow(clippy::cast_precision_loss)] // A backlog is nowhere near 2^52 characters.
            let rate = ahead as f64 / left;
            needed = needed.max(rate);
        }
        needed.max(1.0)
    }

    /// Lets out what `elapsed` allows, and whatever becomes ready behind it.
    pub(crate) fn tick(&mut self, elapsed: Duration) -> Vec<Step> {
        let mut steps = self.ready();
        let mut earned = false;
        while let Some(Entry::Paced { kind, .. }) = self.queue.front() {
            let kind = *kind;
            if !earned {
                self.credit += self.rate(kind, elapsed) * elapsed.as_secs_f64();
                self.now += elapsed;
                earned = true;
            }
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // Credit is small and not negative.
            let allowed = self.credit.floor() as usize;
            if allowed == 0 {
                break;
            }
            let Some(Entry::Paced { subagent, message, text, chars, .. }) = self.queue.front_mut() else {
                break;
            };
            let (piece, taken) = take_graphemes(text, allowed);
            *chars = chars.saturating_sub(taken);
            #[allow(clippy::cast_precision_loss)]
            {
                self.credit -= taken as f64;
            }
            steps.push(Step::Emit(subagent.clone(), delta_event(kind, message.clone(), piece)));
            let finished = text.is_empty();
            self.settle(kind, taken);
            if finished {
                self.queue.pop_front();
                steps.extend(self.ready());
            }
        }
        if !self.waiting() {
            self.credit = 0.0;
        }
        steps
    }
}

fn delta_event(kind: Kind, message: MessageId, delta: String) -> RunEvent {
    match kind {
        Kind::Text => RunEvent::TextDelta { message, delta },
        Kind::Reasoning => RunEvent::ReasoningDelta { message, delta },
    }
}

/// Takes up to `count` characters off the front of `text`, as a person counts them: a
/// Hangul syllable, an emoji with its joiners, or a letter with its accents is one. Returns
/// what was taken and how many.
fn take_graphemes(text: &mut String, count: usize) -> (String, usize) {
    let mut taken = 0;
    let mut end = text.len();
    for (index, (start, _)) in text.grapheme_indices(true).enumerate() {
        if index == count {
            end = start;
            break;
        }
        taken = index + 1;
    }
    let rest = text.split_off(end);
    (std::mem::replace(text, rest), taken)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TICK: Duration = Duration::from_millis(100);

    fn text(delta: &str) -> RunEvent {
        RunEvent::TextDelta { message: "m".into(), delta: delta.into() }
    }

    fn deltas(steps: &[Step]) -> Vec<String> {
        steps
            .iter()
            .filter_map(|step| match step {
                Step::Emit(_, RunEvent::TextDelta { delta, .. } | RunEvent::ReasoningDelta { delta, .. }) => {
                    Some(delta.clone())
                }
                _ => None,
            })
            .collect()
    }

    fn steady(chars_per_second: f64) -> Pacer {
        Pacer::new(StreamingConfig {
            text: Pace::Steady { chars_per_second, max_lag: Duration::from_secs(60) },
            reasoning: Pace::Immediate,
        })
    }

    #[test]
    fn a_burst_comes_out_evenly() {
        let mut pacer = steady(50.0);
        // Three pieces at the same instant, as a model sends them.
        pacer.push(None, text("서울의 가을은 단"));
        pacer.push(None, text("풍으로 물든 고궁과"));
        pacer.push(None, text(" 한강이 어우러집니다."));
        assert!(pacer.ready().is_empty(), "nothing comes out before time passes");

        let mut pieces = Vec::new();
        while pacer.waiting() {
            pieces.extend(deltas(&pacer.tick(TICK)));
        }
        // 50 characters a second is five every tenth of a second.
        assert!(pieces[..pieces.len() - 1].iter().all(|piece| piece.chars().count() == 5), "{pieces:?}");
        assert_eq!(pieces.concat(), "서울의 가을은 단풍으로 물든 고궁과 한강이 어우러집니다.");
    }

    #[test]
    fn order_is_kept_across_text_and_other_events() {
        let mut pacer = steady(100.0);
        pacer.push(None, RunEvent::TextStarted { message: "m".into() });
        pacer.push(None, text("답입니다."));
        pacer.push(None, RunEvent::TextFinished { message: "m".into() });
        pacer.push(None, RunEvent::ToolCallFinished { call: "c".into() });
        pacer.barrier(7);

        assert_eq!(pacer.ready(), [Step::Emit(None, RunEvent::TextStarted { message: "m".into() })]);
        let steps = pacer.tick(Duration::from_secs(1));
        assert_eq!(
            steps,
            [
                Step::Emit(None, text("답입니다.")),
                Step::Emit(None, RunEvent::TextFinished { message: "m".into() }),
                Step::Emit(None, RunEvent::ToolCallFinished { call: "c".into() }),
                Step::Barrier(7),
            ]
        );
        assert!(pacer.is_empty());
    }

    #[test]
    fn a_burst_is_out_within_the_allowed_lag() {
        let mut pacer = Pacer::new(StreamingConfig {
            text: Pace::Steady { chars_per_second: 10.0, max_lag: Duration::from_secs(2) },
            reasoning: Pace::Immediate,
        });
        let burst = "가".repeat(1000);
        pacer.push(None, text(&burst));
        // 1000 characters with two seconds allowed: 500 a second, not 10, and evenly.
        let mut pieces = Vec::new();
        let mut ticks = 0;
        while pacer.waiting() {
            pieces.extend(deltas(&pacer.tick(TICK)));
            ticks += 1;
        }
        assert_eq!(ticks, 20, "two seconds of tenth-of-a-second ticks");
        assert!(pieces.iter().all(|piece| piece.chars().count() == 50), "{:?}", pieces.iter().map(String::len).collect::<Vec<_>>());
        assert_eq!(pieces.concat(), burst);

        // Text that follows at the pace is not hurried.
        pacer.push(None, text("천천히"));
        assert_eq!(deltas(&pacer.tick(TICK)), ["천"]);
    }

    #[test]
    fn a_model_that_keeps_writing_faster_is_followed_at_its_own_speed() {
        let mut pacer = Pacer::new(StreamingConfig {
            text: Pace::Steady { chars_per_second: 50.0, max_lag: Duration::from_secs(2) },
            reasoning: Pace::Immediate,
        });
        // 200 characters a second arrive for three seconds: four times the pace.
        let mut shown = 0;
        let mut per_tick = Vec::new();
        for _ in 0..30 {
            pacer.push(None, text(&"나".repeat(20)));
            let out: usize = deltas(&pacer.tick(TICK)).iter().map(|piece| piece.chars().count()).sum();
            per_tick.push(out);
            shown += out;
        }
        // It starts at the pace and speeds up as the deadlines come nearer, without jumps.
        assert_eq!(per_tick[0], 5);
        assert!(per_tick.windows(2).all(|pair| pair[1] + 1 >= pair[0] && pair[1] <= pair[0] + 2), "{per_tick:?}");
        assert!(per_tick[29] >= 15, "{per_tick:?}");
        // And the last of it is out two seconds after it arrived.
        let mut ticks_after = 0;
        while pacer.waiting() {
            shown += deltas(&pacer.tick(TICK)).iter().map(|piece| piece.chars().count()).sum::<usize>();
            ticks_after += 1;
        }
        assert_eq!(shown, 600);
        assert!(ticks_after <= 20, "{ticks_after} ticks to finish");
    }

    #[test]
    fn immediate_text_passes_straight_through() {
        let mut pacer = Pacer::new(StreamingConfig::IMMEDIATE);
        pacer.push(None, text("한 번에"));
        pacer.push(None, text(" 두 조각"));
        assert_eq!(deltas(&pacer.ready()), ["한 번에", " 두 조각"]);
    }

    #[test]
    fn each_kind_keeps_its_own_pace() {
        let mut pacer = steady(10.0);
        pacer.push(None, RunEvent::ReasoningDelta { message: "r".into(), delta: "생각은 바로".into() });
        pacer.push(None, text("답은 천천히"));
        assert_eq!(deltas(&pacer.ready()), ["생각은 바로"]);
        assert_eq!(deltas(&pacer.tick(TICK)), ["답"]);
    }

    #[test]
    fn hurrying_lets_everything_out() {
        let mut pacer = steady(1.0);
        pacer.push(None, text("이미 쓴 글은"));
        pacer.push(None, RunEvent::TextFinished { message: "m".into() });
        pacer.hurry();
        pacer.push(None, text(" 기다리지 않는다"));
        let steps = pacer.ready();
        assert_eq!(deltas(&steps), ["이미 쓴 글은", " 기다리지 않는다"]);
        assert!(!pacer.waiting() && pacer.is_empty());
    }

    #[test]
    fn never_splits_what_a_person_sees_as_one_character() {
        let mut family = "👨‍👩‍👧가e\u{301}나".to_owned();
        assert_eq!(take_graphemes(&mut family, 1), ("👨‍👩‍👧".to_owned(), 1));
        assert_eq!(take_graphemes(&mut family, 2), ("가e\u{301}".to_owned(), 2));
        assert_eq!(take_graphemes(&mut family, 9), ("나".to_owned(), 1));
        assert!(family.is_empty());
    }

    #[test]
    fn text_of_different_messages_or_helpers_is_not_joined() {
        let mut pacer = steady(1000.0);
        pacer.push(None, text("부모"));
        pacer.push(Some("sub".into()), text("도우미"));
        pacer.push(None, RunEvent::TextDelta { message: "other".into(), delta: "다른 글".into() });
        let steps = pacer.tick(Duration::from_secs(1));
        assert_eq!(
            steps,
            [
                Step::Emit(None, text("부모")),
                Step::Emit(Some("sub".into()), text("도우미")),
                Step::Emit(None, RunEvent::TextDelta { message: "other".into(), delta: "다른 글".into() }),
            ]
        );
    }

    #[test]
    fn idle_time_earns_nothing() {
        let mut pacer = steady(10.0);
        assert!(pacer.tick(Duration::from_secs(60)).is_empty());
        pacer.push(None, text("오래 쉰 뒤에도 한꺼번에 나오지 않는다"));
        assert_eq!(deltas(&pacer.tick(TICK)), ["오"]);
    }
}
