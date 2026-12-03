//! Public-network brute-force rate limiter (V5 Spec Section 3.3).
//! Tracks consecutive auth failures per source IP / client_id:
//! 3 failures -> 10s cooldown -> 60s -> 900s (15 min).

use std::collections::HashMap;
use std::time::{Duration, Instant};

struct Entry {
    failures: u32,
    locked_until: Option<Instant>,
    last_attempt: Instant,
}

#[derive(Default)]
pub struct AuthRateLimiter {
    entries: HashMap<String, Entry>,
}

impl AuthRateLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `Ok(())` if allowed, or `Err(retry_after_secs)` if currently rate-limited.
    pub fn check(&mut self, key: &str) -> Result<(), u64> {
        let now = Instant::now();
        // Prune stale entries older than 30 minutes
        self.entries
            .retain(|_, e| now.duration_since(e.last_attempt) < Duration::from_secs(1800));

        if let Some(e) = self.entries.get(key) {
            if let Some(until) = e.locked_until {
                if now < until {
                    return Err((until - now).as_secs().max(1));
                }
            }
        }
        Ok(())
    }

    /// Records a failed authentication attempt and returns the cooldown seconds if now locked.
    pub fn record_failure(&mut self, key: &str) -> Option<u64> {
        let now = Instant::now();
        let entry = self.entries.entry(key.to_string()).or_insert(Entry {
            failures: 0,
            locked_until: None,
            last_attempt: now,
        });
        entry.last_attempt = now;
        entry.failures += 1;

        let cooldown_s = match entry.failures {
            0..=2 => None,
            3 => Some(10u64),
            4 => Some(60u64),
            _ => Some(900u64),
        };
        if let Some(s) = cooldown_s {
            entry.locked_until = Some(now + Duration::from_secs(s));
        }
        cooldown_s
    }

    pub fn record_success(&mut self, key: &str) {
        self.entries.remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limiter_locks_after_three_failures() {
        let mut rl = AuthRateLimiter::new();
        assert!(rl.check("1.2.3.4").is_ok());
        assert_eq!(rl.record_failure("1.2.3.4"), None);
        assert_eq!(rl.record_failure("1.2.3.4"), None);
        assert_eq!(rl.record_failure("1.2.3.4"), Some(10));
        assert!(rl.check("1.2.3.4").is_err());
        assert_eq!(rl.record_failure("1.2.3.4"), Some(60));
        assert_eq!(rl.record_failure("1.2.3.4"), Some(900));
        rl.record_success("1.2.3.4");
        assert!(rl.check("1.2.3.4").is_ok());
    }
}
