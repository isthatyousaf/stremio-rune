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

#[cfg(test)]
mod tests {
    use super::*;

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
