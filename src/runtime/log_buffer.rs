use std::collections::VecDeque;

use crate::types::{LogEntry, LogLevel, LogStreamKind};

pub const DEFAULT_LOG_CAPACITY: usize = 50_000;

/// Bounded ring buffer for high-frequency streams (build stdout/stderr, syslog, VM serial).
/// Lives exclusively on the GPUI UI thread inside `LogConsoleView`.
pub struct LogRingBuffer {
    entries: VecDeque<LogEntry>,
    capacity: usize,
    evicted_count: u64,
    dropped_count: u64,
}

impl Default for LogRingBuffer {
    fn default() -> Self {
        Self::new(DEFAULT_LOG_CAPACITY)
    }
}

impl LogRingBuffer {
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            entries: VecDeque::with_capacity(cap.min(4096)),
            capacity: cap,
            evicted_count: 0,
            dropped_count: 0,
        }
    }

    pub fn push(&mut self, entry: LogEntry) {
        if self.entries.len() == self.capacity {
            self.entries.pop_front();
            self.evicted_count = self.evicted_count.saturating_add(1);
        }
        self.entries.push_back(entry);
    }

    pub fn extend_batch(&mut self, batch: impl IntoIterator<Item = LogEntry>) {
        for entry in batch {
            self.push(entry);
        }
    }

    pub fn record_dropped(&mut self, count: u64) {
        self.dropped_count = self.dropped_count.saturating_add(count);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.evicted_count = 0;
        self.dropped_count = 0;
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn evicted_count(&self) -> u64 {
        self.evicted_count
    }

    pub fn dropped_count(&self) -> u64 {
        self.dropped_count
    }

    pub fn get(&self, index: usize) -> Option<&LogEntry> {
        self.entries.get(index)
    }

    pub fn iter(&self) -> impl Iterator<Item = &LogEntry> {
        self.entries.iter()
    }

    /// Returns indices matching substring filter (case-insensitive) and minimum severity.
    pub fn filtered_indices(&self, query_lower: &str, min_level: LogLevel) -> Vec<usize> {
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                if entry.level < min_level {
                    return false;
                }
                if query_lower.is_empty() {
                    return true;
                }
                entry.message.to_lowercase().contains(query_lower)
                    || entry
                        .process
                        .as_deref()
                        .is_some_and(|p| p.to_lowercase().contains(query_lower))
            })
            .map(|(idx, _)| idx)
            .collect()
    }

    /// Convenience helper for system/UI diagnostic messages.
    pub fn push_system(&mut self, seq: u64, level: LogLevel, message: impl Into<String>) {
        self.push(LogEntry {
            seq,
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
            stream: LogStreamKind::System,
            level,
            process: Some("kyo-ide".to_owned()),
            message: message.into(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(seq: u64, level: LogLevel, msg: &str) -> LogEntry {
        LogEntry {
            seq,
            timestamp_ms: seq as i64,
            stream: LogStreamKind::Syslog,
            level,
            process: Some("SpringBoard".to_owned()),
            message: msg.to_owned(),
        }
    }

    #[test]
    fn evicts_oldest_when_over_capacity() {
        let mut buf = LogRingBuffer::new(3);
        for i in 1..=5 {
            buf.push(entry(i, LogLevel::Info, &format!("line {i}")));
        }
        assert_eq!(buf.len(), 3);
        assert_eq!(buf.evicted_count(), 2);
        assert_eq!(buf.get(0).map(|e| e.seq), Some(3));
        assert_eq!(buf.get(2).map(|e| e.seq), Some(5));
    }

    #[test]
    fn filters_by_level_and_query() {
        let mut buf = LogRingBuffer::new(10);
        buf.push(entry(1, LogLevel::Debug, "noise"));
        buf.push(entry(2, LogLevel::Info, "App Launched"));
        buf.push(entry(3, LogLevel::Error, "app crashed"));
        let hits = buf.filtered_indices("app", LogLevel::Warn);
        assert_eq!(hits, vec![2]);
    }
}
