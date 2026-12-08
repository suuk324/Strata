use std::{
    collections::VecDeque,
    io,
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
        Arc, Mutex,
    },
    thread::{self, JoinHandle, Thread},
    time::{Duration, Instant},
};

use anyhow::{ensure, Result};
use tokio::sync::watch;

pub const MAX_BURST_BYTES: usize = 10_000;
const SPIN_WINDOW: Duration = Duration::from_micros(500);
const QUEUE_DEPTH: usize = 1024;

#[cfg(windows)]
struct OneMillisecondPeriod(bool);

#[cfg(windows)]
impl OneMillisecondPeriod {
    fn new() -> Self {
        Self(unsafe { timeBeginPeriod(1) } == 0)
    }
}

#[cfg(windows)]
impl Drop for OneMillisecondPeriod {
    fn drop(&mut self) {
        if self.0 {
            unsafe { timeEndPeriod(1) };
        }
    }
}

#[cfg(windows)]
#[link(name = "winmm")]
extern "system" {
    fn timeBeginPeriod(period: u32) -> u32;
    fn timeEndPeriod(period: u32) -> u32;
}

#[cfg(windows)]
mod windows_timer {
    use std::{
        ffi::c_void,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        time::Duration,
    };

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateWaitableTimerExW(
            attributes: *const c_void,
            name: *const u16,
            flags: u32,
            access: u32,
        ) -> *mut c_void;
        fn SetWaitableTimer(
            handle: *mut c_void,
            due: *const i64,
            period: i32,
            callback: Option<unsafe extern "system" fn(*mut c_void, u32, u32)>,
            context: *mut c_void,
            resume: i32,
        ) -> i32;
        fn WaitForSingleObject(handle: *mut c_void, timeout_ms: u32) -> u32;
    }

    pub(super) fn create() -> Option<OwnedHandle> {
        // Anonymous auto-reset timer with HIGH_RESOLUTION and query/modify/synchronize access.
        let handle =
            unsafe { CreateWaitableTimerExW(std::ptr::null(), std::ptr::null(), 2, 0x0010_0003) };
        if handle.is_null() {
            None
        } else {
            Some(unsafe { OwnedHandle::from_raw_handle(handle) })
        }
    }

    pub(super) fn wait(timer: &OwnedHandle, duration: Duration) -> bool {
        let due = -(duration.as_nanos().div_ceil(100).clamp(1, i64::MAX as u128) as i64);
        let raw = timer.as_raw_handle();
        // The due-time pointer is read synchronously, and the handle remains owned throughout.
        unsafe {
            SetWaitableTimer(raw, &due, 0, None, std::ptr::null_mut(), 0) != 0
                && WaitForSingleObject(raw, u32::MAX) == 0
        }
    }
}

pub struct HighResFrameTimer {
    next_deadline: Instant,
    interval: Duration,
    remainder: u32,
    carry: u32,
    fps: u32,
    #[cfg(windows)]
    _period: OneMillisecondPeriod,
    #[cfg(windows)]
    waitable: Option<std::os::windows::io::OwnedHandle>,
}

impl HighResFrameTimer {
    pub fn new(fps: u32) -> Result<Self> {
        ensure!((1..=1_000_000_000).contains(&fps), "invalid frame rate");
        Ok(Self {
            next_deadline: Instant::now(),
            interval: Duration::from_nanos(u64::from(1_000_000_000 / fps)),
            remainder: 1_000_000_000 % fps,
            carry: 0,
            fps,
            #[cfg(windows)]
            _period: OneMillisecondPeriod::new(),
            #[cfg(windows)]
            waitable: windows_timer::create(),
        })
    }

    pub fn wait_next(&mut self) -> Instant {
        self.next_deadline += self.interval;
        self.carry += self.remainder;
        if self.carry >= self.fps {
            self.next_deadline += Duration::from_nanos(1);
            self.carry -= self.fps;
        }
        let now = Instant::now();
        if now.saturating_duration_since(self.next_deadline) > self.interval * 2 {
            self.next_deadline = now;
            self.carry = 0;
        }
        let remaining = self.next_deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            return self.next_deadline;
        }
        #[cfg(windows)]
        if self
            .waitable
            .as_ref()
            .is_some_and(|timer| windows_timer::wait(timer, remaining))
        {
            return self.next_deadline;
        }
        thread::sleep(self.next_deadline.saturating_duration_since(Instant::now()));
        self.next_deadline
    }
}

/// Compatibility helper for producers that already use a Tokio watch channel.
pub fn latest_frame_channel<T>() -> (watch::Sender<Option<T>>, watch::Receiver<Option<T>>) {
    watch::channel(None)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketClass {
    Realtime,
    Control,
    VideoRepair,
    Video,
    Bulk,
}

pub struct PacedPacket {
    pub class: PacketClass,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PacerStats {
    pub sent_packets: u64,
    pub sent_bytes: u64,
    pub send_errors: u64,
    pub replaced_frames: u64,
}

struct Shared {
    rate_kbps: AtomicU32,
    bulk_kbps: AtomicU32,
    mtu: AtomicUsize,
    stopped: AtomicBool,
    video: Mutex<Option<VecDeque<Vec<u8>>>>,
    sent_packets: AtomicU64,
    sent_bytes: AtomicU64,
    send_errors: AtomicU64,
    replaced_frames: AtomicU64,
}

#[derive(Clone)]
pub struct PacerTx {
    realtime: SyncSender<Vec<u8>>,
    control: SyncSender<PacedPacket>,
    repair: SyncSender<PacedPacket>,
    bulk: SyncSender<Vec<u8>>,
    shared: Arc<Shared>,
    worker: Thread,
}

impl PacerTx {
    pub fn set_limits(&self, mtu: usize, rate_kbps: u32, bulk_kbps: u32) {
        self.shared.mtu.store(mtu, Ordering::Release);
        self.shared
            .rate_kbps
            .store(rate_kbps.max(1), Ordering::Relaxed);
        self.shared
            .bulk_kbps
            .store(bulk_kbps.min(rate_kbps), Ordering::Relaxed);
        self.worker.unpark();
    }

    pub fn set_mtu(&self, mtu: usize) {
        if self.shared.mtu.swap(mtu, Ordering::AcqRel) != mtu {
            self.worker.unpark();
        }
    }

    pub fn stats(&self) -> PacerStats {
        let shared = &self.shared;
        PacerStats {
            sent_packets: shared.sent_packets.load(Ordering::Relaxed),
            sent_bytes: shared.sent_bytes.load(Ordering::Relaxed),
            send_errors: shared.send_errors.load(Ordering::Relaxed),
            replaced_frames: shared.replaced_frames.load(Ordering::Relaxed),
        }
    }

    /// Never waits on a queue. The producer retains ownership on backpressure.
    pub fn try_send(
        &self,
        packet: PacedPacket,
    ) -> std::result::Result<(), TrySendError<PacedPacket>> {
        let class = packet.class;
        if self.shared.stopped.load(Ordering::Acquire) {
            return Err(TrySendError::Disconnected(packet));
        }
        let wrap = |bytes| PacedPacket { class, bytes };
        match class {
            PacketClass::Realtime | PacketClass::Bulk => {
                let queue = if class == PacketClass::Realtime {
                    &self.realtime
                } else {
                    &self.bulk
                };
                queue.try_send(packet.bytes).map_err(|error| match error {
                    TrySendError::Full(bytes) => TrySendError::Full(wrap(bytes)),
                    TrySendError::Disconnected(bytes) => TrySendError::Disconnected(wrap(bytes)),
                })?;
            }
            PacketClass::Control => self.control.try_send(packet)?,
            PacketClass::VideoRepair => self.repair.try_send(packet)?,
            PacketClass::Video => return Err(TrySendError::Full(packet)),
        }
        self.worker.unpark();
        Ok(())
    }

    /// Replaces the unread frame in one operation and drops the old frame outside the lock.
    pub fn publish_video(&self, packets: Vec<Vec<u8>>) -> Result<()> {
        let shared = &self.shared;
        ensure!(!shared.stopped.load(Ordering::Acquire), "pacer stopped");
        ensure!(!packets.is_empty(), "empty video frame");
        let mtu = shared.mtu.load(Ordering::Acquire).min(MAX_BURST_BYTES);
        ensure!(
            packets
                .iter()
                .all(|packet| !packet.is_empty() && packet.len() <= mtu),
            "pacer MTU exceeded"
        );
        let old = shared
            .video
            .lock()
            .expect("video slot poisoned")
            .replace(packets.into());
        if old.is_some() {
            shared.replaced_frames.fetch_add(1, Ordering::Relaxed);
        }
        self.worker.unpark();
        Ok(())
    }
}

pub struct Pacer {
    tx: PacerTx,
    join: Option<JoinHandle<()>>,
}

impl Pacer {
    /// The sink must do a nonblocking send. Socket congestion is reported as an error
    /// so a slow kernel or TURN connection cannot park the priority lane.
    pub fn spawn(
        mtu: usize,
        rate_kbps: u32,
        bulk_kbps: u32,
        mut sink: impl FnMut(&PacedPacket) -> io::Result<()> + Send + 'static,
    ) -> io::Result<Self> {
        let shared = Arc::new(Shared {
            rate_kbps: AtomicU32::new(rate_kbps.max(1)),
            bulk_kbps: AtomicU32::new(bulk_kbps.min(rate_kbps)),
            mtu: AtomicUsize::new(mtu),
            stopped: AtomicBool::new(false),
            video: Mutex::new(None),
            sent_packets: AtomicU64::new(0),
            sent_bytes: AtomicU64::new(0),
            send_errors: AtomicU64::new(0),
            replaced_frames: AtomicU64::new(0),
        });
        let (realtime, realtime_rx) = mpsc::sync_channel(QUEUE_DEPTH);
        let (control, control_rx) = mpsc::sync_channel(QUEUE_DEPTH);
        let (repair, repair_rx) = mpsc::sync_channel(QUEUE_DEPTH);
        let (bulk, bulk_rx) = mpsc::sync_channel(QUEUE_DEPTH);
        let worker_state = shared.clone();
        let join = thread::Builder::new()
            .name("strata-udp-pacer".into())
            .spawn(move || {
                run(
                    &worker_state,
                    realtime_rx,
                    control_rx,
                    repair_rx,
                    bulk_rx,
                    &mut sink,
                );
            })?;
        let worker = join.thread().clone();
        Ok(Self {
            tx: PacerTx {
                realtime,
                control,
                repair,
                bulk,
                shared,
                worker,
            },
            join: Some(join),
        })
    }

    pub fn sender(&self) -> PacerTx {
        self.tx.clone()
    }
}

impl Drop for Pacer {
    fn drop(&mut self) {
        self.tx.shared.stopped.store(true, Ordering::Release);
        self.tx.worker.unpark();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn serialization(bytes: usize, kbps: u32) -> Duration {
    Duration::from_nanos((bytes as u64 * 8_000_000).div_ceil(u64::from(kbps)))
}

fn run<F: FnMut(&PacedPacket) -> io::Result<()>>(
    shared: &Shared,
    realtime: Receiver<Vec<u8>>,
    control: Receiver<PacedPacket>,
    repair: Receiver<PacedPacket>,
    bulk: Receiver<Vec<u8>>,
    sink: &mut F,
) {
    #[cfg(windows)]
    let _period = OneMillisecondPeriod::new();
    let mut active_video = VecDeque::new();
    let mut pending_bulk = None;
    let mut pending_repair = None;
    let mut next_shaped = Instant::now();
    let mut next_bulk = next_shaped;
    let emit = |sink: &mut F, packet: PacedPacket| {
        let bytes = packet.bytes.len();
        let ceiling = shared.mtu.load(Ordering::Acquire).min(MAX_BURST_BYTES);
        if bytes == 0 || bytes > ceiling || sink(&packet).is_err() {
            shared.send_errors.fetch_add(1, Ordering::Relaxed);
        } else {
            shared.sent_packets.fetch_add(1, Ordering::Relaxed);
            shared.sent_bytes.fetch_add(bytes as u64, Ordering::Relaxed);
        }
    };
    while !shared.stopped.load(Ordering::Acquire) {
        // Recheck Stream 0 after each lower-priority datagram and during shaping waits.
        if let Ok(bytes) = realtime.try_recv() {
            let delay = serialization(bytes.len(), shared.rate_kbps.load(Ordering::Relaxed));
            emit(
                sink,
                PacedPacket {
                    class: PacketClass::Realtime,
                    bytes,
                },
            );
            next_shaped = next_shaped.max(Instant::now()) + delay;
            continue;
        }
        if let Ok(packet) = control.try_recv() {
            let delay = serialization(packet.bytes.len(), shared.rate_kbps.load(Ordering::Relaxed));
            emit(sink, packet);
            next_shaped = next_shaped.max(Instant::now()) + delay;
            continue;
        }
        if pending_repair.is_none() {
            pending_repair = repair.try_recv().ok();
        }
        let latest = shared
            .video
            .try_lock()
            .ok()
            .and_then(|mut slot| slot.take());
        if let Some(latest) = latest {
            if !active_video.is_empty() {
                shared.replaced_frames.fetch_add(1, Ordering::Relaxed);
            }
            active_video = latest;
        }
        if pending_bulk.is_none() {
            pending_bulk = bulk.try_recv().ok();
        }
        let bulk_rate = shared.bulk_kbps.load(Ordering::Relaxed);
        let now = Instant::now();
        let bulk_at =
            (pending_bulk.is_some() && bulk_rate > 0).then_some(next_shaped.max(next_bulk));
        let video_at =
            (pending_repair.is_some() || !active_video.is_empty()).then_some(next_shaped);
        let next = match (bulk_at, video_at) {
            (Some(bulk), Some(video)) => bulk.min(video),
            (Some(at), None) | (None, Some(at)) => at,
            (None, None) => {
                thread::park();
                continue;
            }
        };
        if next > now {
            let wait = next - now;
            if wait > SPIN_WINDOW {
                thread::park_timeout(wait - SPIN_WINDOW);
            } else {
                std::hint::spin_loop();
            }
            continue;
        }
        // Give bulk its configured residual share even when video never runs out.
        let packet = if bulk_at.is_some_and(|at| at <= now) {
            let bytes = pending_bulk.take().expect("ready bulk datagram");
            next_bulk = now + serialization(bytes.len(), bulk_rate);
            PacedPacket {
                class: PacketClass::Bulk,
                bytes,
            }
        } else if let Some(repair) = pending_repair.take() {
            repair
        } else {
            PacedPacket {
                class: PacketClass::Video,
                bytes: active_video.pop_front().expect("ready video"),
            }
        };
        let delay = serialization(packet.bytes.len(), shared.rate_kbps.load(Ordering::Relaxed));
        emit(sink, packet);
        // No catch-up burst after a scheduling stall. Each shaped quantum is one MTU,
        // always bounded by the 10 KB burst ceiling.
        next_shaped = Instant::now() + delay;
    }
}
