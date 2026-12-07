use std::collections::VecDeque;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use base64::Engine as _;
use lumadesk_proto::arq::{ArqPacket, ArqStreamEngine, STREAM_CONTROL, STREAM_FILE, STREAM_TERMINAL};
use lumadesk_proto::control::{
    decode_control_payload, encode_control_payload, ClientHello, ControlMsgType, ServerHello,
};
use lumadesk_proto::crypto::{
    verify_handshake_signature, EphemeralKeyPair, ReplayWindow, SessionCipher, DIRECTION_C2S,
    DIRECTION_S2C,
};
use lumadesk_proto::media::{
    build_plain_udp_packet, open_udp_packet, seal_udp_packet, UdpChannel, UdpEnvelopeHeader,
    UDP_HEADER_LEN,
};
use lumadesk_proto::{MIN_SUPPORTED_VERSION, PROTOCOL_VERSION};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

pub type ObservedMedia = (Instant, UdpChannel, Vec<u8>);

#[allow(dead_code)]
pub struct TestUdpClient {
    pub udp: UdpSocket,
    host_addr: SocketAddr,
    pub session_id: u32,
    pub cipher: SessionCipher,
    rx_buffer: Vec<u8>,
    arq: ArqStreamEngine,
    arq_file: ArqStreamEngine,
    arq_terminal: ArqStreamEngine,
    received: VecDeque<(u8, ControlMsgType, Vec<u8>)>,
    c2s_ctrl_seq: u64,
    pub c2s_ping_seq: u64,
    s2c_ctrl_replay: ReplayWindow,
    media_observer: Option<mpsc::UnboundedSender<ObservedMedia>>,
}

impl TestUdpClient {
    pub async fn handshake(host_addr: SocketAddr, client_id: &str) -> (Self, ServerHello) {
        Self::handshake_with_host_state(host_addr, client_id, false).await
    }

    pub async fn handshake_with_host_state(
        host_addr: SocketAddr,
        client_id: &str,
        supports_host_state_sync: bool,
    ) -> (Self, ServerHello) {
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let client_kp = EphemeralKeyPair::generate();
        let hello = ClientHello {
            protocol_version: PROTOCOL_VERSION,
            min_supported_version: MIN_SUPPORTED_VERSION,
            client_id: client_id.to_string(),
            client_name: "Test iPad Pro".to_string(),
            platform: "ipad".to_string(),
            ephemeral_pubkey_b64: base64::engine::general_purpose::STANDARD
                .encode(client_kp.public),
            nonce_id: 1,
            supports_host_state_sync,
        };
        let hello_bytes = encode_control_payload(ControlMsgType::ClientHello, &hello).unwrap();
        let pkt = build_plain_udp_packet(0, UdpChannel::HandshakePlain, 1, &hello_bytes);
        udp.send_to(&pkt, host_addr).await.unwrap();

        let mut buf = vec![0u8; 65536];
        let (n, _) = tokio::time::timeout(Duration::from_secs(2), udp.recv_from(&mut buf))
            .await
            .expect("ServerHello timeout")
            .unwrap();
        let hdr = UdpEnvelopeHeader::from_bytes(&buf[..n]).unwrap();
        assert_eq!(hdr.channel, UdpChannel::HandshakePlain);
        let (mt, body) = decode_control_payload(&buf[UDP_HEADER_LEN..n]).unwrap();
        assert_eq!(mt, ControlMsgType::ServerHello);
        let sh: ServerHello = serde_json::from_slice(body).unwrap();
        assert!(sh.compatible, "Expected compatible ServerHello");

        let server_pub: [u8; 32] = base64::engine::general_purpose::STANDARD
            .decode(&sh.ephemeral_pubkey_b64)
            .unwrap()
            .try_into()
            .unwrap();
        let salt = base64::engine::general_purpose::STANDARD
            .decode(&sh.salt_b64)
            .unwrap();
        let host_id_pub: [u8; 32] = base64::engine::general_purpose::STANDARD
            .decode(&sh.identity_pubkey_b64)
            .unwrap()
            .try_into()
            .unwrap();
        let sig: [u8; 64] = base64::engine::general_purpose::STANDARD
            .decode(&sh.handshake_sig_b64)
            .unwrap()
            .try_into()
            .unwrap();

        // Mandatory V5 Ed25519 handshake signature verification!
        verify_handshake_signature(&host_id_pub, &client_kp.public, &server_pub, &salt, &sig)
            .expect("Ed25519 ServerHello signature MUST verify");

        let key = client_kp.derive_session_key(&server_pub, &salt).unwrap();
        let client = Self {
            udp,
            host_addr,
            session_id: sh.session_id,
            cipher: SessionCipher::new(&key),
            rx_buffer: buf,
            arq: ArqStreamEngine::new(STREAM_CONTROL),
            arq_file: ArqStreamEngine::new(STREAM_FILE),
            arq_terminal: ArqStreamEngine::new(STREAM_TERMINAL),
            received: VecDeque::new(),
            c2s_ctrl_seq: 1,
            c2s_ping_seq: 1,
            s2c_ctrl_replay: ReplayWindow::new(),
            media_observer: None,
        };
        (client, sh)
    }

    #[allow(dead_code)]
    pub fn switch_route(&mut self, udp: UdpSocket, host_addr: SocketAddr) {
        self.udp = udp;
        self.host_addr = host_addr;
    }

    pub async fn send_control<T: serde::Serialize>(&mut self, msg_type: ControlMsgType, body: &T) {
        let payload = encode_control_payload(msg_type, body).unwrap();
        self.arq.queue_message(&payload);
        self.flush_arq().await;
    }

    #[allow(dead_code)]
    pub async fn send_file<T: serde::Serialize>(&mut self, msg_type: ControlMsgType, body: &T) {
        let payload = encode_control_payload(msg_type, body).unwrap();
        self.arq_file.queue_message(&payload);
        self.flush_arq().await;
    }

    async fn flush_arq(&mut self) {
        let now = Instant::now();
        for pkt in self
            .arq
            .poll_transmit(now)
            .into_iter()
            .chain(self.arq_file.poll_transmit(now))
            .chain(self.arq_terminal.poll_transmit(now))
        {
            let seq = self.c2s_ctrl_seq;
            self.c2s_ctrl_seq += 1;
            let sealed = seal_udp_packet(
                &self.cipher,
                DIRECTION_C2S,
                self.session_id,
                UdpChannel::ReliableControl,
                seq,
                &pkt.encode(),
            )
            .unwrap();
            self.udp.send_to(&sealed, self.host_addr).await.unwrap();
        }
    }

    pub async fn recv_control(&mut self) -> (ControlMsgType, Vec<u8>) {
        self.recv_stream(STREAM_CONTROL).await
    }

    #[allow(dead_code)]
    pub async fn send_terminal<T: serde::Serialize>(&mut self, msg_type: ControlMsgType, body: &T) {
        let payload = encode_control_payload(msg_type, body).unwrap();
        self.arq_terminal.queue_message(&payload);
        self.flush_arq().await;
    }

    #[allow(dead_code)]
    pub async fn recv_terminal(&mut self) -> (ControlMsgType, Vec<u8>) {
        self.recv_stream(STREAM_TERMINAL).await
    }

    #[allow(dead_code)]
    pub fn observe_media(&mut self) -> mpsc::UnboundedReceiver<ObservedMedia> {
        let (observer, receiver) = mpsc::unbounded_channel();
        self.media_observer = Some(observer);
        receiver
    }

    #[allow(dead_code)]
    pub async fn recv_file(&mut self) -> (ControlMsgType, Vec<u8>) {
        self.recv_stream(STREAM_FILE).await
    }

    #[allow(dead_code)]
    pub async fn wait_for_file_ack(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.arq_file.pending_count() != 0 && Instant::now() < deadline {
            self.service_arq().await;
        }
        assert_eq!(self.arq_file.pending_count(), 0, "file ARQ acknowledgements timed out");
    }

    async fn recv_stream(&mut self, stream: u8) -> (ControlMsgType, Vec<u8>) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(index) = self
                .received
                .iter()
                .position(|(received, _, _)| *received == stream)
            {
                let (_, kind, body) = self.received.remove(index).unwrap();
                return (kind, body);
            }
            self.service_arq().await;
        }
        panic!("Timed out waiting for ReliableControl message");
    }

    async fn service_arq(&mut self) {
        self.flush_arq().await;
        let Ok(Ok((n, _))) =
            tokio::time::timeout(Duration::from_millis(200), self.udp.recv_from(&mut self.rx_buffer)).await
        else {
            return;
        };
        let Ok((hdr, pt)) = open_udp_packet(&self.cipher, DIRECTION_S2C, &self.rx_buffer[..n]) else {
            return;
        };
        if hdr.session_id != self.session_id {
            return;
        }
        if hdr.channel != UdpChannel::ReliableControl {
            if let Some(observer) = &self.media_observer {
                if matches!(hdr.channel, UdpChannel::Video | UdpChannel::Audio) {
                    let _ = observer.send((Instant::now(), hdr.channel, pt));
                }
            }
            return;
        }
        assert!(self.s2c_ctrl_replay.check_and_accept(hdr.seq));
        let arq = ArqPacket::decode(&pt).unwrap();
        let stream = arq.stream_id;
        let messages = match stream {
            STREAM_CONTROL => self.arq.on_receive(arq),
            STREAM_FILE => self.arq_file.on_receive(arq),
            STREAM_TERMINAL => self.arq_terminal.on_receive(arq),
            _ => return,
        };
        self.flush_arq().await;
        for message in messages {
            let (kind, body) = decode_control_payload(&message).unwrap();
            self.received.push_back((stream, kind, body.to_vec()));
        }
    }
}
