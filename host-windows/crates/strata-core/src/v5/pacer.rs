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
const WAN_BURST_CAP_BYTES: usize = 9_600;
const LAN_BURST_CAP_BYTES: usize = 16_384;
const SPIN_WINDOW: Duration = Duration::from_micros(300);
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
        fn CreateEventW(
            attributes: *const c_void,
            manual_reset: i32,
            initial_state: i32,
            name: *const u16,
        ) -> *mut c_void;
        fn SetEvent(handle: *mut c_void) -> i32;
        fn WaitForMultipleObjects(
            count: u32,
            handles: *const *mut c_void,
            wait_all: i32,
            timeout_ms: u32,
        ) -> u32;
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

    pub(super) fn create_event() -> Option<OwnedHandle> {
        let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if handle.is_null() {
            None
        } else {
            Some(unsafe { OwnedHandle::from_raw_handle(handle) })
        }
    }

    pub(super) fn signal_event(event: &OwnedHandle) {
        unsafe {
            SetEvent(event.as_raw_handle());
        }
    }

    pub(super) fn wait_idle(event: &OwnedHandle) {
        unsafe {
            WaitForSingleObject(event.as_raw_handle(), u32::MAX);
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

    pub(super) fn wait_or_wake(timer: &OwnedHandle, wake: &OwnedHandle, duration: Duration) -> bool {
        let due = -(duration.as_nanos().div_ceil(100).clamp(1, i64::MAX as u128) as i64);
        let raw_timer = timer.as_raw_handle();
        let handles = [wake.as_raw_handle(), raw_timer];
        unsafe {
            SetWaitableTimer(raw_timer, &due, 0, None, std::ptr::null_mut(), 0) != 0
                && WaitForMultipleObjects(2, handles.as_ptr(), 0, u32::MAX) < 2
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

struct VideoSlot {
    packets: VecDeque<Vec<u8>>,
    is_keyframe: bool,
}

struct Shared {
    rate_kbps: AtomicU32,
    bulk_kbps: AtomicU32,
    mtu: AtomicUsize,
    stopped: AtomicBool,
    video: Mutex<Option<VideoSlot>>,
    sent_packets: AtomicU64,
    sent_bytes: AtomicU64,
    send_errors: AtomicU64,
    replaced_frames: AtomicU64,
    #[cfg(windows)]
    wake_event: Option<std::os::windows::io::OwnedHandle>,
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
    fn wake(&self) {
        #[cfg(windows)]
        if let Some(event) = &self.shared.wake_event {
            windows_timer::signal_event(event);
        }
        self.worker.unpark();
    }

    pub fn set_limits(&self, mtu: usize, rate_kbps: u32, bulk_kbps: u32) {
        self.shared.mtu.store(mtu, Ordering::Release);
        self.shared
            .rate_kbps
            .store(rate_kbps.max(1), Ordering::Relaxed);
        self.shared
            .bulk_kbps
            .store(bulk_kbps.min(rate_kbps), Ordering::Relaxed);
        self.wake();
    }

    pub fn set_mtu(&self, mtu: usize) {
        if self.shared.mtu.swap(mtu, Ordering::AcqRel) != mtu {
            self.wake();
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
        self.wake();
        Ok(())
    }

    /// Replaces the unread frame in one operation and drops the old frame outside the lock.
    pub fn publish_video(&self, packets: Vec<Vec<u8>>) -> Result<()> {
        self.publish_video_frame(packets, false)
    }

    /// Enqueues the latest unread video frame while preserving any waiting keyframe against
    /// non-keyframe overwrites.
    pub fn publish_video_frame(&self, packets: Vec<Vec<u8>>, is_keyframe: bool) -> Result<()> {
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
        let incoming = VideoSlot {
            packets: packets.into(),
            is_keyframe,
        };
        let dropped = {
            let mut slot = shared.video.lock().expect("video slot poisoned");
            if let Some(existing) = slot.as_ref() {
                if existing.is_keyframe && !is_keyframe {
                    Some(incoming)
                } else {
                    slot.replace(incoming)
                }
            } else {
                *slot = Some(incoming);
                None
            }
        };
        if dropped.is_some() {
            shared.replaced_frames.fetch_add(1, Ordering::Relaxed);
        }
        self.wake();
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
            #[cfg(windows)]
            wake_event: windows_timer::create_event(),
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
        self.tx.wake();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn burst_ceiling_bytes(mtu: usize, rate_kbps: u32) -> usize {
    let mtu = mtu.clamp(1, MAX_BURST_BYTES);
    if mtu >= 1300 && rate_kbps > 60_000 {
        LAN_BURST_CAP_BYTES.max(mtu)
    } else {
        // Reserve one millisecond of token refill below WAN_BURST_CAP_BYTES so even after
        // an OS wakeup stall the resulting 1 ms sliding burst remains <= MAX_BURST_BYTES.
        WAN_BURST_CAP_BYTES
            .saturating_sub(rate_kbps as usize / 8)
            .max(mtu.saturating_mul(2).min(WAN_BURST_CAP_BYTES))
            .max(mtu)
    }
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
    #[cfg(windows)]
    let timer = windows_timer::create();
    let mut active_video: Option<VideoSlot> = None;
    let mut pending_bulk: Option<Vec<u8>> = None;
    let mut pending_repair: Option<PacedPacket> = None;
    let init_mtu = shared.mtu.load(Ordering::Acquire).clamp(1, MAX_BURST_BYTES);
    let mut tokens_bytes = init_mtu.min(1500) as f64;
    let mut bulk_tokens_bytes = tokens_bytes;
    let mut last_refill = Instant::now();
    let mut had_shaped_backlog = false;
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
    let refill_tokens = |tokens: &mut f64,
                         bulk_tokens: &mut f64,
                         last: &mut Instant,
                         now: Instant,
                         backlog: bool| {
        let mtu = shared.mtu.load(Ordering::Acquire).clamp(1, MAX_BURST_BYTES);
        let rate_kbps = shared.rate_kbps.load(Ordering::Relaxed).max(1);
        let bulk_rate = shared.bulk_kbps.load(Ordering::Relaxed).min(rate_kbps);
        let dt_secs = now.saturating_duration_since(*last).as_secs_f64();
        *last = now;
        let idle_cap = mtu.min(1500) as f64;
        let main_cap = if backlog {
            burst_ceiling_bytes(mtu, rate_kbps) as f64
        } else {
            idle_cap
        };
        let b_cap = if backlog {
            (burst_ceiling_bytes(mtu, bulk_rate.max(1)).min(WAN_BURST_CAP_BYTES)) as f64
        } else {
            idle_cap
        };
        *tokens = (*tokens + dt_secs * rate_kbps as f64 * 125.0).min(main_cap);
        *bulk_tokens = (*bulk_tokens + dt_secs * bulk_rate as f64 * 125.0).min(b_cap);
    };
    while !shared.stopped.load(Ordering::Acquire) {
        // Recheck Stream 0 after each lower-priority datagram and during shaping waits.
        if let Ok(bytes) = realtime.try_recv() {
            let len = bytes.len() as f64;
            emit(
                sink,
                PacedPacket {
                    class: PacketClass::Realtime,
                    bytes,
                },
            );
            let now = Instant::now();
            refill_tokens(
                &mut tokens_bytes,
                &mut bulk_tokens_bytes,
                &mut last_refill,
                now,
                had_shaped_backlog,
            );
            let mtu = shared.mtu.load(Ordering::Acquire).clamp(1, MAX_BURST_BYTES);
            let rate_kbps = shared.rate_kbps.load(Ordering::Relaxed).max(1);
            let floor = -(burst_ceiling_bytes(mtu, rate_kbps) as f64);
            tokens_bytes = (tokens_bytes - len).max(floor);
            continue;
        }
        if let Ok(packet) = control.try_recv() {
            let len = packet.bytes.len() as f64;
            emit(sink, packet);
            let now = Instant::now();
            refill_tokens(
                &mut tokens_bytes,
                &mut bulk_tokens_bytes,
                &mut last_refill,
                now,
                had_shaped_backlog,
            );
            let mtu = shared.mtu.load(Ordering::Acquire).clamp(1, MAX_BURST_BYTES);
            let rate_kbps = shared.rate_kbps.load(Ordering::Relaxed).max(1);
            let floor = -(burst_ceiling_bytes(mtu, rate_kbps) as f64);
            tokens_bytes = (tokens_bytes - len).max(floor);
            continue;
        }
        if pending_repair.is_none() {
            pending_repair = repair.try_recv().ok();
        }
        let next_video = if let Ok(mut slot) = shared.video.try_lock() {
            let finished = active_video
                .as_ref()
                .is_none_or(|frame| frame.packets.is_empty());
            if finished {
                slot.take()
            } else if !active_video.as_ref().is_some_and(|frame| frame.is_keyframe)
                && slot.as_ref().is_some_and(|pending| pending.is_keyframe)
            {
                shared.replaced_frames.fetch_add(1, Ordering::Relaxed);
                slot.take()
            } else {
                None
            }
        } else {
            None
        };
        if let Some(latest) = next_video {
            active_video = Some(latest);
        } else if active_video
            .as_ref()
            .is_some_and(|frame| frame.packets.is_empty())
        {
            active_video = None;
        }
        if pending_bulk.is_none() {
            pending_bulk = bulk.try_recv().ok();
        }
        let now = Instant::now();
        refill_tokens(
            &mut tokens_bytes,
            &mut bulk_tokens_bytes,
            &mut last_refill,
            now,
            had_shaped_backlog,
        );
        let rate_kbps = shared.rate_kbps.load(Ordering::Relaxed).max(1);
        let bulk_rate = shared.bulk_kbps.load(Ordering::Relaxed).min(rate_kbps);
        let bulk_len = pending_bulk.as_ref().filter(|_| bulk_rate > 0).map(Vec::len);
        let video_len = pending_repair
            .as_ref()
            .map(|p| p.bytes.len())
            .or_else(|| {
                active_video
                    .as_ref()
                    .and_then(|frame| frame.packets.front())
                    .map(Vec::len)
            });

        if bulk_len.is_none() && video_len.is_none() {
            had_shaped_backlog = false;
            #[cfg(windows)]
            if let Some(wake) = &shared.wake_event {
                windows_timer::wait_idle(wake);
                continue;
            }
            thread::park();
            continue;
        }
        had_shaped_backlog = true;

        let bulk_ready = bulk_len
            .is_some_and(|len| tokens_bytes >= len as f64 && bulk_tokens_bytes >= len as f64);
        let video_ready = video_len.is_some_and(|len| tokens_bytes >= len as f64);
        if bulk_ready {
            let bytes = pending_bulk.take().expect("ready bulk datagram");
            let len = bytes.len() as f64;
            tokens_bytes -= len;
            bulk_tokens_bytes -= len;
            emit(
                sink,
                PacedPacket {
                    class: PacketClass::Bulk,
                    bytes,
                },
            );
            continue;
        }
        if video_ready {
            let packet = if let Some(repair) = pending_repair.take() {
                repair
            } else {
                let frame = active_video.as_mut().expect("active video");
                let bytes = frame.packets.pop_front().expect("ready video");
                if frame.packets.is_empty() {
                    active_video = None;
                }
                PacedPacket {
                    class: PacketClass::Video,
                    bytes,
                }
            };
            tokens_bytes -= packet.bytes.len() as f64;
            emit(sink, packet);
            continue;
        }

        let video_wait = video_len.map(|len| {
            let deficit = (len as f64 - tokens_bytes).max(0.0);
            Duration::from_secs_f64(deficit / (rate_kbps as f64 * 125.0))
        });
        let bulk_wait = bulk_len.map(|len| {
            let main_wait = Duration::from_secs_f64(
                (len as f64 - tokens_bytes).max(0.0) / (rate_kbps as f64 * 125.0),
            );
            let b_wait = Duration::from_secs_f64(
                (len as f64 - bulk_tokens_bytes).max(0.0) / (bulk_rate as f64 * 125.0),
            );
            main_wait.max(b_wait)
        });
        let wait = match (bulk_wait, video_wait) {
            (Some(b), Some(v)) => b.min(v),
            (Some(w), None) | (None, Some(w)) => w,
            (None, None) => Duration::ZERO,
        };
        if wait > SPIN_WINDOW {
            let sleep = wait - SPIN_WINDOW;
            #[cfg(windows)]
            if let (Some(t), Some(wake)) = (&timer, &shared.wake_event) {
                windows_timer::wait_or_wake(t, wake, sleep);
                continue;
            }
            thread::park_timeout(sleep);
        } else {
            std::hint::spin_loop();
        }
    }
}
