//! The server's messages of one command (notices, PRINT output, row counts), kept up to a bound.
//!
//! A procedure that prints in a loop can send millions of lines; every driver keeps at most
//! [`MESSAGE_LIMIT`] and counts the rest, so memory stays bounded and the user is told how many
//! were not kept.

/// The most messages kept for one command.
pub const MESSAGE_LIMIT: usize = 10_000;

/// Messages kept in arrival order, the ones past [`MESSAGE_LIMIT`] only counted.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MessageLog {
    kept: Vec<String>,
    dropped: u64,
}

impl MessageLog {
    /// Keeps a message, or counts it once the log is full.
    pub fn push(&mut self, message: String) {
        if self.kept.len() < MESSAGE_LIMIT {
            self.kept.push(message);
        } else {
            self.dropped += 1;
        }
    }

    pub fn clear(&mut self) {
        self.kept.clear();
        self.dropped = 0;
    }

    /// How many messages were only counted.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// The kept messages, followed by `note(dropped)` when some were not kept; the log is left
    /// empty.
    pub fn take(&mut self, note: impl FnOnce(u64) -> String) -> Vec<String> {
        let mut messages = std::mem::take(&mut self.kept);
        let dropped = std::mem::take(&mut self.dropped);
        if dropped > 0 {
            messages.push(note(dropped));
        }
        messages
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_past_the_limit_are_counted_and_noted() {
        let mut log = MessageLog::default();
        for i in 0..MESSAGE_LIMIT + 3 {
            log.push(i.to_string());
        }
        assert_eq!(log.dropped(), 3);
        let messages = log.take(|n| format!("{n} more"));
        assert_eq!(messages.len(), MESSAGE_LIMIT + 1);
        assert_eq!(messages.last().map(String::as_str), Some("3 more"));
        assert!(log.take(|_| unreachable!()).is_empty());
    }
}
