//! High-resolution rolling frame pacer (`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`),
//! Delay-Gradient GCC adaptive bitrate controller, and RFC 1951 raw-deflate cursor helper.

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

/// Delay-Gradient GCC adaptive bitrate controller (V5 Section 4.2).
pub struct GccRateController {
    current_kbps: f32,
    last_update: Instant,
}

impl GccRateController {
    pub fn new(initial_kbps: u32) -> Self {
        Self {
            current_kbps: initial_kbps as f32,
            last_update: Instant::now(),
        }
    }

    /// Computes smoothed target bitrate given user ceiling, packet loss %, and one-way delay gradient (ms).
    pub fn update(&mut self, user_max_kbps: u32, loss_pct: f32, delay_gradient_ms: f32) -> u32 {
        let max_f = user_max_kbps.clamp(1500, 120_000) as f32;
        if self.last_update.elapsed() < Duration::from_millis(500) {
            return (self.current_kbps.min(max_f)) as u32;
        }
        self.last_update = Instant::now();

        if loss_pct > 4.0 || delay_gradient_ms > 18.0 {
            // Multiplicative decrease on congestion / rising queue delay
            self.current_kbps = (self.current_kbps * 0.80).max(1500.0);
        } else if loss_pct > 1.5 || delay_gradient_ms > 8.0 {
            self.current_kbps = (self.current_kbps * 0.92).max(1500.0);
        } else {
            // Gentle additive/multiplicative recovery when network is clean
            self.current_kbps = (self.current_kbps * 1.06 + 250.0).min(max_f);
        }
        self.current_kbps.clamp(1500.0, max_f) as u32
    }
}

/// Compresses cursor RGBA32 pixels using raw RFC 1951 deflate (directly compatible with Apple `COMPRESSION_ZLIB`).
pub fn compress_raw_deflate(data: &[u8]) -> Vec<u8> {
    let mut enc = DeflateEncoder::new(Vec::with_capacity(data.len() / 2), Compression::fast());
    let _ = enc.write_all(data);
    enc.finish().unwrap_or_default()
}
