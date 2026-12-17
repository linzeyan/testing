//! A stream session's event log, capped in count and bytes, and its filter.

use std::collections::VecDeque;
use std::time::Duration;

use crate::logfile::redact;
use crate::stream::Event;

/// Stream events kept per session, by count and by bytes; older ones scroll away.
pub const MAX_EVENTS: usize = 5000;
pub const MAX_EVENT_BYTES: usize = 8 << 20;
/// One message past this keeps its start: an MQTT message may be 1 MiB, a WebSocket one 64.
pub const MAX_EVENT_TEXT: usize = 64 << 10;

/// What the stream log shows when filtered. The log only grows at the end and loses its
/// oldest, so each event is looked at once per filter rather than every frame.
#[derive(Default)]
pub struct LogFilter {
    pub text: String,
    /// None: every event; Some(true): received messages only; Some(false): sent ones.
    pub received: Option<bool>,
    /// What `hits` was found for: the text lowercased, and `received`.
    pub key: (String, Option<bool>),
    /// Numbers of the events kept (counted as `Log::dropped` counts), oldest first.
    pub hits: VecDeque<u64>,
    /// Events up to this number have been looked at.
    pub seen: u64,
}

impl LogFilter {
    pub fn active(&self) -> bool {
        !self.text.trim().is_empty() || self.received.is_some()
    }

    pub fn update(&mut self, log: &Log) {
        let key = (self.text.trim().to_lowercase(), self.received);
        if key != self.key {
            (self.key, self.seen) = (key, 0);
            self.hits.clear();
        }
        while self.hits.front().is_some_and(|n| *n < log.dropped) {
            self.hits.pop_front();
        }
        let end = log.dropped + log.events.len() as u64;
        for n in self.seen.max(log.dropped)..end {
            let (text, received) = &self.key;
            let event = &log.events[(n - log.dropped) as usize].1;
            let (dir, said) = match event {
                Event::In(s) => (Some(true), s),
                Event::Out(s) => (Some(false), s),
                Event::Open(s) | Event::Info(s) | Event::Closed(s) | Event::Error(s) => (None, s),
            };
            if (received.is_none() || dir == *received)
                && (text.is_empty() || said.to_lowercase().contains(text.as_str()))
            {
                self.hits.push_back(n);
            }
        }
        self.seen = end;
    }
}

#[derive(Default)]
pub struct Log {
    pub events: VecDeque<(Duration, Event)>,
    pub bytes: usize,
    /// Events scrolled away or cleared, so selections can point past them.
    pub dropped: u64,
    /// Closed or Error has arrived.
    pub ended: bool,
}

impl Log {
    pub fn push(&mut self, at: Duration, mut event: Event) {
        let text = event_text(&mut event);
        crate::runner::clip(text, MAX_EVENT_TEXT);
        self.bytes += text.len();
        self.ended |= matches!(event, Event::Closed(_) | Event::Error(_));
        match &event {
            Event::Open(s) | Event::Closed(s) => log::info!("stream: {}", redact(s)),
            Event::Error(s) => log::warn!("stream: {}", redact(s)),
            _ => {}
        }
        self.events.push_back((at, event));
        while self.events.len() > MAX_EVENTS || self.bytes > MAX_EVENT_BYTES {
            let Some((_, mut gone)) = self.events.pop_front() else {
                break;
            };
            self.bytes -= event_text(&mut gone).len();
            self.dropped += 1;
        }
    }

    pub fn clear(&mut self) {
        self.dropped += self.events.len() as u64;
        self.events.clear();
        self.bytes = 0;
    }
}

pub fn event_text(e: &mut Event) -> &mut String {
    match e {
        Event::Open(t) | Event::Info(t) | Event::In(t) => t,
        Event::Out(t) | Event::Closed(t) | Event::Error(t) => t,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The stream log's filter keeps the direction and text asked for, and follows the log
    /// as it grows and is cleared, numbering events as the log does.
    #[test]
    fn the_stream_filter_follows_the_log() {
        let mut log = Log::default();
        let at = Duration::ZERO;
        log.push(at, Event::Open("connected".into()));
        log.push(at, Event::Out("subscribe BTC".into()));
        log.push(at, Event::In("btc price 1".into()));
        log.push(at, Event::In("eth price 2".into()));
        let mut f = LogFilter {
            received: Some(true),
            ..Default::default()
        };
        f.update(&log);
        assert_eq!(f.hits, [2, 3]);
        f.text = "BTC ".into();
        f.update(&log);
        assert_eq!(f.hits, [2]);
        f.received = None;
        f.update(&log);
        assert_eq!(f.hits, [1, 2], "either way, whatever the case");
        log.push(at, Event::In("btc price 3".into()));
        f.update(&log);
        assert_eq!(f.hits, [1, 2, 4], "only the new event is looked at");
        log.clear();
        log.push(at, Event::In("btc price 4".into()));
        f.update(&log);
        assert_eq!(f.hits, [5]);
    }

    /// A chatty stream keeps a bounded log: big messages keep their start, and old
    /// events scroll away by bytes as well as by count.
    #[test]
    fn the_stream_log_is_capped_in_bytes() {
        let mut log = Log::default();
        for i in 0..400 {
            log.push(
                Duration::ZERO,
                Event::In(format!("{i} {}", "x".repeat(100_000))),
            );
        }
        assert!(log.bytes <= MAX_EVENT_BYTES, "{}", log.bytes);
        let kept = log.events.len() as u64;
        assert_eq!(log.dropped + kept, 400);
        let (_, Event::In(last)) = log.events.back().unwrap() else {
            panic!()
        };
        assert!(last.starts_with("399 xxx") && last.ends_with("bytes in all)"));
        assert!(last.len() < MAX_EVENT_TEXT + 32);
        log.push(Duration::ZERO, Event::Closed("bye".into()));
        assert!(log.ended);
    }
}
