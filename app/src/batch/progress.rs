use super::{completed_work_fraction, estimated_remaining_seconds, ProgressEvent, ProgressSink};
use parking_lot::Mutex;
use std::time::{Duration, Instant};

struct Counters {
    by_demo: Vec<u64>,
    bytes: u64,
    finished: usize,
    active: usize,
    last_update: Instant,
    last_log: Option<Instant>,
}

/// Keep one byte-weighted contribution per demo. A completion replaces the
/// partial reading, so parallel workers cannot count the same work twice.
pub(super) struct PhaseProgress<'a> {
    sink: &'a ProgressSink,
    phase: u8,
    parse_weight: f32,
    total_bytes: u64,
    estimate: u64,
    after: u64,
    started: Instant,
    counters: Mutex<Counters>,
}

impl<'a> PhaseProgress<'a> {
    pub fn new(
        sink: &'a ProgressSink,
        phase: u8,
        parse_weight: f32,
        demos: usize,
        total_bytes: u64,
        estimate: u64,
        after: u64,
    ) -> Self {
        let started = Instant::now();
        Self {
            sink,
            phase,
            parse_weight,
            total_bytes,
            estimate,
            after,
            started,
            counters: Mutex::new(Counters {
                by_demo: vec![0; demos],
                bytes: 0,
                finished: 0,
                active: 0,
                last_update: started,
                last_log: None,
            }),
        }
    }

    pub fn begin(&self, limit: usize) {
        let mut state = self.counters.lock();
        state.active += 1;
        self.publish(&mut state, limit);
    }

    pub fn update(&self, order: usize, size: u64, fraction: f64, limit: usize) {
        let mut state = self.counters.lock();
        let done = fraction >= 1.0;
        let bytes = (size as f64 * fraction.clamp(0.0, 1.0)) as u64;
        let previous = state.by_demo[order - 1];
        if bytes > previous {
            state.bytes += bytes - previous;
            state.by_demo[order - 1] = bytes;
        }
        if done {
            state.active -= 1;
            state.finished += 1;
        }
        if done || state.last_update.elapsed() >= Duration::from_millis(200) {
            self.publish(&mut state, limit);
        }
    }

    fn publish(&self, state: &mut Counters, limit: usize) {
        state.last_update = Instant::now();
        let total = state.by_demo.len();
        let progress =
            completed_work_fraction(state.bytes, self.total_bytes, state.finished, total);
        let elapsed = self.started.elapsed();
        let estimate = if elapsed.as_secs() < 2 && state.finished == 0 {
            self.estimate
        } else {
            estimated_remaining_seconds(state.bytes, self.total_bytes, elapsed)
                .unwrap_or(self.estimate)
        };
        let fraction = if self.phase == 1 {
            progress * self.parse_weight
        } else {
            self.parse_weight + progress * (1.0 - self.parse_weight)
        };
        let eta = estimate.saturating_add(self.after).max(1);
        let fraction = fraction.min(0.99);
        let first_measurement = state.last_log.is_none() && progress > 0.0;
        if first_measurement
            || state.finished == total
            || state
                .last_log
                .is_some_and(|time| time.elapsed() >= Duration::from_secs(3))
        {
            state.last_log = Some(Instant::now());
            let phase = if self.phase == 1 {
                "Parsing"
            } else {
                "Analyzing"
            };
            let left = if self.phase == 2 && state.finished == total {
                "Saving results".to_owned()
            } else {
                format!("about {} left", super::format_duration(eta))
            };
            (self.sink)(ProgressEvent::Log(format!(
                "[{}] {phase} · {}/{} demos finished · {} active · {left}",
                percent(fraction),
                state.finished,
                total,
                state.active,
            )));
        }
        (self.sink)(ProgressEvent::Phase {
            phase: self.phase,
            completed: state.finished,
            total,
            fraction,
            eta_seconds: Some(eta),
            active_workers: state.active,
            worker_limit: limit,
        });
    }
}

pub(crate) fn percent(value: f32) -> String {
    if value <= 0.0 {
        "Starting…".into()
    } else if value < 0.001 {
        "<0.1%".into()
    } else {
        format!("{:.1}%", value * 100.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn mixed_size_jobs_report_partial_bytes_once_before_any_finish() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let output = events.clone();
        let sink: ProgressSink = Arc::new(move |event| output.lock().push(event));
        let phase = PhaseProgress::new(&sink, 1, 0.5, 2, 100, 10, 10);
        phase.begin(2);
        phase.counters.lock().last_update -= Duration::from_secs(1);
        phase.update(2, 80, 0.5, 2);
        phase.begin(2);
        phase.update(2, 80, 0.4, 2);
        phase.update(1, 20, 1.0, 2);
        phase.update(2, 80, 1.0, 2);
        let rows: Vec<_> = events
            .lock()
            .iter()
            .filter_map(|e| match e {
                ProgressEvent::Phase {
                    completed,
                    active_workers,
                    fraction,
                    ..
                } => Some((
                    *completed,
                    *active_workers,
                    (*fraction * 100.0).round() as u32,
                )),
                _ => None,
            })
            .collect();
        assert!(rows.contains(&(0, 1, 20)));
        assert!(rows.contains(&(1, 1, 30)));
        assert_eq!(rows.last(), Some(&(2, 0, 50)));
    }
}
