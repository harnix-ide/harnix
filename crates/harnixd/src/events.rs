//! 服务端有界事件游标日志，供断线重连后按 `since_seq` 补拉增量事件（FR-G8）。

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use harnix_protocol::{EventPollResp, SessionEvent};

const MAX_RETAINED_EVENTS: usize = 512;

#[derive(Debug)]
struct EventLogInner {
    next_seq: u64,
    events: VecDeque<SessionEvent>,
}

/// 线程安全的有界内存事件日志。
#[derive(Debug)]
pub struct EventLog {
    inner: Mutex<EventLogInner>,
}

impl Default for EventLog {
    fn default() -> Self {
        Self::new()
    }
}

impl EventLog {
    /// 创建空事件日志。
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(EventLogInner {
                next_seq: 1,
                events: VecDeque::with_capacity(MAX_RETAINED_EVENTS),
            }),
        }
    }

    /// 记录一条事件并返回分配的递增序号 `seq`。
    pub fn record(&self, kind: &str, workspace_root: &str, summary: impl Into<String>) -> u64 {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let mut guard = self.inner.lock().expect("event log poisoned");
        let seq = guard.next_seq;
        guard.next_seq += 1;
        if guard.events.len() >= MAX_RETAINED_EVENTS {
            guard.events.pop_front();
        }
        guard.events.push_back(SessionEvent {
            seq,
            timestamp_ms: now_ms,
            kind: kind.to_string(),
            workspace_root: workspace_root.to_string(),
            summary: summary.into(),
        });
        seq
    }

    /// 按游标增量拉取 `seq > since_seq` 的事件。
    pub fn poll(&self, since_seq: u64, limit: u32) -> EventPollResp {
        let cap = if limit == 0 {
            100usize
        } else {
            (limit as usize).min(MAX_RETAINED_EVENTS)
        };
        let guard = self.inner.lock().expect("event log poisoned");
        let latest_seq = guard.next_seq.saturating_sub(1);
        let events = guard
            .events
            .iter()
            .filter(|ev| ev.seq > since_seq)
            .take(cap)
            .cloned()
            .collect();
        EventPollResp { latest_seq, events }
    }
}
