//! Lets streamed text out at a steady rate (runtime.md "이벤트 쓰기와 속도": "속도").
//!
//! A model sends text in bursts. The throttle holds what a run emits in a queue and lets it out
//! in order: an event that is not text or reasoning goes out as soon as it reaches the front,
//! and text goes out a few characters at a time, as many as the speed allows since the last
//! tick. Order never changes, so a tool call that follows an answer goes out after the answer.
//! Text and reasoning go at the one speed; tool call arguments are not paced (runtime.md: "속도는
//! 하나이고 생각(reasoning)도 같은 속도로 나간다. tool call의 인자는 속도를 맞추지 않는다").
//!
//! The throttle does not sleep or read a clock. The write cycle calls [`OutputThrottle::tick`]
//! with the time that has passed.

use std::collections::VecDeque;
use std::time::Duration;

use stonetread_core::{MessageId, OutputSpeed, RunEvent};
use unicode_segmentation::UnicodeSegmentation;

/// What comes out, in order.
#[derive(Debug, PartialEq)]
pub(crate) enum Out {
    /// An event to translate and write.
    Event(RunEvent),
    /// Everything pushed before the barrier with this token has come out.
    Barrier(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Text,
    Reasoning,
}

#[derive(Debug)]
enum Entry {
    Ready(RunEvent),
    Barrier(u64),
    /// Text of one message waiting to be let out, at the rate in force when it was pushed.
    Paced {
        kind: Kind,
        message: MessageId,
        text: String,
        chars: usize,
        chars_per_sec: f64,
    },
}

/// Text that arrived together, and when the last of it has to be out.
#[derive(Debug, Clone, Copy)]
struct Batch {
    chars: usize,
    due: Duration,
}

#[derive(Debug)]
pub(crate) struct OutputThrottle {
    speed: OutputSpeed,
    queue: VecDeque<Entry>,
    /// Characters earned and not yet let out. Below one between ticks.
    credit: f64,
    hurried: bool,
    /// Time as the throttle has been told it passed. Only differences matter.
    now: Duration,
    /// What is waiting of each kind, oldest first, with its deadline.
    due_text: VecDeque<Batch>,
    due_reasoning: VecDeque<Batch>,
    /// Events pushed and not yet let out.
    backlog: usize,
}

impl OutputThrottle {
    pub(crate) fn new(speed: OutputSpeed) -> Self {
        Self {
            speed,
            queue: VecDeque::new(),
            credit: 0.0,
            hurried: false,
            now: Duration::ZERO,
            due_text: VecDeque::new(),
            due_reasoning: VecDeque::new(),
            backlog: 0,
        }
    }

    /// Applies to deltas pushed after this call; what is already waiting keeps its rate.
    pub(crate) fn set_speed(&mut self, speed: OutputSpeed) {
        self.speed = speed;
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

    /// Adds an event to the end of the queue.
    pub(crate) fn push(&mut self, event: RunEvent) {
        self.backlog += 1;
        let (kind, message, delta) = match event {
            RunEvent::TextDelta { message, delta } => (Kind::Text, message, delta),
            RunEvent::ReasoningDelta { message, delta } => (Kind::Reasoning, message, delta),
            other => return self.queue.push_back(Entry::Ready(other)),
        };
        let OutputSpeed::CharsPerSec {
            chars_per_sec,
            max_lag,
        } = self.speed
        else {
            return self
                .queue
                .push_back(Entry::Ready(delta_event(kind, message, delta)));
        };
        if self.hurried {
            return self
                .queue
                .push_back(Entry::Ready(delta_event(kind, message, delta)));
        }
        let chars = delta.graphemes(true).count();
        let due = self.now.saturating_add(max_lag);
        self.due(kind).push_back(Batch { chars, due });
        // More of the message that is already waiting at the back joins it.
        if let Some(Entry::Paced {
            kind: back_kind,
            message: back,
            text,
            chars: total,
            chars_per_sec: back_rate,
        }) = self.queue.back_mut()
            && *back_kind == kind
            && *back == message
            && back_rate.total_cmp(&chars_per_sec).is_eq()
        {
            text.push_str(&delta);
            *total += chars;
            // The joined delta is one queued event, not two.
            self.backlog -= 1;
            return;
        }
        self.queue.push_back(Entry::Paced {
            kind,
            message,
            text: delta,
            chars,
            chars_per_sec,
        });
    }

    /// Adds a marker. [`Out::Barrier`] with this token comes out once everything before it has.
    pub(crate) fn barrier(&mut self, token: u64) {
        self.queue.push_back(Entry::Barrier(token));
    }

    /// Stops pacing: what is waiting goes out at the next call, and so does what comes after
    /// (runtime.md "중지": "아직 나가지 않은 글을 바로 내보내고").
    pub(crate) fn hurry(&mut self) {
        self.hurried = true;
    }

    /// Whether text is waiting at the front, so that time has to pass before more comes out.
    pub(crate) fn waiting(&self) -> bool {
        matches!(self.queue.front(), Some(Entry::Paced { .. })) && !self.hurried
    }

    /// Events pushed and not yet let out (for the backlog limit). Deltas of one message that
    /// joined count once.
    pub(crate) fn backlog(&self) -> usize {
        self.backlog
    }

    /// What can go out now without waiting: everything up to the first text that is paced.
    pub(crate) fn ready(&mut self) -> Vec<Out> {
        let mut outs = Vec::new();
        loop {
            match self.queue.front() {
                Some(Entry::Paced { .. }) if !self.hurried => break,
                None => break,
                Some(_) => {}
            }
            match self.queue.pop_front() {
                Some(Entry::Ready(event)) => {
                    self.backlog -= 1;
                    outs.push(Out::Event(event));
                }
                Some(Entry::Barrier(token)) => outs.push(Out::Barrier(token)),
                Some(Entry::Paced {
                    kind,
                    message,
                    text,
                    chars,
                    ..
                }) => {
                    self.backlog -= 1;
                    self.settle(kind, chars);
                    outs.push(Out::Event(delta_event(kind, message, text)));
                }
                None => break,
            }
        }
        if self.queue.is_empty() {
            self.credit = 0.0;
            self.due_text.clear();
            self.due_reasoning.clear();
        }
        outs
    }

    /// Characters a second for the text at the front: its speed, or as much faster as it takes
    /// for everything waiting of its kind to be out by its deadline. Text that arrives at the
    /// speed is never hurried; a burst is, and only for as long as it takes to catch up.
    fn rate(&self, kind: Kind, chars_per_sec: f64, step: Duration) -> f64 {
        let due = match kind {
            Kind::Text => &self.due_text,
            Kind::Reasoning => &self.due_reasoning,
        };
        let mut ahead = 0usize;
        let mut needed = chars_per_sec;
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
    pub(crate) fn tick(&mut self, elapsed: Duration) -> Vec<Out> {
        let mut outs = self.ready();
        let mut earned = false;
        while let Some(Entry::Paced {
            kind,
            chars_per_sec,
            ..
        }) = self.queue.front()
        {
            let (kind, chars_per_sec) = (*kind, *chars_per_sec);
            if !earned {
                self.credit += self.rate(kind, chars_per_sec, elapsed) * elapsed.as_secs_f64();
                self.now = self.now.saturating_add(elapsed);
                earned = true;
            }
            // Credit is small and never negative.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let allowed = self.credit.floor() as usize;
            if allowed == 0 {
                break;
            }
            let Some(Entry::Paced {
                message,
                text,
                chars,
                ..
            }) = self.queue.front_mut()
            else {
                break;
            };
            let (piece, taken) = take_graphemes(text, allowed);
            *chars = chars.saturating_sub(taken);
            let message = message.clone();
            let finished = text.is_empty();
            #[allow(clippy::cast_precision_loss)]
            {
                self.credit -= taken as f64;
            }
            outs.push(Out::Event(delta_event(kind, message, piece)));
            self.settle(kind, taken);
            if finished {
                self.queue.pop_front();
                self.backlog -= 1;
                outs.extend(self.ready());
            }
        }
        if !self.waiting() {
            self.credit = 0.0;
        }
        outs
    }
}

fn delta_event(kind: Kind, message: MessageId, delta: String) -> RunEvent {
    match kind {
        Kind::Text => RunEvent::TextDelta { message, delta },
        Kind::Reasoning => RunEvent::ReasoningDelta { message, delta },
    }
}

/// Takes up to `count` characters off the front of `text`, as a person counts them: a Hangul
/// syllable, an emoji with its joiners, or a letter with its accents is one. Returns what was
/// taken and how many.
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
        RunEvent::TextDelta {
            message: "m".into(),
            delta: delta.into(),
        }
    }

    fn finished(message: &str) -> RunEvent {
        RunEvent::TextFinished {
            message: message.into(),
            incomplete: false,
        }
    }

    fn deltas(outs: &[Out]) -> Vec<String> {
        outs.iter()
            .filter_map(|out| match out {
                Out::Event(
                    RunEvent::TextDelta { delta, .. } | RunEvent::ReasoningDelta { delta, .. },
                ) => Some(delta.clone()),
                _ => None,
            })
            .collect()
    }

    fn steady(chars_per_sec: f64) -> OutputThrottle {
        OutputThrottle::new(
            OutputSpeed::chars_per_sec(chars_per_sec).max_lag(Duration::from_mins(1)),
        )
    }

    #[test]
    fn a_burst_comes_out_evenly() {
        let mut throttle = steady(50.0);
        // Three pieces at the same instant, as a model sends them.
        throttle.push(text("서울의 가을은 단"));
        throttle.push(text("풍으로 물든 고궁과"));
        throttle.push(text(" 한강이 어우러집니다."));
        assert!(
            throttle.ready().is_empty(),
            "nothing comes out before time passes"
        );

        let mut pieces = Vec::new();
        while throttle.waiting() {
            pieces.extend(deltas(&throttle.tick(TICK)));
        }
        // 50 characters a second is five every tenth of a second.
        assert!(
            pieces[..pieces.len() - 1]
                .iter()
                .all(|piece| piece.chars().count() == 5),
            "{pieces:?}"
        );
        assert_eq!(
            pieces.concat(),
            "서울의 가을은 단풍으로 물든 고궁과 한강이 어우러집니다."
        );
    }

    #[test]
    fn order_is_kept_across_text_and_other_events() {
        let mut throttle = steady(100.0);
        throttle.push(RunEvent::TextStarted {
            message: "m".into(),
        });
        throttle.push(text("답입니다."));
        throttle.push(finished("m"));
        throttle.push(RunEvent::ToolCallFinished { call: "c".into() });
        throttle.barrier(7);

        assert_eq!(
            throttle.ready(),
            [Out::Event(RunEvent::TextStarted {
                message: "m".into()
            })]
        );
        let outs = throttle.tick(Duration::from_secs(1));
        assert_eq!(
            outs,
            [
                Out::Event(text("답입니다.")),
                Out::Event(finished("m")),
                Out::Event(RunEvent::ToolCallFinished { call: "c".into() }),
                Out::Barrier(7),
            ]
        );
        assert_eq!(throttle.backlog(), 0);
    }

    #[test]
    fn a_burst_is_out_within_the_allowed_lag() {
        let mut throttle =
            OutputThrottle::new(OutputSpeed::chars_per_sec(10).max_lag(Duration::from_secs(2)));
        let burst = "가".repeat(1000);
        throttle.push(text(&burst));
        // 1000 characters with two seconds allowed: 500 a second, not 10, and evenly.
        let mut pieces = Vec::new();
        let mut ticks = 0;
        while throttle.waiting() {
            pieces.extend(deltas(&throttle.tick(TICK)));
            ticks += 1;
        }
        assert_eq!(ticks, 20, "two seconds of tenth-of-a-second ticks");
        assert!(
            pieces.iter().all(|piece| piece.chars().count() == 50),
            "{:?}",
            pieces.iter().map(String::len).collect::<Vec<_>>()
        );
        assert_eq!(pieces.concat(), burst);

        // Text that follows at the speed is not hurried.
        throttle.push(text("천천히"));
        assert_eq!(deltas(&throttle.tick(TICK)), ["천"]);
    }

    #[test]
    fn a_model_that_keeps_writing_faster_is_followed_at_its_own_speed() {
        let mut throttle =
            OutputThrottle::new(OutputSpeed::chars_per_sec(50).max_lag(Duration::from_secs(2)));
        // 200 characters a second arrive for three seconds: four times the speed.
        let mut shown = 0;
        let mut per_tick = Vec::new();
        for _ in 0..30 {
            throttle.push(text(&"나".repeat(20)));
            let out: usize = deltas(&throttle.tick(TICK))
                .iter()
                .map(|piece| piece.chars().count())
                .sum();
            per_tick.push(out);
            shown += out;
        }
        // It starts at the speed and speeds up as the deadlines come nearer, without jumps.
        assert_eq!(per_tick[0], 5);
        assert!(
            per_tick
                .windows(2)
                .all(|pair| pair[1] + 1 >= pair[0] && pair[1] <= pair[0] + 2),
            "{per_tick:?}"
        );
        assert!(per_tick[29] >= 15, "{per_tick:?}");
        // And the last of it is out two seconds after it arrived.
        let mut ticks_after = 0;
        while throttle.waiting() {
            shown += deltas(&throttle.tick(TICK))
                .iter()
                .map(|piece| piece.chars().count())
                .sum::<usize>();
            ticks_after += 1;
        }
        assert_eq!(shown, 600);
        assert!(ticks_after <= 20, "{ticks_after} ticks to finish");
    }

    #[test]
    fn unlimited_text_passes_straight_through() {
        let mut throttle = OutputThrottle::new(OutputSpeed::Unlimited);
        throttle.push(text("한 번에"));
        throttle.push(text(" 두 조각"));
        assert_eq!(deltas(&throttle.ready()), ["한 번에", " 두 조각"]);
    }

    #[test]
    fn reasoning_is_paced_like_text() {
        let mut throttle = steady(10.0);
        throttle.push(RunEvent::ReasoningDelta {
            message: "r".into(),
            delta: "생각도 천천히".into(),
        });
        throttle.push(text("답도 천천히"));
        assert_eq!(deltas(&throttle.ready()), [] as [String; 0]);
        assert_eq!(deltas(&throttle.tick(TICK)), ["생"]);
    }

    #[test]
    fn hurrying_lets_everything_out() {
        let mut throttle = steady(1.0);
        throttle.push(text("이미 쓴 글은"));
        throttle.push(finished("m"));
        throttle.hurry();
        throttle.push(text(" 기다리지 않는다"));
        let outs = throttle.ready();
        assert_eq!(deltas(&outs), ["이미 쓴 글은", " 기다리지 않는다"]);
        assert!(!throttle.waiting());
        assert_eq!(throttle.backlog(), 0);
    }

    #[test]
    fn never_splits_what_a_person_sees_as_one_character() {
        let mut family = "👨‍👩‍👧가e\u{301}나".to_owned();
        assert_eq!(take_graphemes(&mut family, 1), ("👨‍👩‍👧".to_owned(), 1));
        assert_eq!(take_graphemes(&mut family, 2), ("가e\u{301}".to_owned(), 2));
        assert_eq!(take_graphemes(&mut family, 9), ("나".to_owned(), 1));
        assert_eq!(family, "");
    }

    #[test]
    fn text_of_different_messages_is_not_joined() {
        let mut throttle = steady(1000.0);
        throttle.push(text("하나"));
        throttle.push(RunEvent::TextDelta {
            message: "other".into(),
            delta: "다른 글".into(),
        });
        throttle.push(text("다시"));
        let outs = throttle.tick(Duration::from_secs(1));
        assert_eq!(
            outs,
            [
                Out::Event(text("하나")),
                Out::Event(RunEvent::TextDelta {
                    message: "other".into(),
                    delta: "다른 글".into(),
                }),
                Out::Event(text("다시")),
            ]
        );
    }

    #[test]
    fn idle_time_earns_nothing() {
        let mut throttle = steady(10.0);
        assert_eq!(throttle.tick(Duration::from_mins(1)), []);
        throttle.push(text("오래 쉰 뒤에도 한꺼번에 나오지 않는다"));
        assert_eq!(deltas(&throttle.tick(TICK)), ["오"]);
    }

    #[test]
    fn a_new_speed_applies_to_what_is_pushed_after() {
        let mut throttle = steady(10.0);
        throttle.push(text("느린 글"));
        throttle.set_speed(OutputSpeed::Unlimited);
        throttle.push(RunEvent::TextDelta {
            message: "fast".into(),
            delta: "빠른 글".into(),
        });
        // The slow text keeps its speed, and the fast text waits behind it, in order.
        assert_eq!(deltas(&throttle.tick(TICK)), ["느"]);
        let mut rest = Vec::new();
        while throttle.waiting() {
            rest.extend(deltas(&throttle.tick(TICK)));
        }
        assert_eq!(rest.concat(), "린 글빠른 글");
        assert_eq!(rest.last().map(String::as_str), Some("빠른 글"));

        // And what is pushed now at a slow speed is paced at it.
        throttle.set_speed(OutputSpeed::chars_per_sec(10).max_lag(Duration::from_mins(1)));
        throttle.push(text("다시 느리게"));
        assert_eq!(deltas(&throttle.tick(TICK)), ["다"]);
    }

    #[test]
    fn backlog_counts_what_is_not_out() {
        let mut throttle = steady(10.0);
        throttle.push(RunEvent::TextStarted {
            message: "m".into(),
        });
        throttle.push(text("가나다"));
        throttle.push(text("라마"));
        throttle.push(finished("m"));
        // The started event, the joined text and the finished event.
        assert_eq!(throttle.backlog(), 3);
        throttle.ready();
        assert_eq!(throttle.backlog(), 2);
        while throttle.waiting() {
            throttle.tick(TICK);
        }
        assert_eq!(throttle.backlog(), 0);
    }
}
