// A token bucket: a rate limit shared by the tab bridge (mac/channel.rs) and the agent server.
use std::time::Instant;

/// `rate` tokens per second, at most `rate` saved up.
#[derive(Debug)]
pub struct Bucket {
    rate: f64,
    tokens: f64,
    last: Instant,
}

impl Bucket {
    pub fn new(now: Instant, rate: f64) -> Bucket {
        Bucket { rate, tokens: rate, last: now }
    }

    pub fn take(&mut self, now: Instant) -> bool {
        self.tokens = (self.tokens + now.saturating_duration_since(self.last).as_secs_f64() * self.rate).min(self.rate);
        self.last = now;
        let ok = self.tokens >= 1.0;
        if ok {
            self.tokens -= 1.0;
        }
        ok
    }
}
