use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

const MAX_TRACKED_IPS: usize = 4096;
const IDLE_TTL: Duration = Duration::from_secs(60);

#[derive(Debug)]
struct Bucket {
    tokens: f64,
    updated: Instant,
    last_seen: Instant,
}

#[derive(Debug)]
pub(crate) struct IpRateLimiter {
    buckets: HashMap<IpAddr, Bucket>,
    burst: f64,
    refill_per_sec: f64,
}

impl IpRateLimiter {
    pub(crate) fn new(burst: u32, refill_per_sec: f64) -> Self {
        Self {
            buckets: HashMap::new(),
            burst: f64::from(burst),
            refill_per_sec,
        }
    }

    pub(crate) fn allow(&mut self, ip: IpAddr) -> bool {
        self.allow_at(ip, Instant::now())
    }

    fn allow_at(&mut self, ip: IpAddr, now: Instant) -> bool {
        if !self.buckets.contains_key(&ip) {
            if self.buckets.len() >= MAX_TRACKED_IPS {
                self.buckets.retain(|_, bucket| now.duration_since(bucket.last_seen) < IDLE_TTL);
            }
            if self.buckets.len() >= MAX_TRACKED_IPS {
                return false;
            }
            self.buckets.insert(
                ip,
                Bucket {
                    tokens: self.burst,
                    updated: now,
                    last_seen: now,
                },
            );
        }

        let bucket = self.buckets.get_mut(&ip).expect("bucket inserted above");
        bucket.tokens =
            (bucket.tokens + now.duration_since(bucket.updated).as_secs_f64() * self.refill_per_sec).min(self.burst);
        bucket.updated = now;
        bucket.last_seen = now;
        if bucket.tokens < 1.0 {
            return false;
        }
        bucket.tokens -= 1.0;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn token_bucket_refills_at_the_configured_rate() {
        let start = Instant::now();
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let mut limiter = IpRateLimiter::new(2, 1.0);
        assert!(limiter.allow_at(ip, start));
        assert!(limiter.allow_at(ip, start));
        assert!(!limiter.allow_at(ip, start));
        assert!(limiter.allow_at(ip, start + Duration::from_secs(1)));
    }

    #[test]
    fn tracked_ip_state_is_bounded_and_expires() {
        let start = Instant::now();
        let mut limiter = IpRateLimiter::new(1, 1.0);
        for n in 0..MAX_TRACKED_IPS {
            assert!(limiter.allow_at(IpAddr::V4(Ipv4Addr::from(n as u32)), start));
        }
        let new_ip = IpAddr::V4(Ipv4Addr::from(MAX_TRACKED_IPS as u32));
        assert!(!limiter.allow_at(new_ip, start));
        assert!(limiter.allow_at(new_ip, start + IDLE_TTL));
        assert_eq!(limiter.buckets.len(), 1);
    }
}
