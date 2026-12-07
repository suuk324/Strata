use std::io;

use anyhow::{ensure, Context, Result};

use super::session::{CloseOutcome, ConnectionIdentity, Credential, StreamClient, StreamEvent};
use super::wan::{connect_using_relay, connect_with_fallback, resolve_address};
use crate::media::InputEvent;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Interruption {
    Link,
    Startup,
}

struct RememberedRoute {
    address: String,
    client_id: String,
    client_name: String,
    platform: String,
    fingerprint: String,
    key: [u8; 32],
    token: String,
    relay_code: Option<String>,
}

/// Owns one connection attempt and at most one automatically recovered session.
/// The caller clears its view and input queue before explicitly advancing recovery.
pub struct RecoverableStream {
    stream: Option<StreamClient>,
    remembered: Option<RememberedRoute>,
    interrupted: Option<Interruption>,
    profile: (u32, u32, u32),
    pcm_audio: bool,
}

impl RecoverableStream {
    pub fn new(
        stream: StreamClient,
        address: &str,
        identity: ConnectionIdentity<'_>,
        saved_token: Option<&str>,
        relay_code: Option<&str>,
        profile: (u32, u32, u32),
    ) -> Self {
        let remembered = stream
            .pairing_token()
            .or(saved_token)
            .map(|token| RememberedRoute {
                address: address.to_owned(),
                client_id: identity.client_id.to_owned(),
                client_name: identity.client_name.to_owned(),
                platform: identity.platform.to_owned(),
                fingerprint: identity.host_fingerprint.to_owned(),
                key: stream.host_identity(),
                token: token.to_owned(),
                relay_code: relay_code.map(str::to_owned),
            });
        let pcm_audio = stream.pcm_audio_requested();
        Self {
            stream: Some(stream),
            remembered,
            interrupted: None,
            profile,
            pcm_audio,
        }
    }

    pub fn poll(&mut self) -> Result<Vec<StreamEvent>> {
        if let Some(interruption) = self.interrupted {
            return Ok(vec![restart_event(interruption)]);
        }
        let result = self.stream_mut()?.poll();
        let interruption = match &result {
            Ok(events) => events.iter().find_map(|event| match event {
                StreamEvent::LinkLost => Some(Interruption::Link),
                StreamEvent::FirstFrameTimeout => Some(Interruption::Startup),
                _ => None,
            }),
            Err(error) if error.downcast_ref::<io::Error>().is_some() => Some(Interruption::Link),
            _ => None,
        };
        if let Some(interruption) = interruption.filter(|_| self.remembered.is_some()) {
            self.interrupted = Some(interruption);
            return Ok(vec![restart_event(interruption)]);
        }
        result
    }

    pub fn recover(
        &mut self,
        stopped: impl Fn() -> bool,
        notice: impl FnMut(&str),
    ) -> Result<bool> {
        ensure!(!stopped(), "连接已取消");
        let cause = self.interrupted.take().context("当前没有待恢复的连接")?;
        let route = self.remembered.take().context("自动重连次数已用完")?;
        let old = self.stream.take().context("当前没有远控会话")?;
        let prefer_relay = cause == Interruption::Startup && !old.using_relay();
        if cause == Interruption::Startup {
            let _ = old.close();
        } else {
            drop(old);
        }
        ensure!(!stopped(), "连接已取消");
        let identity = ConnectionIdentity {
            client_id: &route.client_id,
            client_name: &route.client_name,
            platform: &route.platform,
            host_fingerprint: &route.fingerprint,
            pinned_host_identity: Some(route.key),
        };
        let credential = Credential::Token(&route.token);
        let mut stream = match route.relay_code.as_deref().filter(|_| prefer_relay) {
            Some(code) => connect_using_relay(identity, credential, code, stopped, notice)?,
            None => connect_with_fallback(
                resolve_address(&route.address),
                identity,
                credential,
                route.relay_code.as_deref(),
                stopped,
                notice,
            )?,
        };
        let (width, height, fps) = self.profile;
        stream.start_with_audio(width, height, fps, self.pcm_audio)?;
        let allows_input = stream.allow_input();
        self.stream = Some(stream);
        Ok(allows_input)
    }

    pub fn send_input(&mut self, events: &[InputEvent]) -> Result<()> {
        self.input_call(|stream| stream.send_input(events))
    }

    pub fn move_pointer(&mut self, x: u16, y: u16) -> Result<()> {
        self.input_call(|stream| stream.move_pointer(x, y))
    }

    pub fn change_display(&mut self, index: u32) -> Result<()> {
        self.input_call(|stream| stream.change_display(index))
    }

    pub fn send_clipboard(&mut self, text: String) -> Result<()> {
        self.input_call(move |stream| stream.send_clipboard(text))
    }

    pub fn change_quality(&mut self, width: u32, height: u32, fps: u32) -> Result<()> {
        self.input_call(|stream| stream.change_quality(width, height, fps))?;
        self.profile = (width, height, fps);
        Ok(())
    }

    pub fn change_privacy(&mut self, enabled: bool) -> Result<()> {
        self.input_call(|stream| stream.change_privacy(enabled))
    }

    pub fn request_capture_windows(&mut self) -> Result<()> {
        self.input_call(StreamClient::request_capture_windows)
    }

    pub fn select_capture_window(&mut self, hwnd: Option<u64>) -> Result<()> {
        self.input_call(|stream| stream.select_capture_window(hwnd))
    }

    fn input_call(
        &mut self,
        operation: impl FnOnce(&mut StreamClient) -> Result<()>,
    ) -> Result<()> {
        if self.interrupted.is_some() {
            return Ok(());
        }
        match operation(self.stream_mut()?) {
            Err(error)
                if error.downcast_ref::<io::Error>().is_some() && self.remembered.is_some() =>
            {
                self.interrupted = Some(Interruption::Link);
                Ok(())
            }
            result => result,
        }
    }

    pub fn request_decoder_reset(&mut self) {
        if let Some(stream) = &mut self.stream {
            stream.request_decoder_reset();
        }
    }

    pub fn close(self) -> Result<CloseOutcome> {
        self.stream
            .map_or(Ok(CloseOutcome::Unconfirmed), StreamClient::close)
    }

    fn stream_mut(&mut self) -> Result<&mut StreamClient> {
        self.stream.as_mut().context("当前没有远控会话")
    }
}

fn restart_event(cause: Interruption) -> StreamEvent {
    StreamEvent::Recovering(match cause {
        Interruption::Link => "与电脑失联，正在重新连接",
        Interruption::Startup => "等待首帧超时，正在重新连接",
    })
}

#[cfg(test)]
mod tests;
