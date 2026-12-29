//! L2 插件 60 秒滑动窗口熔断器：连续 3 次陷阱或超时后进入 `Faulted`。

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// 熔断滑动窗口时长。
pub const BREAKER_WINDOW: Duration = Duration::from_secs(60);
/// 触发熔断的连续失败次数阈值。
pub const BREAKER_FAILURE_THRESHOLD: usize = 3;

/// 熔断状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakerState {
    Healthy,
    Faulted,
}

/// 连续失败熔断器。
#[derive(Debug)]
pub struct FaultCircuitBreaker {
    state: BreakerState,
    failures: VecDeque<Instant>,
    threshold: usize,
    window: Duration,
}

impl Default for FaultCircuitBreaker {
    fn default() -> Self {
        Self::new(BREAKER_FAILURE_THRESHOLD, BREAKER_WINDOW)
    }
}

impl FaultCircuitBreaker {
    pub fn new(threshold: usize, window: Duration) -> Self {
        Self {
            state: BreakerState::Healthy,
            failures: VecDeque::new(),
            threshold: threshold.max(1),
            window,
        }
    }

    pub fn state(&self) -> BreakerState {
        self.state
    }

    pub fn is_faulted(&self) -> bool {
        self.state == BreakerState::Faulted
    }

    /// 正常完成一次调用时清空连续失败记录（已熔断实例需由宿主显式重置或重载）。
    pub fn record_success(&mut self) {
        if self.state == BreakerState::Healthy {
            self.failures.clear();
        }
    }

    /// 记录一次 trap 或 timeout，若 60 秒内达到连续阈值则进入 `Faulted`。
    pub fn record_failure(&mut self, now: Instant) -> BreakerState {
        while let Some(&front) = self.failures.front() {
            if now.saturating_duration_since(front) > self.window {
                self.failures.pop_front();
            } else {
                break;
            }
        }
        self.failures.push_back(now);
        if self.failures.len() >= self.threshold {
            self.state = BreakerState::Faulted;
        }
        self.state
    }

    /// 显式恢复（例如用户手动重载实例后）。
    pub fn reset(&mut self) {
        self.state = BreakerState::Healthy;
        self.failures.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breaker_trips_after_three_failures_in_window() {
        let mut b = FaultCircuitBreaker::default();
        let t0 = Instant::now();
        assert_eq!(b.record_failure(t0), BreakerState::Healthy);
        assert_eq!(
            b.record_failure(t0 + Duration::from_secs(10)),
            BreakerState::Healthy
        );
        b.record_success();
        assert_eq!(
            b.record_failure(t0 + Duration::from_secs(20)),
            BreakerState::Healthy
        );
        assert_eq!(
            b.record_failure(t0 + Duration::from_secs(30)),
            BreakerState::Healthy
        );
        assert_eq!(
            b.record_failure(t0 + Duration::from_secs(40)),
            BreakerState::Faulted
        );
        assert!(b.is_faulted());
    }

    #[test]
    fn breaker_expires_old_failures() {
        let mut b = FaultCircuitBreaker::default();
        let t0 = Instant::now();
        assert_eq!(b.record_failure(t0), BreakerState::Healthy);
        assert_eq!(
            b.record_failure(t0 + Duration::from_secs(10)),
            BreakerState::Healthy
        );
        assert_eq!(
            b.record_failure(t0 + Duration::from_secs(70)),
            BreakerState::Healthy
        );
    }
}
