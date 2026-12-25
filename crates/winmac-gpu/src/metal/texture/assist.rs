use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, mpsc};

pub(super) struct Helpers {
    pool: rayon::ThreadPool,
    pending: Arc<AtomicUsize>,
}

pub(super) fn pool() -> Option<&'static Helpers> {
    static HELPERS: OnceLock<Option<Helpers>> = OnceLock::new();
    HELPERS
        .get_or_init(|| {
            if !crate::switch::on("WINMAC_UPLOAD_ASSIST") {
                return None;
            }
            Helpers::new(3)
                .map_err(|error| tracing::warn!(%error, "using global pool for texture uploads"))
                .ok()
        })
        .as_ref()
}

impl Helpers {
    fn new(threads: usize) -> Result<Self, rayon::ThreadPoolBuildError> {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|index| format!("upload {index}"))
            .start_handler(|_| crate::metal::bridge::promote_frame_thread("upload"))
            .build()?;
        Ok(Self {
            pool,
            pending: Arc::default(),
        })
    }

    pub(super) fn run<Output: Send + 'static>(
        &self,
        count: usize,
        encode: impl Fn(usize) -> Output + Send + Sync + 'static,
    ) -> Vec<Output> {
        let next = AtomicUsize::new(0);
        let (send, receive) = mpsc::channel();
        let consume = Arc::new(move || {
            loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                if index >= count {
                    break;
                }
                let result = catch_unwind(AssertUnwindSafe(|| encode(index)));
                if send.send((index, result)).is_err() {
                    break;
                }
            }
        });
        let limit = self.pool.current_num_threads();
        for _ in 0..count.saturating_sub(1).min(limit) {
            if self
                .pending
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |pending| {
                    (pending < limit).then_some(pending + 1)
                })
                .is_err()
            {
                break;
            }
            let pending = self.pending.clone();
            let weak = Arc::downgrade(&consume);
            self.pool.spawn(move || {
                if let Some(run) = weak.upgrade() {
                    run();
                }
                pending.fetch_sub(1, Ordering::Relaxed);
            });
        }
        consume();
        drop(consume);
        let mut results: Vec<_> = receive.iter().take(count).collect();
        assert_eq!(results.len(), count);
        results.sort_unstable_by_key(|item| item.0);
        results
            .into_iter()
            .map(|(_, result)| result.unwrap_or_else(|error| resume_unwind(error)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caller_finishes_without_waiting_for_busy_workers() {
        let helpers = Helpers::new(1).unwrap();
        let (started, ready) = mpsc::channel();
        let (release, waiting) = mpsc::channel();
        helpers.pool.spawn(move || {
            started.send(()).unwrap();
            let _ = waiting.recv_timeout(std::time::Duration::from_secs(5));
        });
        ready.recv().unwrap();
        let caller = std::thread::current().id();
        for _ in 0..2 {
            let output = helpers.run(8, move |index| {
                assert_eq!(std::thread::current().id(), caller);
                index
            });
            assert_eq!(output, (0..8).collect::<Vec<_>>());
            assert_eq!(helpers.pending.load(Ordering::Relaxed), 1);
        }
        release.send(()).unwrap();
    }

    #[test]
    fn a_late_first_bucket_keeps_its_position() {
        let helpers = Helpers::new(1).unwrap();
        let (send, receive) = mpsc::channel();
        let waiting = std::sync::Mutex::new(receive);
        let output = helpers.run(2, move |index| {
            if index == 0 {
                waiting
                    .lock()
                    .unwrap()
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap();
            } else {
                send.send(()).unwrap();
            }
            (index, std::thread::current().id())
        });
        assert_eq!((output[0].0, output[1].0), (0, 1));
        assert_ne!(output[0].1, output[1].1);
    }

    #[test]
    fn each_bucket_runs_once_and_results_keep_their_order() {
        let helpers = Helpers::new(3).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        for _ in 0..100 {
            let counter = calls.clone();
            let output = helpers.run(8, move |index| {
                counter.fetch_add(1, Ordering::Relaxed);
                if index.is_multiple_of(2) {
                    std::thread::yield_now();
                }
                index
            });
            assert_eq!(output, (0..8).collect::<Vec<_>>());
        }
        assert_eq!(calls.load(Ordering::Relaxed), 800);
    }
}
