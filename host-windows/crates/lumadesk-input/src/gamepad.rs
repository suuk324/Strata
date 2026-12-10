//! Optional Xbox 360 target for an installed ViGEmBus, owned by the paired input session.

use std::pin::Pin;

use lumadesk_proto::media::GamepadHapticsPacket;
use vigem_client::{Client, Error, TargetId, XButtons, XGamepad, XRequestNotification, XTarget};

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

impl From<XUsbReport> for XGamepad {
    fn from(report: XUsbReport) -> Self {
        Self {
            buttons: XButtons {
                raw: report.buttons,
            },
            left_trigger: report.left_trigger,
            right_trigger: report.right_trigger,
            thumb_lx: report.thumb_lx,
            thumb_ly: report.thumb_ly,
            thumb_rx: report.thumb_rx,
            thumb_ry: report.thumb_ry,
        }
    }
}

pub struct VirtualGamepadBridge {
    notification: Option<Pin<Box<XRequestNotification>>>,
    target: XTarget,
    last_report: XUsbReport,
    last_rumble: (u8, u8),
}

impl VirtualGamepadBridge {
    pub fn connect() -> Result<Self, Error> {
        let mut target = XTarget::new(Client::connect()?, TargetId::XBOX360_WIRED);
        target.plugin()?;
        target.wait_ready()?;
        let notification = target.request_notification().ok().map(|notification| {
            let mut notification = Box::pin(notification);
            notification.as_mut().request();
            notification
        });
        Ok(Self {
            notification,
            target,
            last_report: XUsbReport::default(),
            last_rumble: (0, 0),
        })
    }

    pub fn submit_state(&mut self, report: XUsbReport) -> Result<(), Error> {
        if self.last_report != report {
            self.target.update(&report.into())?;
            self.last_report = report;
        }
        Ok(())
    }

    pub fn is_rumbling(&self) -> bool {
        self.last_rumble != (0, 0)
    }

    pub fn poll_haptics(&mut self) -> Option<GamepadHapticsPacket> {
        let notification = self.notification.as_mut()?;
        let result = notification.as_mut().poll(false);
        match result {
            Ok(Some(data)) => {
                notification.as_mut().request();
                let motors = (data.large_motor, data.small_motor);
                if self.last_rumble == motors {
                    return None;
                }
                self.last_rumble = motors;
                Some(GamepadHapticsPacket {
                    left_motor: motors.0,
                    right_motor: motors.1,
                })
            }
            Ok(None) => None,
            Err(err) => {
                tracing::warn!("ViGEm rumble polling stopped: {err:?}");
                self.notification = None;
                self.last_rumble = (0, 0);
                Some(GamepadHapticsPacket {
                    left_motor: 0,
                    right_motor: 0,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xusb_report_preserves_buttons_axes_and_triggers() {
        let report = XUsbReport {
            buttons: 0x1000,
            left_trigger: 255,
            right_trigger: 128,
            thumb_lx: 32767,
            thumb_ly: -32768,
            thumb_rx: 0,
            thumb_ry: 100,
        };
        let bytes = report.to_bytes();
        assert_eq!(&bytes[0..2], &0x1000u16.to_le_bytes());
        assert_eq!(bytes[2], 255);
        assert_eq!(bytes[3], 128);
        let xinput = XGamepad::from(report);
        assert_eq!(xinput.buttons.raw, 0x1000);
        assert_eq!(
            (
                xinput.thumb_lx,
                xinput.thumb_ly,
                xinput.thumb_rx,
                xinput.thumb_ry
            ),
            (32767, -32768, 0, 100)
        );
        assert_eq!(XGamepad::from(XUsbReport::default()), XGamepad::default());
    }

    #[test]
    #[ignore = "requires an installed and running ViGEmBus; opens a client handle only"]
    fn opens_existing_vigem_bus_without_attaching_target() {
        let _client = Client::connect().expect("connect to existing ViGEmBus");
    }
}
