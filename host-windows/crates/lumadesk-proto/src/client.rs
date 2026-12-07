//! Platform-independent client handshake and authenticated UDP transport.

use std::collections::HashMap;
use std::time::Instant;

use anyhow::{anyhow, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::Serialize;

use crate::arq::{ArqPacket, ArqStreamEngine, STREAM_CONTROL};
use crate::control::{
    decode_control_payload, encode_control_payload, ClientHello, ControlMsgType, ServerHello,
};
use crate::crypto::{
    pubkey_fingerprint, random_bytes, verify_handshake_signature, EphemeralKeyPair, ReplayWindow,
    SessionCipher, DIRECTION_C2S, DIRECTION_S2C,
};
use crate::media::{
    build_plain_udp_packet, encode_input_batch, open_udp_packet, seal_udp_packet, InputEvent,
    UdpChannel, UdpEnvelopeHeader, UDP_HEADER_LEN,
};
use crate::{MAX_UDP_DATAGRAM, MIN_SUPPORTED_VERSION, PROTOCOL_VERSION};

pub mod session;
pub mod turn_relay;
#[doc(hidden)]
pub mod turn_socket;
#[cfg(feature = "controller-wan")]
pub mod wan;
#[cfg(feature = "controller-wan")]
pub mod recovery;
pub mod video;

pub struct ClientHandshake {
    ephemeral: EphemeralKeyPair,
    nonce_id: u32,
    datagram: Vec<u8>,
}

impl ClientHandshake {
    pub fn new(client_id: String, client_name: String, platform: String) -> Result<Self> {
        let ephemeral = EphemeralKeyPair::generate();
        let hello = ClientHello {
            protocol_version: PROTOCOL_VERSION,
            min_supported_version: MIN_SUPPORTED_VERSION,
            client_id,
            client_name,
            platform,
            ephemeral_pubkey_b64: STANDARD.encode(ephemeral.public),
            nonce_id: u32::from_le_bytes(random_bytes()),
            supports_host_state_sync: true,
        };
        let payload = encode_control_payload(ControlMsgType::ClientHello, &hello)?;
        let datagram = build_plain_udp_packet(0, UdpChannel::HandshakePlain, 1, &payload);
        ensure!(datagram.len() <= MAX_UDP_DATAGRAM, "连接信息过长");
        Ok(Self {
            ephemeral,
            nonce_id: hello.nonce_id,
            datagram,
        })
    }

    /// Retransmissions use the same datagram so the host can replay its response.
    pub fn datagram(&self) -> &[u8] {
        &self.datagram
    }

    /// Verify an offer before showing its fingerprint or sending any credentials.
    pub fn accept(&self, datagram: &[u8]) -> Result<ClientTransport> {
        let header = UdpEnvelopeHeader::from_bytes(datagram)?;
        ensure!(
            header.channel == UdpChannel::HandshakePlain,
            "电脑端握手类型无效"
        );
        ensure!(
            header.seq == u64::from(self.nonce_id),
            "电脑端握手响应与当前请求不符"
        );
        let (kind, payload) = decode_control_payload(&datagram[UDP_HEADER_LEN..])?;
        ensure!(kind == ControlMsgType::ServerHello, "电脑端握手响应无效");
        let hello: ServerHello =
            serde_json::from_slice(payload).context("无法读取电脑端握手信息")?;
        ensure!(
            hello.compatible
                && hello.protocol_version >= MIN_SUPPORTED_VERSION
                && hello.min_supported_version <= PROTOCOL_VERSION,
            "电脑端协议版本不兼容"
        );
        ensure!(
            hello.session_id != 0 && header.session_id == hello.session_id,
            "电脑端会话编号无效"
        );

        let peer_ephemeral = decode_fixed::<32>(&hello.ephemeral_pubkey_b64)?;
        let identity = decode_fixed::<32>(&hello.identity_pubkey_b64)?;
        let signature = decode_fixed::<64>(&hello.handshake_sig_b64)?;
        let salt = decode_fixed::<16>(&hello.salt_b64)?;
        verify_handshake_signature(
            &identity,
            &self.ephemeral.public,
            &peer_ephemeral,
            &salt,
            &signature,
        )
        .context("电脑端身份签名无效")?;
        let key = self.ephemeral.derive_session_key(&peer_ephemeral, &salt)?;
        Ok(ClientTransport {
            hello,
            identity,
            cipher: SessionCipher::new(&key),
            control: ArqStreamEngine::new(STREAM_CONTROL),
            outgoing: HashMap::new(),
            incoming: HashMap::new(),
        })
    }
}

fn decode_fixed<const N: usize>(encoded: &str) -> Result<[u8; N]> {
    STANDARD
        .decode(encoded)?
        .try_into()
        .map_err(|_| anyhow!("电脑端握手字段长度无效"))
}

pub struct ClientTransport {
    hello: ServerHello,
    identity: [u8; 32],
    cipher: SessionCipher,
    control: ArqStreamEngine,
    outgoing: HashMap<u8, u64>,
    incoming: HashMap<u8, ReplayWindow>,
}

pub enum ClientPacket {
    Control(Vec<(ControlMsgType, Vec<u8>)>),
    Channel(UdpChannel, Vec<u8>),
}

impl ClientTransport {
    pub fn host(&self) -> &ServerHello {
        &self.hello
    }

    pub fn fingerprint(&self) -> String {
        pubkey_fingerprint(&self.identity)
    }

    pub fn host_identity(&self) -> [u8; 32] {
        self.identity
    }

    pub fn verify_fingerprint(&self, expected: &str) -> Result<()> {
        ensure!(
            self.fingerprint().eq_ignore_ascii_case(expected.trim()),
            "验证的设备指纹与当前电脑不符，请在被控端核对"
        );
        Ok(())
    }

    pub fn queue_control(&mut self, kind: ControlMsgType, body: &impl Serialize) -> Result<()> {
        self.queue_raw_control(encode_control_payload(kind, body)?)
    }

    fn queue_raw_control(&mut self, message: Vec<u8>) -> Result<()> {
        ensure!(self.control_pending() < 64, "远控控制消息队列已满");
        self.control.queue_message(&message);
        Ok(())
    }

    /// Preserve ordering between changes in key/button state and their coordinates.
    pub fn queue_input(&mut self, events: &[InputEvent]) -> Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        ensure!(events.len() <= 64, "输入事件批次过长");
        let mut payload = vec![ControlMsgType::ReliableInput as u8];
        payload.extend(encode_input_batch(events));
        self.queue_raw_control(payload)
    }

    pub fn control_pending(&self) -> usize {
        self.control.pending_count() + self.control.in_flight_count()
    }

    pub fn poll_control(&mut self, now: Instant) -> Result<Vec<Vec<u8>>> {
        self.control
            .poll_transmit(now)
            .into_iter()
            .map(|packet| self.seal(UdpChannel::ReliableControl, &packet.encode()))
            .collect()
    }

    pub fn seal(&mut self, channel: UdpChannel, payload: &[u8]) -> Result<Vec<u8>> {
        let sequence = self.outgoing.entry(channel as u8).or_insert(1);
        let current = *sequence;
        *sequence = sequence
            .checked_add(1)
            .ok_or_else(|| anyhow!("会话序号已用尽"))?;
        let datagram = seal_udp_packet(
            &self.cipher,
            DIRECTION_C2S,
            self.hello.session_id,
            channel,
            current,
            payload,
        )?;
        ensure!(datagram.len() <= MAX_UDP_DATAGRAM, "远控数据包过长");
        Ok(datagram)
    }

    pub fn receive(&mut self, datagram: &[u8]) -> Result<Option<ClientPacket>> {
        if datagram.len() > MAX_UDP_DATAGRAM {
            return Ok(None);
        }
        let Ok((header, payload)) = open_udp_packet(&self.cipher, DIRECTION_S2C, datagram) else {
            return Ok(None);
        };
        if header.session_id != self.hello.session_id
            || !self
                .incoming
                .entry(header.channel as u8)
                .or_default()
                .check_and_accept(header.seq)
        {
            return Ok(None);
        }
        if header.channel != UdpChannel::ReliableControl {
            return Ok(Some(ClientPacket::Channel(header.channel, payload)));
        }
        let packet = ArqPacket::decode(&payload)?;
        if packet.stream_id != STREAM_CONTROL {
            return Ok(None);
        }
        let mut messages = Vec::new();
        for raw in self.control.on_receive(packet) {
            if let Ok((kind, body)) = decode_control_payload(&raw) {
                messages.push((kind, body.to_vec()));
            }
        }
        Ok(Some(ClientPacket::Control(messages)))
    }
}
