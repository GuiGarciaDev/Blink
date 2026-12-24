//! Keeps video from filling up the internet connection.
//!
//! Home routers queue whatever doesn't fit, and everything else, such as an online game, then waits
//! in the same queue. So Blink watches for the first signs of a queue and backs off, instead of
//! sending until packets get lost.
use std::time::{Duration, Instant};

/// More waiting than this and the video gets smaller.
const TOO_MUCH: Duration = Duration::from_millis(30);
/// More than this and new pictures pause until the queue has drained.
const PAUSE: Duration = Duration::from_millis(45);
/// Less than this and there may be room for better quality.
const CLEAR: Duration = Duration::from_millis(12);
/// The other side may take this long to confirm that something arrived.
const CONFIRM: Duration = Duration::from_millis(25);
const MIN_KBPS: u32 = 1500;
pub const START_KBPS: u32 = 4000;
const LASTING: Duration = Duration::from_millis(50);
const FORGET: Duration = Duration::from_secs(30);
/// How long to stay below a bitrate that was too much.
const CAREFUL: Duration = Duration::from_secs(20);

/// How long things wait in line on the way to one friend.
#[derive(Default)]
pub struct Queue {
    /// Fastest round trip in the current and the previous half minute: the trip without a queue.
    best: [Option<Duration>; 2],
    since: Option<Instant>,
}

impl Queue {
    /// `oldest` is how long the oldest unconfirmed picture has been on its way.
    pub fn delay(&mut self, now: Instant, rtt: Duration, oldest: Option<Duration>) -> Duration {
        if now - *self.since.get_or_insert(now) > FORGET {
            self.best = [None, self.best[0]];
            self.since = Some(now);
        }
        self.best[0] = Some(self.best[0].map_or(rtt, |b| b.min(rtt)));
        // Everything arrived, so nothing is waiting. The round trip is only measured while sending,
        // so it would stay high forever during a pause.
        let Some(oldest) = oldest else { return Duration::ZERO };
        let base = self.best.iter().flatten().min().copied().unwrap_or(rtt);
        rtt.saturating_sub(base).max(oldest.saturating_sub(base + CONFIRM))
    }
}

/// The bitrate for the whole share.
pub struct Rate {
    pub kbps: u32,
    max: u32,
    /// Climb quickly until the first queue shows where the limit is.
    fast: bool,
    /// The bitrate that was too much, and when.
    limit: Option<(u32, Instant)>,
    changed: Instant,
    /// Since when there has been a queue. A single hiccup is not one.
    queued: Option<Instant>,
    /// Since when it has not been clear.
    unclear: Option<Instant>,
    pub pause: bool,
}

impl Rate {
    pub fn new(max: u32, now: Instant) -> Self {
        Self { kbps: START_KBPS.min(max), max, fast: true, limit: None, changed: now, queued: None, unclear: None, pause: false }
    }

    /// Call often, with the longest wait among everyone watching.
    pub fn update(&mut self, now: Instant, wait: Duration) {
        self.pause = wait > if self.pause { TOO_MUCH } else { PAUSE };
        let since = now - self.changed;
        if wait < CLEAR {
            self.unclear = None;
        } else if now - *self.unclear.get_or_insert(now) > Duration::from_secs(2) && wait <= TOO_MUCH {
            // Exactly as much as fits: a short queue would never drain by itself.
            self.kbps = (self.kbps * 19 / 20).max(MIN_KBPS.min(self.max));
            self.fast = false;
            (self.unclear, self.changed) = (None, now);
            return;
        }
        if wait > TOO_MUCH {
            let lasting = now - *self.queued.get_or_insert(now) >= LASTING;
            if lasting && since > Duration::from_millis(250) {
                // Remember the first step down only: later ones just drain the same queue.
                if self.limit.is_none_or(|(_, t)| now - t > Duration::from_secs(2)) {
                    self.limit = Some((self.kbps, now));
                }
                self.kbps = (self.kbps * 4 / 5).max(MIN_KBPS.min(self.max));
                self.fast = false;
                self.changed = now;
            }
            return;
        }
        self.queued = None;
        if wait < CLEAR && since > Duration::from_millis(if self.fast { 400 } else { 1000 }) {
            // Stay under a known limit for a while, then try again.
            let top = self.limit.filter(|(_, t)| now - *t < CAREFUL).map_or(self.max, |(k, _)| (k * 17 / 20).max(MIN_KBPS));
            let up = if self.fast { self.kbps * 5 / 4 } else { self.kbps * 27 / 25 };
            self.kbps = up.min(top).max(self.kbps.min(top)).min(self.max);
            self.changed = now;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs a share over a link of `link` kbps for `secs`; returns (longest queue after the first
    /// 5 seconds, average queue, average kbps over the last half).
    fn simulate(link: f64, max: u32, secs: u64) -> (f64, f64, f64) {
        let t0 = Instant::now();
        let (mut r, mut q, mut queued_ms) = (Rate::new(max, t0), Queue::default(), 0.0f64);
        let (mut worst, mut sum, mut sent, mut n) = (0.0f64, 0.0, 0.0, 0.0);
        for i in 0..secs * 60 {
            let now = t0 + Duration::from_micros(i * 16_667);
            if !r.pause {
                queued_ms += r.kbps as f64 / 60.0 / link * 1000.0;
            }
            queued_ms = (queued_ms - 16.667).max(0.0);
            let rtt = Duration::from_secs_f64((20.0 + queued_ms) / 1000.0);
            let flying = (queued_ms > 0.0).then_some(rtt);
            r.update(now, q.delay(now, rtt, flying));
            if i > 300 {
                worst = worst.max(queued_ms);
            }
            if i > secs * 30 {
                sent += r.kbps as f64;
                n += 1.0;
            }
            sum += queued_ms;
        }
        (worst, sum / (secs * 60) as f64, sent / n)
    }

    #[test]
    fn a_fast_connection_gets_full_quality() {
        let (worst, _, kbps) = simulate(50_000.0, 12_000, 20);
        assert_eq!(kbps, 12_000.0);
        assert!(worst < 5.0);
    }

    #[test]
    fn a_slow_connection_never_builds_a_long_queue() {
        for link in [3_000.0, 5_000.0, 9_000.0] {
            let (worst, average, kbps) = simulate(link, 12_000, 60);
            assert!(worst < 80.0 && average < 15.0, "{link}: worst {worst:.0} ms, average {average:.0} ms");
            assert!(kbps > link * 0.6 && kbps < link * 1.05, "{link}: used {kbps:.0}");
        }
    }

    #[test]
    fn a_pause_always_ends() {
        let (t0, mut q) = (Instant::now(), Queue::default());
        let mut r = Rate::new(12_000, t0);
        let ms = Duration::from_millis;
        q.delay(t0, ms(20), Some(ms(5)));
        r.update(t0, q.delay(t0, ms(200), Some(ms(200))));
        assert!(r.pause);
        // Nothing left on its way, though the last measured round trip is still slow.
        r.update(t0 + ms(300), q.delay(t0 + ms(300), ms(200), None));
        assert!(!r.pause);
    }

    #[test]
    fn a_longer_route_is_not_mistaken_for_a_queue_forever() {
        let (t0, mut q) = (Instant::now(), Queue::default());
        let at = |s| t0 + Duration::from_secs(s);
        let some = Some(Duration::ZERO);
        q.delay(at(0), Duration::from_millis(20), some);
        assert_eq!(q.delay(at(1), Duration::from_millis(80), some).as_millis(), 60);
        q.delay(at(31), Duration::from_millis(80), some);
        assert_eq!(q.delay(at(62), Duration::from_millis(80), some).as_millis(), 0);
    }
}
