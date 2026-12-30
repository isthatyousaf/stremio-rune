//! The download speed shown in the playback information. mpv's own value keeps
//! its last reading when a download pauses or stalls, so count what arrives.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const INTERVAL: Duration = Duration::from_secs(1);
/// mpv reads in bursts. Average over a few of them.
const WINDOW: Duration = Duration::from_millis(3500);

#[derive(Default)]
pub(crate) struct Bandwidth {
    samples: VecDeque<(Instant, u64)>,
}

impl Bandwidth {
    /// Takes the running total. Returns the time until the next sample.
    pub fn sample(&mut self, now: Instant, received: u64) -> Duration {
        if let Some((last, _)) = self.samples.back() {
            let age = now.saturating_duration_since(*last);
            if age < INTERVAL {
                return INTERVAL - age;
            }
        }
        self.samples
            .retain(|(time, _)| now.saturating_duration_since(*time) <= WINDOW);
        self.samples.push_back((now, received));
        INTERVAL
    }

    /// Bytes per second. None until there are two recent samples.
    pub fn rate(&self) -> Option<u64> {
        let ((start, before), (end, after)) = (self.samples.front()?, self.samples.back()?);
        let seconds = end.saturating_duration_since(*start).as_secs_f64();
        (seconds > 0.).then(|| (after.saturating_sub(*before) as f64 / seconds) as u64)
    }
}

/// Playback that waits this long needs a faster server.
const PATIENCE: Duration = Duration::from_secs(4);

/// Tells when playback has waited too long for data.
#[derive(Default)]
pub(crate) struct Starvation {
    since: Option<Instant>,
}

impl Starvation {
    /// The time that is left, or zero at the moment to act. The next wait then
    /// starts from there. None while playback does not wait.
    pub fn check(&mut self, waiting: bool, now: Instant) -> Option<Duration> {
        if !waiting {
            self.since = None;
            return None;
        }
        let since = *self.since.get_or_insert(now);
        let left = PATIENCE.saturating_sub(now.saturating_duration_since(since));
        if left.is_zero() {
            self.since = Some(now);
        }
        Some(left)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_starves_after_four_seconds_without_a_break() {
        let start = Instant::now();
        let mut starvation = Starvation::default();
        let mut at = |seconds, waiting| {
            let left = starvation.check(waiting, start + Duration::from_secs(seconds));
            left.map(|left| left.as_secs())
        };
        assert_eq!(at(0, true), Some(4));
        assert_eq!(at(3, true), Some(1));
        assert_eq!(at(3, false), None);
        assert_eq!(at(5, true), Some(4));
        assert_eq!(at(9, true), Some(0));
        assert_eq!(at(10, true), Some(3));
        assert_eq!(at(13, true), Some(0));
    }

    #[test]
    fn the_speed_follows_recent_traffic_and_falls_to_zero() {
        let start = Instant::now();
        let mut bandwidth = Bandwidth::default();
        let mut at = |ms, total| {
            bandwidth.sample(start + Duration::from_millis(ms), total);
            bandwidth.rate()
        };
        assert_eq!(at(0, 500), None);
        // Too early for another sample.
        assert_eq!(at(400, 900), None);
        assert_eq!(at(1000, 2500), Some(2000));
        assert_eq!(at(2000, 4500), Some(2000));
        for second in 3..=5 {
            at(second * 1000, 4500);
        }
        assert_eq!(at(6000, 4500), Some(0));
        // Nothing was measured while the panel was closed and playback paused.
        assert_eq!(at(60_000, 9_000_000), None);
        assert_eq!(at(61_000, 9_000_100), Some(100));
    }
}
