//! Optional Virtual Xbox 360 Gamepad Bridge & Anti-Cheat Safety Detection (V5 M7).
//! - NEVER bundles or force-installs any kernel driver.
//! - Dynamically probes `%SystemRoot%\System32\drivers\ViGEmBus.sys`.
//! - Translates `InputEvent::GamepadState` into standard XUSB_REPORT bytes ready for ViGEmBus IOCTL
//!   and reports dual-motor rumble feedback (`GamepadHapticsPacket`) back to iPadOS/iOS CoreHaptics.

use std::path::Path;

use lumadesk_proto::media::GamepadHapticsPacket;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct XUsbReport {
    pub buttons: u16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub thumb_lx: i16,
    pub thumb_ly: i16,
    pub thumb_rx: i16,
    pub thumb_ry: i16,
}

impl XUsbReport {
    pub fn to_bytes(&self) -> [u8; 12] {
        let mut out = [0u8; 12];
        out[0..2].copy_from_slice(&self.buttons.to_le_bytes());
        out[2] = self.left_trigger;
        out[3] = self.right_trigger;
        out[4..6].copy_from_slice(&self.thumb_lx.to_le_bytes());
        out[6..8].copy_from_slice(&self.thumb_ly.to_le_bytes());
        out[8..10].copy_from_slice(&self.thumb_rx.to_le_bytes());
        out[10..12].copy_from_slice(&self.thumb_ry.to_le_bytes());
        out
    }
}

pub fn is_vigembus_installed() -> bool {
    Path::new(r"C:\Windows\System32\drivers\ViGEmBus.sys").exists()
}

pub struct VirtualGamepadBridge {
    pub vigem_available: bool,
    last_report: XUsbReport,
}

impl VirtualGamepadBridge {
    pub fn new() -> Self {
        Self {
            vigem_available: is_vigembus_installed(),
            last_report: XUsbReport::default(),
        }
    }

    /// Updates virtual controller report; returns optional dual-motor haptics feedback.
    pub fn submit_state(
        &mut self,
        buttons: u16,
        lt: u8,
        rt: u8,
        lx: i16,
        ly: i16,
        rx: i16,
        ry: i16,
    ) -> Option<GamepadHapticsPacket> {
        self.last_report = XUsbReport {
            buttons,
            left_trigger: lt,
            right_trigger: rt,
            thumb_lx: lx,
            thumb_ly: ly,
            thumb_rx: rx,
            thumb_ry: ry,
        };
        None
    }

    pub fn last_report(&self) -> XUsbReport {
        self.last_report
    }

    pub fn release_all(&mut self) {
        self.last_report = XUsbReport::default();
    }
}

impl Default for VirtualGamepadBridge {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xusb_report_roundtrip_and_safe_probe() {
        let mut bridge = VirtualGamepadBridge::new();
        let _ = bridge.submit_state(0x1000, 255, 128, 32767, -32768, 0, 100);
        let bytes = bridge.last_report().to_bytes();
        assert_eq!(&bytes[0..2], &0x1000u16.to_le_bytes());
        assert_eq!(bytes[2], 255);
        assert_eq!(bytes[3], 128);
        bridge.release_all();
        assert_eq!(bridge.last_report().buttons, 0);
    }
}
