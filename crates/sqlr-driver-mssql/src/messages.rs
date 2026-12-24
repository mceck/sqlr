//! What the server says beside its results: `PRINT`, warnings, `SET STATISTICS`.
//!
//! The TDS client decodes these messages but gives them only to its log. A subscriber around
//! the calls that use the client collects them from there. It also keeps the client's own
//! records, which hold server messages and row values, out of the app's log: the engine
//! reports the failures under the user's settings.

use std::sync::Arc;

use parking_lot::Mutex;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Dispatch, Event, Level, Metadata, Subscriber};

/// The messages kept for one statement: a loop that prints must not fill the memory.
const MAX_MESSAGES: usize = 1000;

/// The messages of one connection not shown yet.
#[derive(Clone, Default)]
pub(crate) struct Messages(Arc<Mutex<Vec<String>>>);

impl Messages {
    /// The subscriber that collects what the server says while a call runs.
    pub(crate) fn collector(&self) -> Dispatch {
        Dispatch::new(Collector(self.clone()))
    }

    pub(crate) fn push(&self, message: String) {
        let mut messages = self.0.lock();
        if messages.len() < MAX_MESSAGES {
            messages.push(message);
        } else if messages.len() == MAX_MESSAGES {
            messages.push(format!("Only the first {MAX_MESSAGES} messages are shown"));
        }
    }

    pub(crate) fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock())
    }
}

struct Collector(Messages);

impl Collector {
    /// The client logs a server message as it decodes its token.
    fn wants(metadata: &Metadata<'_>) -> bool {
        metadata.is_event()
            && *metadata.level() == Level::DEBUG
            && metadata.target() == "tiberius::tds::stream::token"
    }
}

impl Subscriber for Collector {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        Self::wants(metadata)
    }
    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        Some(tracing::level_filters::LevelFilter::DEBUG)
    }
    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }
    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
    fn event(&self, event: &Event<'_>) {
        let mut text = Text::default();
        event.record(&mut text);
        if !text.0.is_empty() && !is_session_change(&text.0) {
            self.0.push(text.0);
        }
    }
}

#[derive(Default)]
struct Text(String);
impl Visit for Text {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        }
    }
}

/// The client logs the changes of the session from the same place as the messages, in its
/// own words.
fn is_session_change(text: &str) -> bool {
    matches!(
        text,
        "Begin transaction" | "Commit transaction" | "Rollback transaction" | "Defect transaction"
    ) || [
        "Database change from ",
        "Packet size change from ",
        "SQL collation change",
        "Ignored env change: ",
        "Fallback mirror server: ",
    ]
    .iter()
    .any(|start| text.starts_with(start))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_only_what_the_server_says() {
        let messages = Messages::default();
        tracing::dispatcher::with_default(&messages.collector(), || {
            tracing::debug!(target: "tiberius::tds::stream::token", "{}", "adding an order");
            tracing::debug!(target: "tiberius::tds::stream::token", "{}", "Begin transaction");
            tracing::trace!(target: "tiberius::tds::stream::token", message = ?"a row");
            tracing::error!(target: "tiberius::tds::stream::token", message = %"failed");
            tracing::debug!(target: "other", "{}", "not the server");
        });
        assert_eq!(messages.take(), ["adding an order"]);
        assert!(messages.take().is_empty());
    }

    #[test]
    fn a_loop_that_prints_is_cut() {
        let messages = Messages::default();
        for i in 0..MAX_MESSAGES + 5 {
            messages.push(i.to_string());
        }
        let kept = messages.take();
        assert_eq!(kept.len(), MAX_MESSAGES + 1);
        assert_eq!(kept[MAX_MESSAGES], "Only the first 1000 messages are shown");
    }
}
