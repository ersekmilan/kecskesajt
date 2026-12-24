//! One tracing setup for every binary.
//!
//! Filter with `WINMAC_LOG` (falls back to `RUST_LOG`), e.g.
//! `WINMAC_LOG=winmac_loader=trace,info`. Debug and trace output exist
//! only in builds with the `diagnostics` feature; a plain release build
//! logs info and above whatever the filter asks for.
//!
//! Set `WINMAC_LOG_FILE` to an absolute path outside the repository to mirror
//! the same events to a plain-text file (SGR escapes stripped). Set
//! `WINMAC_SYNC_LOG=1` to write each event synchronously for debugging.

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// The most verbose level this build can log.
const CAP: LevelFilter = if cfg!(feature = "diagnostics") {
    LevelFilter::TRACE
} else {
    LevelFilter::INFO
};

const QUEUE_CAP: usize = 1024;
const BATCH_SIZE: usize = 64;
const FLUSH_TIMEOUT: Duration = Duration::from_millis(500);
const ERROR_TIMEOUT: Duration = Duration::from_millis(250);

static ACTIVE_TX: OnceLock<Arc<Queue>> = OnceLock::new();

pub fn init(default_level: &str) {
    let filter = std::env::var("WINMAC_LOG")
        .or_else(|_| std::env::var("RUST_LOG"))
        .ok()
        .and_then(|v| EnvFilter::try_new(v).ok())
        .unwrap_or_else(|| EnvFilter::new(default_level));
    let path = std::env::var_os("WINMAC_LOG_FILE");
    let writer = AsyncMakeWriter::new(path.as_deref().map(Path::new));
    let queue = writer.queue.clone();
    if with_writer(filter, writer).try_init().is_ok()
        && let Some(queue) = queue
    {
        let _ = ACTIVE_TX.set(queue);
    }
}

fn open_log(path: &Path) -> anyhow::Result<File> {
    anyhow::ensure!(path.is_absolute(), "expected an absolute log path");
    crate::ensure_outside_repo(path)?;
    Ok(File::create(path)?)
}

fn sync_log_enabled() -> bool {
    std::env::var("WINMAC_SYNC_LOG")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "on" | "ON"))
}

/// Drain events submitted before this call. A stalled pipe must not trap a
/// panic hook or prevent process exit. Never call this from an SEH handler.
pub fn flush() {
    if let Some(queue) = ACTIVE_TX.get()
        && queue.submitted.load(Ordering::Relaxed) & DIRECT_MODE == 0
    {
        queue.flush(FLUSH_TIMEOUT);
    }
}

/// Stop queueing and give the worker one flush deadline to finish.
pub fn shutdown() {
    if let Some(queue) = ACTIVE_TX.get() {
        queue.shutdown(FLUSH_TIMEOUT);
    }
}

/// Best-effort lock-free drain for native SEH crash handlers. Never allocates,
/// locks, or sends on the channel, since the faulting thread may have
/// interrupted any of those.
pub fn wait_drained_lockfree(max_ms: u64) {
    if let Some(queue) = ACTIVE_TX.get() {
        queue.wait_drained(Duration::from_millis(max_ms.min(150)));
    }
}

enum LogMsg {
    Line(Vec<u8>),
    Error(Arc<Mutex<Option<Vec<u8>>>>),
    Flush(SyncSender<()>),
}

// Close admission in the same atomic operation that snapshots the count.
const DIRECT_MODE: u64 = 1 << 63;

thread_local! {
    static DIRECT_STDERR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct Queue {
    tx: SyncSender<LogMsg>,
    dropped: Arc<AtomicU64>,
    submitted: AtomicU64,
    written: Arc<AtomicU64>,
    _worker: ShutdownGuard,
}

struct ShutdownGuard(Option<JoinHandle<()>>);

impl Drop for ShutdownGuard {
    fn drop(&mut self) {
        if let Some(worker) = self.0.take() {
            let _ = worker.join();
        }
    }
}

impl Queue {
    fn start(stderr: impl Write + Send + 'static, file: Option<Arc<File>>) -> io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel(QUEUE_CAP);
        let dropped = Arc::new(AtomicU64::new(0));
        let count = dropped.clone();
        let written = Arc::new(AtomicU64::new(0));
        let completed = written.clone();
        let worker = thread::Builder::new()
            .name("winmac-log".into())
            .spawn(move || {
                drain(rx, &count, &completed, stderr, file.as_deref());
            })?;
        Ok(Self {
            tx,
            dropped,
            submitted: AtomicU64::new(0),
            written,
            _worker: ShutdownGuard(Some(worker)),
        })
    }

    fn reserve(&self) -> bool {
        self.submitted
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n & DIRECT_MODE == 0).then_some(n + 1)
            })
            .is_ok()
    }

    fn enqueue_line(&self, buf: Vec<u8>) {
        if self.tx.try_send(LogMsg::Line(buf)).is_err() {
            self.submitted.fetch_sub(1, Ordering::Relaxed);
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn wait_drained(&self, timeout: Duration) -> bool {
        let mut target = self.submitted.load(Ordering::Relaxed) & !DIRECT_MODE;
        let start = Instant::now();
        while self.written.load(Ordering::Relaxed) < target {
            if start.elapsed() >= timeout {
                return false;
            }
            thread::yield_now();
            target = target.min(self.submitted.load(Ordering::Relaxed) & !DIRECT_MODE);
        }
        true
    }

    fn shutdown(&self, timeout: Duration) {
        if self.submitted.fetch_or(DIRECT_MODE, Ordering::Relaxed) & DIRECT_MODE == 0 {
            DIRECT_STDERR.set(self.wait_drained(timeout));
        }
    }

    fn flush(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let (ack, done) = mpsc::sync_channel(1);
        let mut msg = LogMsg::Flush(ack);
        loop {
            match self.tx.try_send(msg) {
                Ok(()) => {
                    return done
                        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                        .is_ok();
                }
                Err(TrySendError::Full(retry)) if Instant::now() < deadline => {
                    msg = retry;
                    thread::sleep(Duration::from_millis(1));
                }
                Err(_) => return false,
            }
        }
    }
}

struct AsyncMakeWriter {
    queue: Option<Arc<Queue>>,
    file: Option<Arc<File>>,
}

impl AsyncMakeWriter {
    fn new(path: Option<&Path>) -> Self {
        let file = path
            .filter(|path| !path.as_os_str().is_empty())
            .and_then(|path| match open_log(path) {
                Ok(file) => Some(Arc::new(file)),
                Err(error) => {
                    eprintln!("logging: cannot open {path:?}: {error}, continuing with stderr");
                    None
                }
            });
        let queue = if sync_log_enabled() {
            None
        } else {
            match Queue::start(io::stderr(), file.clone()) {
                Ok(queue) => Some(Arc::new(queue)),
                Err(error) => {
                    eprintln!("logging: cannot start worker: {error}, continuing synchronously");
                    None
                }
            }
        };
        Self { queue, file }
    }

    fn write_file(&self, buf: &[u8]) {
        if let Some(mut file) = self.file.as_deref() {
            let _ = file.write_all(plain_text(buf, &mut Vec::new()));
        }
    }

    fn direct(&self, buf: &[u8]) {
        self.write_file(buf);
        let _ = io::stderr().write_all(buf);
    }

    fn submit(&self, buf: Vec<u8>, urgent: bool) {
        let Some(queue) = &self.queue else {
            return self.direct(&buf);
        };
        if !queue.reserve() {
            return if DIRECT_STDERR.get() {
                self.direct(&buf)
            } else {
                self.write_file(&buf)
            };
        }
        if !urgent {
            queue.enqueue_line(buf);
            return;
        }

        let pending = Arc::new(Mutex::new(Some(buf)));
        let queued = queue.tx.try_send(LogMsg::Error(pending.clone())).is_ok();
        if !queued || !queue.flush(ERROR_TIMEOUT) {
            let buf = pending.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(buf) = buf {
                self.write_file(&buf);
                queue.submitted.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }
}

impl<'a> MakeWriter<'a> for AsyncMakeWriter {
    type Writer = LineWriter<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        LineWriter {
            output: self,
            buf: Vec::with_capacity(256),
            urgent: false,
        }
    }

    fn make_writer_for(&'a self, meta: &tracing::Metadata<'_>) -> Self::Writer {
        let mut writer = self.make_writer();
        writer.urgent = *meta.level() == tracing::Level::ERROR;
        writer
    }
}

struct LineWriter<'a> {
    output: &'a AsyncMakeWriter,
    buf: Vec<u8>,
    urgent: bool,
}

impl Write for LineWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.buf.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for LineWriter<'_> {
    fn drop(&mut self) {
        if !self.buf.is_empty() {
            self.output
                .submit(std::mem::take(&mut self.buf), self.urgent);
        }
    }
}

fn plain_text<'a>(mut line: &'a [u8], scratch: &'a mut Vec<u8>) -> &'a [u8] {
    if !line.contains(&0x1b) {
        return line;
    }
    scratch.clear();
    while let Some(at) = line.iter().position(|&b| b == 0x1b) {
        scratch.extend_from_slice(&line[..at]);
        line = &line[at + 1..];
        if let Some(params) = line.strip_prefix(b"[") {
            let n = params
                .iter()
                .take_while(|&&b| b.is_ascii_digit() || matches!(b, b';' | b':'))
                .count();
            if params.get(n) == Some(&b'm') {
                line = &params[n + 1..];
                continue;
            }
        }
        scratch.push(0x1b);
    }
    scratch.extend_from_slice(line);
    scratch
}

fn drain(
    rx: Receiver<LogMsg>,
    dropped: &AtomicU64,
    written: &AtomicU64,
    stderr: impl Write,
    file: Option<&File>,
) {
    let mut stderr = BufWriter::new(stderr);
    let mut file = file.map(BufWriter::new);
    let mut scratch = Vec::new();
    loop {
        let first = rx.recv().ok();
        let closed = first.is_none();
        let mut ack = None;
        let mut events = 0;
        for msg in first.into_iter().chain(rx.try_iter()).take(BATCH_SIZE) {
            let line = match msg {
                LogMsg::Line(buf) => {
                    events += 1;
                    buf
                }
                LogMsg::Error(pending) => {
                    let Some(buf) = pending.lock().unwrap_or_else(|e| e.into_inner()).take() else {
                        continue;
                    };
                    events += 1;
                    if let Some(file) = &mut file {
                        let _ = file.write_all(plain_text(&buf, &mut scratch));
                        let _ = file.flush();
                    }
                    let _ = stderr.write_all(&buf);
                    break;
                }
                LogMsg::Flush(done) => {
                    ack = Some(done);
                    break;
                }
            };
            if let Some(file) = &mut file {
                let _ = file.write_all(plain_text(&line, &mut scratch));
            }
            let _ = stderr.write_all(&line);
        }
        let count = dropped.swap(0, Ordering::Relaxed);
        if count != 0 {
            let notice = format!("[logging: dropped {count} events while output was slow]\n");
            if let Some(file) = &mut file {
                let _ = file.write_all(notice.as_bytes());
            }
            let _ = stderr.write_all(notice.as_bytes());
        }
        if let Some(file) = &mut file {
            let _ = file.flush();
        }
        let _ = stderr.flush();
        written.fetch_add(events, Ordering::Relaxed);
        if let Some(done) = ack {
            let _ = done.send(());
        }
        if closed {
            return;
        }
    }
}

fn with_writer(
    filter: EnvFilter,
    writer: AsyncMakeWriter,
) -> impl tracing::Subscriber + Send + Sync {
    tracing_subscriber::registry().with(CAP).with(filter).with(
        tracing_subscriber::fmt::layer()
            .with_target(true)
            .with_writer(writer),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl Write for Capture {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn plain_text_strips_only_sgr_sequences() {
        let mut scratch = Vec::new();
        let input = b"\x1b[32mINFO\x1b[0m hello \x1b[1;31merr\x1b[m\n";
        assert_eq!(plain_text(input, &mut scratch), b"INFO hello err\n");
        let non_sgr = b"keep \x1b[2J clear";
        assert_eq!(plain_text(non_sgr, &mut scratch), non_sgr);
    }

    #[test]
    fn queue_drains_and_flushes_in_order() {
        let out = Arc::new(Mutex::new(Vec::new()));
        let queue = Queue::start(Capture(out.clone()), None).unwrap();
        assert!(queue.reserve());
        queue.enqueue_line(b"first\n".to_vec());
        assert!(queue.reserve());
        queue.enqueue_line(b"second\n".to_vec());
        assert!(queue.flush(Duration::from_secs(1)));
        assert!(queue.wait_drained(Duration::from_millis(50)));
        assert_eq!(*out.lock().unwrap(), b"first\nsecond\n");
        queue.shutdown(Duration::from_secs(1));
        assert!(!queue.reserve());
    }
}
