//! Renderer restart policy (FR-6.5).
//!
//! Pure, testable budget: a crashed renderer is restarted with exponential
//! backoff, at most [`DEFAULT_MAX_FAILURES`] times per minute. When the budget
//! is exhausted the daemon falls back to a static wallpaper instead of
//! restarting forever.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Default failures allowed inside [`DEFAULT_WINDOW`] before giving up.
pub const DEFAULT_MAX_FAILURES: usize = 5;
/// Window in which failures are counted (max 5x/menit).
pub const DEFAULT_WINDOW: Duration = Duration::from_secs(60);
/// First retry delay; doubles on each consecutive failure.
pub const DEFAULT_BASE_DELAY: Duration = Duration::from_millis(250);
/// Upper bound for a single retry delay.
pub const DEFAULT_MAX_DELAY: Duration = Duration::from_secs(2);

/// Tracks renderer failures and decides how long to wait before a restart.
#[derive(Debug, Clone)]
pub struct RestartPolicy {
    max_failures: usize,
    window: Duration,
    base_delay: Duration,
    max_delay: Duration,
    failures: VecDeque<Instant>,
}

impl Default for RestartPolicy {
    fn default() -> Self {
        Self::new(
            DEFAULT_MAX_FAILURES,
            DEFAULT_WINDOW,
            DEFAULT_BASE_DELAY,
            DEFAULT_MAX_DELAY,
        )
    }
}

impl RestartPolicy {
    /// Build a policy with explicit limits (used by tests).
    pub fn new(
        max_failures: usize,
        window: Duration,
        base_delay: Duration,
        max_delay: Duration,
    ) -> Self {
        Self {
            max_failures,
            window,
            base_delay,
            max_delay,
            failures: VecDeque::new(),
        }
    }

    /// Record a renderer failure at `now`.
    ///
    /// Returns the delay before the next restart, or `None` when the budget
    /// inside the window is exhausted and the daemon must fall back to a
    /// static wallpaper.
    pub fn record_failure(&mut self, now: Instant) -> Option<Duration> {
        while let Some(&oldest) = self.failures.front() {
            if now.saturating_duration_since(oldest) >= self.window {
                self.failures.pop_front();
            } else {
                break;
            }
        }
        if self.failures.len() >= self.max_failures {
            return None;
        }
        self.failures.push_back(now);
        let exponent = (self.failures.len() - 1).min(8) as u32;
        let delay = self
            .base_delay
            .saturating_mul(1u32 << exponent)
            .min(self.max_delay);
        Some(delay)
    }

    /// A restart stayed alive long enough; clear the failure streak.
    pub fn record_success(&mut self) {
        self.failures.clear();
    }

    /// Number of failures currently inside the window.
    pub fn failures_in_window(&self) -> usize {
        self.failures.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_and_is_capped() {
        let mut policy = RestartPolicy::default();
        let t0 = Instant::now();
        let delays: Vec<Duration> = (0..5)
            .map(|i| {
                policy
                    .record_failure(t0 + Duration::from_millis(i))
                    .expect("within budget")
            })
            .collect();
        assert_eq!(
            delays,
            vec![
                Duration::from_millis(250),
                Duration::from_millis(500),
                Duration::from_secs(1),
                Duration::from_secs(2),
                Duration::from_secs(2),
            ]
        );
    }

    #[test]
    fn sixth_failure_within_a_minute_gives_up() {
        let mut policy = RestartPolicy::default();
        let t0 = Instant::now();
        for i in 0..5 {
            assert!(policy.record_failure(t0 + Duration::from_secs(i)).is_some());
        }
        assert_eq!(policy.record_failure(t0 + Duration::from_secs(5)), None);
    }

    #[test]
    fn budget_recovers_after_the_window() {
        let mut policy = RestartPolicy::default();
        let t0 = Instant::now();
        for i in 0..5 {
            assert!(policy.record_failure(t0 + Duration::from_secs(i)).is_some());
        }
        assert_eq!(policy.record_failure(t0 + Duration::from_secs(6)), None);
        let later = t0 + Duration::from_secs(70);
        assert_eq!(
            policy.record_failure(later),
            Some(Duration::from_millis(250))
        );
    }

    #[test]
    fn success_clears_the_streak() {
        let mut policy = RestartPolicy::default();
        let t0 = Instant::now();
        let _ = policy.record_failure(t0);
        let _ = policy.record_failure(t0 + Duration::from_secs(1));
        policy.record_success();
        assert_eq!(policy.failures_in_window(), 0);
        assert_eq!(
            policy.record_failure(t0 + Duration::from_secs(2)),
            Some(Duration::from_millis(250))
        );
    }
}
