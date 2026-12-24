use std::time::Instant;

pub(crate) struct MixerCpu<T> {
    thread: Option<T>,
    baseline: Option<(Instant, u64)>,
}

impl<T: Copy + Eq> MixerCpu<T> {
    pub(crate) const fn new() -> Self {
        Self {
            thread: None,
            baseline: None,
        }
    }

    // Observe every poll, so A → B → A also invalidates the window.
    pub(crate) fn observe(&mut self, thread: T) {
        if self.thread != Some(thread) {
            self.thread = Some(thread);
            self.baseline = None;
        }
    }

    // Each report boundary starts a fresh interval. A failed query clears the
    // baseline, so a later report cannot span a missing boundary.
    pub(crate) fn sample(&mut self, at: Instant, cpu_100ns: Option<u64>) -> Option<(f64, f64)> {
        let old = std::mem::replace(&mut self.baseline, cpu_100ns.map(|cpu| (at, cpu)));
        let (previous_at, previous_cpu) = old?;
        let elapsed = at.checked_duration_since(previous_at)?;
        if elapsed.is_zero() {
            return None;
        }
        let cpu_ms = cpu_100ns?.checked_sub(previous_cpu)? as f64 / 10_000.0;
        Some((cpu_ms, cpu_ms / (elapsed.as_secs_f64() * 10.0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn at(start: Instant, seconds: u64) -> Instant {
        start + Duration::from_secs(seconds)
    }

    #[test]
    fn same_thread_uses_actual_sample_interval() {
        let start = Instant::now();
        let mut cpu = MixerCpu::new();
        cpu.observe(7);
        cpu.sample(start, Some(10_000_000));
        cpu.observe(7);
        assert_eq!(
            cpu.sample(at(start, 4), Some(30_000_000)),
            Some((2_000.0, 50.0))
        );
    }

    #[test]
    fn first_sample_only_establishes_baseline() {
        let mut cpu = MixerCpu::new();
        cpu.observe(7);
        assert_eq!(cpu.sample(Instant::now(), Some(50_000_000)), None);
    }

    #[test]
    fn late_first_mixer_poll_after_opus_initializes_diag() {
        let opus_start = Instant::now();
        let mut cpu = MixerCpu::new();
        // Opus creates the shared diagnostics state but makes no mixer CPU observation.
        cpu.observe(7);
        assert_eq!(cpu.sample(at(opus_start, 20), Some(150_000_000)), None);
        cpu.observe(7);
        assert_eq!(
            cpu.sample(at(opus_start, 24), Some(160_000_000)),
            Some((1_000.0, 25.0)),
        );
    }

    #[test]
    fn different_reporting_thread_establishes_its_own_baseline() {
        let start = Instant::now();
        let mut cpu = MixerCpu::new();
        cpu.observe(7);
        cpu.sample(start, Some(10_000_000));
        cpu.observe(8);
        assert_eq!(cpu.sample(at(start, 3), Some(600_000_000)), None);
        cpu.observe(8);
        assert_eq!(
            cpu.sample(at(start, 6), Some(609_000_000)),
            Some((900.0, 30.0))
        );
    }

    #[test]
    fn intervening_caller_invalidates_window_even_if_original_thread_returns() {
        let start = Instant::now();
        let mut cpu = MixerCpu::new();
        cpu.observe(7);
        cpu.sample(start, Some(10_000_000));
        cpu.observe(8);
        cpu.observe(7);
        assert_eq!(cpu.sample(at(start, 3), Some(19_000_000)), None);
        assert_eq!(
            cpu.sample(at(start, 6), Some(28_000_000)),
            Some((900.0, 30.0))
        );
    }

    #[test]
    fn counter_rollback_reseeds_without_reporting_zero_percent() {
        let start = Instant::now();
        let mut cpu = MixerCpu::new();
        cpu.observe(7);
        cpu.sample(start, Some(50_000_000));
        assert_eq!(cpu.sample(at(start, 3), Some(10_000_000)), None);
        assert_eq!(
            cpu.sample(at(start, 6), Some(19_000_000)),
            Some((900.0, 30.0))
        );
    }

    #[test]
    fn failed_query_breaks_continuity_until_two_successful_samples() {
        let start = Instant::now();
        let mut cpu = MixerCpu::new();
        cpu.observe(7);
        cpu.sample(start, Some(10_000_000));
        assert_eq!(cpu.sample(at(start, 3), None), None);
        assert_eq!(cpu.sample(at(start, 6), Some(20_000_000)), None);
        assert_eq!(
            cpu.sample(at(start, 9), Some(29_000_000)),
            Some((900.0, 30.0))
        );
    }

    #[test]
    fn zero_elapsed_time_is_invalid_but_zero_cpu_delta_is_valid() {
        let start = Instant::now();
        let mut cpu = MixerCpu::new();
        cpu.observe(7);
        cpu.sample(start, Some(0));
        assert_eq!(cpu.sample(start, Some(0)), None);
        assert_eq!(cpu.sample(at(start, 3), Some(0)), Some((0.0, 0.0)));
    }
}
