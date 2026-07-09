//! Tracks cumulative bytes transferred in each direction and a rolling-average rate over a
//! window. Runtime-only: nothing here is persisted. `tick_at` must be called from one place
//! (the server's sample task or a test), but `add_sent`/`add_received` are safe to call
//! concurrently from many connections.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub struct ThroughputMeter {
    window: Duration,
    total_sent: AtomicU64,
    total_received: AtomicU64,
    state: Mutex<TickState>,
}

struct TickState {
    samples: VecDeque<(Instant, u64, u64)>,
    sent_rate: f64,
    received_rate: f64,
}

impl ThroughputMeter {
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            total_sent: AtomicU64::new(0),
            total_received: AtomicU64::new(0),
            state: Mutex::new(TickState {
                samples: VecDeque::new(),
                sent_rate: 0.0,
                received_rate: 0.0,
            }),
        }
    }

    pub fn total_bytes_sent(&self) -> u64 {
        self.total_sent.load(Ordering::Relaxed)
    }

    pub fn total_bytes_received(&self) -> u64 {
        self.total_received.load(Ordering::Relaxed)
    }

    pub fn sent_bytes_per_second(&self) -> f64 {
        self.state.lock().unwrap().sent_rate
    }

    pub fn received_bytes_per_second(&self) -> f64 {
        self.state.lock().unwrap().received_rate
    }

    pub fn add_sent(&self, byte_count: u64) {
        self.total_sent.fetch_add(byte_count, Ordering::Relaxed);
    }

    pub fn add_received(&self, byte_count: u64) {
        self.total_received.fetch_add(byte_count, Ordering::Relaxed);
    }

    /// Samples current totals and recomputes the rolling rate. Call roughly once per second.
    pub fn tick(&self) {
        self.tick_at(Instant::now());
    }

    /// `tick` with an injected clock, for deterministic tests.
    pub fn tick_at(&self, now: Instant) {
        let mut state = self.state.lock().unwrap();
        let sent = self.total_bytes_sent();
        let received = self.total_bytes_received();
        state.samples.push_back((now, sent, received));
        while state.samples.len() > 1 && now - state.samples.front().unwrap().0 > self.window {
            state.samples.pop_front();
        }

        let &(oldest_time, oldest_sent, oldest_received) = state.samples.front().unwrap();
        let elapsed = (now - oldest_time).as_secs_f64();
        if elapsed <= 0.0 {
            return;
        }
        state.sent_rate = (sent - oldest_sent) as f64 / elapsed;
        state.received_rate = (received - oldest_received) as f64 / elapsed;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn totals_reflect_added_bytes_without_needing_a_tick() {
        let meter = ThroughputMeter::new(Duration::from_secs(5));
        meter.add_sent(100);
        meter.add_sent(50);
        meter.add_received(30);
        assert_eq!(150, meter.total_bytes_sent());
        assert_eq!(30, meter.total_bytes_received());
    }

    #[test]
    fn rate_is_zero_before_two_samples_exist() {
        let meter = ThroughputMeter::new(Duration::from_secs(5));
        meter.add_sent(1000);
        meter.tick_at(Instant::now());
        assert_eq!(0.0, meter.sent_bytes_per_second());
        assert_eq!(0.0, meter.received_bytes_per_second());
    }

    #[test]
    fn computes_rate_from_bytes_added_between_two_ticks() {
        let meter = ThroughputMeter::new(Duration::from_secs(5));
        let t0 = Instant::now();
        meter.tick_at(t0);
        meter.add_sent(2000);
        meter.add_received(1000);
        meter.tick_at(t0 + Duration::from_secs(2));
        assert_eq!(1000.0, meter.sent_bytes_per_second());
        assert_eq!(500.0, meter.received_bytes_per_second());
    }

    #[test]
    fn old_bursts_age_out_of_the_rolling_window() {
        let meter = ThroughputMeter::new(Duration::from_secs(5));
        let t0 = Instant::now();
        meter.tick_at(t0);
        meter.add_sent(1_000_000); // big burst in the first second
        meter.tick_at(t0 + Duration::from_secs(1));
        // quiet for the rest; keep ticking past the window
        for s in 2..=10 {
            meter.tick_at(t0 + Duration::from_secs(s));
        }
        // The burst is more than `window` old, so the rate should be back to zero.
        assert_eq!(0.0, meter.sent_bytes_per_second());
    }

    #[test]
    fn reports_zero_rate_with_no_traffic() {
        let meter = ThroughputMeter::new(Duration::from_secs(5));
        let t0 = Instant::now();
        meter.tick_at(t0);
        meter.tick_at(t0 + Duration::from_secs(1));
        assert_eq!(0.0, meter.sent_bytes_per_second());
        assert_eq!(0.0, meter.received_bytes_per_second());
    }
}
