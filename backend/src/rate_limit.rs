use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug)]
struct Window {
    hits: VecDeque<Instant>,
}

/// Small in-memory sliding-window limiter keyed by bucket (route + client IP).
/// It is intentionally process-local; running multiple backend instances would
/// require a shared store such as Redis.
#[derive(Debug, Default)]
pub struct RateLimiter {
    windows: Mutex<HashMap<String, Window>>,
}

impl RateLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` if the request is allowed. `limit` requests are allowed per
    /// `window` for a given key.
    pub fn check(&self, key: &str, limit: usize, window: Duration) -> bool {
        self.check_at(key, limit, window, Instant::now())
    }

    pub fn check_at(&self, key: &str, limit: usize, window: Duration, now: Instant) -> bool {
        let mut windows = self
            .windows
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Opportunistically drop empty buckets to keep memory bounded.
        windows.retain(|_, entry| {
            entry
                .hits
                .back()
                .map(|last| now.duration_since(*last) <= window)
                .unwrap_or(false)
        });

        let entry = windows.entry(key.to_string()).or_insert_with(|| Window {
            hits: VecDeque::new(),
        });
        while let Some(first) = entry.hits.front() {
            if now.duration_since(*first) > window {
                entry.hits.pop_front();
            } else {
                break;
            }
        }
        if entry.hits.len() >= limit {
            return false;
        }
        entry.hits.push_back(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_limit_and_rejects_extra_requests() {
        let limiter = RateLimiter::new();
        let start = Instant::now();
        for _ in 0..3 {
            assert!(limiter.check_at("k", 3, Duration::from_secs(60), start));
        }
        assert!(!limiter.check_at("k", 3, Duration::from_secs(60), start));
        assert!(limiter.check_at("other", 3, Duration::from_secs(60), start));
    }

    #[test]
    fn window_slides_after_expiry() {
        let limiter = RateLimiter::new();
        let start = Instant::now();
        assert!(limiter.check_at("k", 1, Duration::from_secs(10), start));
        assert!(!limiter.check_at(
            "k",
            1,
            Duration::from_secs(10),
            start + Duration::from_secs(9)
        ));
        assert!(limiter.check_at(
            "k",
            1,
            Duration::from_secs(10),
            start + Duration::from_secs(11)
        ));
    }
}
