//! High-resolution rolling frame pacer (`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`),
//! Delay-Gradient GCC adaptive bitrate controller, and RFC 1951 raw-deflate cursor helper.

use std::collections::VecDeque;
use std::io::Write;
use std::time::{Duration, Instant};

use flate2::write::DeflateEncoder;
use flate2::Compression;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{
    CreateWaitableTimerExW, SetWaitableTimer, WaitForSingleObject,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, TIMER_ALL_ACCESS,
};

/// Sub-millisecond Windows rolling deadline timer for jitter-free 60/90/120/144Hz capture pacing.
pub struct HighResFrameTimer {
    handle: Option<HANDLE>,
    next_deadline: Instant,
}

impl HighResFrameTimer {
    pub fn new() -> Self {
        let handle = unsafe {
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
            .ok()
        };
        Self {
            handle,
            next_deadline: Instant::now(),
        }
    }

    pub fn reset(&mut self) {
        self.next_deadline = Instant::now();
    }

    /// Advances the rolling deadline by `interval` and sleeps with ~0.5ms precision until due.
    pub fn wait_next_frame(&mut self, interval: Duration) {
        let now = Instant::now();
        self.next_deadline += interval;
        // If we fell behind by more than 2 frames, re-anchor to prevent burst catch-up stutter
        if self.next_deadline + interval * 2 < now {
            self.next_deadline = now;
            return;
        }
        if self.next_deadline <= now {
            return;
        }
        let remain = self.next_deadline - now;
        if let Some(h) = self.handle {
            // Negative relative time in 100-nanosecond ticks
            let due_100ns = -((remain.as_nanos() / 100).max(1) as i64);
            unsafe {
                if SetWaitableTimer(h, &due_100ns, 0, None, None, false).is_ok() {
                    WaitForSingleObject(h, INFINITE);
                    return;
                }
            }
        }
        std::thread::sleep(remain);
    }
}

impl Drop for HighResFrameTimer {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MediaTransport {
    DirectUdp,
    TurnUdp,
    TurnStream,
}

impl MediaTransport {
    pub(crate) fn bitrate_ceiling(self, requested: u32) -> u32 {
        match self {
            Self::TurnStream => requested.min(8_000),
            _ => requested,
        }
    }

    pub(crate) fn startup_bitrate(self, requested: u32) -> u32 {
        match self {
            Self::TurnStream => requested.min(3_500),
            Self::TurnUdp => requested.min(12_000),
            Self::DirectUdp => requested,
        }
    }

    pub(crate) fn pacer_rate(self, kbps: u32) -> f64 {
        let burst = if self == Self::TurnStream { 1.05 } else { 1.35 };
        f64::from(kbps.clamp(1500, 120_000)) * 125.0 * burst
    }

    pub(crate) fn fec_loss(self, loss_pct: f32, delay_gradient_ms: f32) -> f32 {
        match self {
            Self::TurnStream => 0.0,
            Self::TurnUdp => loss_pct.max(2.0),
            Self::DirectUdp if delay_gradient_ms >= 20.0 => loss_pct.max(1.5),
            Self::DirectUdp => loss_pct,
        }
    }

    pub(crate) fn duplicate_opus(self, weak_link: bool) -> bool {
        match self {
            Self::TurnStream => false,
            Self::TurnUdp => true,
            Self::DirectUdp => weak_link,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BandwidthUsage {
    Underusing,
    Normal,
    Overusing,
}

/// Delay-Gradient GCC adaptive bitrate controller with Trendline estimator (WebRTC / Moonlight style).
pub struct GccRateController {
    current_kbps: f32,
    last_update: Instant,
    last_stream_backoff: Option<Instant>,
    start_instant: Instant,
    accum_delay_ms: f64,
    smoothed_delay_ms: f64,
    trend_slope: f64,
    history: VecDeque<(f64, f64)>,
    pub usage_state: BandwidthUsage,
}

impl GccRateController {
    pub fn new(initial_kbps: u32) -> Self {
        let now = Instant::now();
        Self {
            current_kbps: initial_kbps as f32,
            last_update: now,
            last_stream_backoff: None,
            start_instant: now,
            accum_delay_ms: 0.0,
            smoothed_delay_ms: 0.0,
            trend_slope: 0.0,
            history: VecDeque::with_capacity(24),
            usage_state: BandwidthUsage::Normal,
        }
    }

    /// Feeds one network observation `(delay_gradient_ms, loss_pct)` into the Trendline estimator
    /// and updates the `BandwidthUsage` state machine.
    pub fn feed_observation(&mut self, loss_pct: f32, delay_gradient_ms: f32) {
        let t_ms = self.start_instant.elapsed().as_secs_f64() * 1000.0;
        let grad = (delay_gradient_ms as f64).clamp(-200.0, 400.0);
        // Leaky accumulated queue delay + responsive EMA (coef 0.4) to catch rising slopes quickly
        // without lagging into false Overusing while the queue is already draining (`grad <= 0`).
        self.accum_delay_ms = (self.accum_delay_ms * 0.8 + grad).clamp(-200.0, 600.0);
        self.smoothed_delay_ms = 0.6 * self.smoothed_delay_ms + 0.4 * self.accum_delay_ms;

        if self.history.len() >= 20 {
            self.history.pop_front();
        }
        self.history.push_back((t_ms, self.smoothed_delay_ms));

        self.trend_slope = if self.history.len() >= 4 {
            let n = self.history.len() as f64;
            let sum_x: f64 = self.history.iter().map(|p| p.0).sum();
            let sum_y: f64 = self.history.iter().map(|p| p.1).sum();
            let avg_x = sum_x / n;
            let avg_y = sum_y / n;
            let mut num = 0.0;
            let mut den = 0.0;
            for &(x, y) in &self.history {
                let dx = x - avg_x;
                num += dx * (y - avg_y);
                den += dx * dx;
            }
            if den > 1e-6 {
                num / den
            } else {
                0.0
            }
        } else {
            0.0
        };

        // Modified trend (WebRTC threshold_gain = 4.0); never keep Overusing while queue drains (`grad <= 0` and clean loss)
        let modified_trend = self.trend_slope * (self.history.len().min(20) as f64) * 4.0;
        let threshold = 12.5;
        if loss_pct > 2.5 || delay_gradient_ms > 18.0 || (modified_trend > threshold && grad > 0.0) {
            self.usage_state = BandwidthUsage::Overusing;
        } else if modified_trend < -threshold && loss_pct < 0.5 && delay_gradient_ms < 2.0 {
            self.usage_state = BandwidthUsage::Underusing;
        } else {
            self.usage_state = BandwidthUsage::Normal;
        }
    }

    /// Computes smoothed target bitrate given user ceiling, packet loss %, and one-way delay gradient (ms).
    pub fn update(&mut self, user_max_kbps: u32, loss_pct: f32, delay_gradient_ms: f32) -> u32 {
        self.feed_observation(loss_pct, delay_gradient_ms);
        let max_f = user_max_kbps.clamp(1500, 120_000) as f32;
        self.limit_to(user_max_kbps);
        let step_ms = if self.usage_state == BandwidthUsage::Overusing {
            250
        } else {
            500
        };
        if self.last_update.elapsed() < Duration::from_millis(step_ms) {
            return self.current_kbps.clamp(1500.0, max_f) as u32;
        }
        self.last_update = Instant::now();

        if loss_pct > 4.0 || self.usage_state == BandwidthUsage::Overusing {
            // Multiplicative decrease on congestion / rising trendline queue delay
            self.current_kbps = (self.current_kbps * 0.85).max(1500.0);
        } else if loss_pct > 1.5 || delay_gradient_ms > 8.0 {
            self.current_kbps = (self.current_kbps * 0.93).max(1500.0);
        } else {
            // Gentle AIMD recovery when network is clean
            self.current_kbps = (self.current_kbps * 1.06 + 250.0).min(max_f);
        }
        self.current_kbps.clamp(1500.0, max_f) as u32
    }

    pub(crate) fn on_stream_backpressure(&mut self) -> u32 {
        if self.last_stream_backoff.is_none_or(|last| last.elapsed() >= Duration::from_millis(200)) {
            let now = Instant::now();
            self.last_stream_backoff = Some(now);
            self.last_update = now;
            self.current_kbps = (self.current_kbps * 0.75).max(1_500.0);
        }
        self.current_kbps as u32
    }

    /// Applies a changed user ceiling without treating it as another network observation.
    pub fn limit_to(&mut self, user_max_kbps: u32) -> u32 {
        self.current_kbps = self.current_kbps.clamp(1500.0, user_max_kbps.clamp(1500, 120_000) as f32);
        self.current_kbps as u32
    }

    #[cfg(test)]
    fn force_step_elapsed_for_test(&mut self) {
        self.last_update = Instant::now() - Duration::from_secs(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_relay_starts_low_caps_recovery_and_disables_redundancy() {
        let stream = MediaTransport::TurnStream;
        assert_eq!(stream.startup_bitrate(15_000), 3_500);
        assert_eq!(stream.startup_bitrate(2_000), 2_000);
        assert_eq!(stream.bitrate_ceiling(15_000), 8_000);
        assert_eq!(stream.pacer_rate(8_000), 1_050_000.0);
        assert_eq!(stream.fec_loss(8.0, 50.0), 0.0);
        assert!(!stream.duplicate_opus(true));
        assert!(MediaTransport::TurnUdp.duplicate_opus(false));
        assert_eq!(MediaTransport::TurnUdp.fec_loss(0.0, 0.0), 2.0);
        assert_eq!(MediaTransport::DirectUdp.fec_loss(0.0, 0.0), 0.0);
    }

    #[test]
    fn stream_queue_pressure_cuts_bitrate_without_waiting_for_receiver_feedback() {
        let mut gcc = GccRateController::new(8_000);
        assert_eq!(gcc.on_stream_backpressure(), 6_000);
        assert_eq!(gcc.on_stream_backpressure(), 6_000);
        gcc.last_stream_backoff = Some(Instant::now() - Duration::from_millis(250));
        assert_eq!(gcc.on_stream_backpressure(), 4_500);
        assert_eq!(gcc.limit_to(8_000), 4_500);
    }

    #[test]
    fn gcc_trendline_backs_off_on_congestion_and_recovers() {
        let mut gcc = GccRateController::new(20_000);
        for _ in 0..5 {
            std::thread::sleep(Duration::from_millis(2));
            gcc.force_step_elapsed_for_test();
            let br = gcc.update(30_000, 3.5, 25.0);
            assert!(br < 20_000, "expected bitrate backoff on congestion, got {br}");
        }
        assert_eq!(gcc.usage_state, BandwidthUsage::Overusing);
        let floored = gcc.current_kbps as u32;

        // Clear network -> should transition back to Normal/Underusing and recover upward
        for i in 0..8 {
            std::thread::sleep(Duration::from_millis(2));
            gcc.force_step_elapsed_for_test();
            let br = gcc.update(30_000, 0.0, -5.0);
            if i == 7 {
                assert!(
                    br > floored,
                    "expected bitrate recovery above {floored} when clean, got {br}"
                );
            }
        }
    }

    #[test]
    fn applying_user_ceiling_without_feedback_keeps_estimator_unchanged() {
        let mut gcc = GccRateController::new(20_000);
        assert_eq!(gcc.limit_to(8_000), 8_000);
        for _ in 0..60 {
            assert_eq!(gcc.limit_to(30_000), 8_000);
        }
        assert!(gcc.history.is_empty());
        gcc.force_step_elapsed_for_test();
        assert!(gcc.update(30_000, 0.0, -5.0) > 8_000);
        assert_eq!(gcc.history.len(), 1);
        assert!(gcc.accum_delay_ms < 0.0);
    }
}

/// Compresses cursor RGBA32 pixels using raw RFC 1951 deflate (directly compatible with Apple `COMPRESSION_ZLIB`).
pub fn compress_raw_deflate(data: &[u8]) -> Vec<u8> {
    let mut enc = DeflateEncoder::new(Vec::with_capacity(data.len() / 2), Compression::fast());
    let _ = enc.write_all(data);
    enc.finish().unwrap_or_default()
}
