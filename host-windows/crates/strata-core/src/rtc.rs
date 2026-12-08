use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
pub use str0m::bwe::BweKind;
use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
pub use str0m::channel::ChannelId;
use str0m::channel::{ChannelConfig, Reliability};
pub use str0m::format::Codec;
pub use str0m::media::{Direction, KeyframeRequestKind, MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
pub use str0m::{Candidate, CandidateKind, Event, Output};
use str0m::{Input, Rtc};

pub const INPUT: &str = "strata-input";
pub const CONTROL: &str = "strata-control";

pub struct Peer {
    rtc: Rtc,
    pending: Option<SdpPendingOffer>,
    local: HashMap<SocketAddr, CandidateKind>,
    remote: HashMap<SocketAddr, CandidateKind>,
}

#[derive(Debug, Clone, Copy)]
pub struct Route {
    pub local: CandidateKind,
    pub remote: CandidateKind,
    pub rtt: Option<Duration>,
}

impl Peer {
    pub fn new(now: Instant, hevc: bool) -> Self {
        let rtc = Rtc::builder()
            .set_crypto_provider(strata_webrtc_crypto::default_provider().into())
            .clear_codecs()
            .enable_h264(true)
            .enable_h265(hevc)
            .enable_opus(true, false)
            // Use NullPacer (0ms pacing delay) for ultra-low-latency 120Hz desktop/game streaming.
            .enable_bwe(None)
            .set_stats_interval(Some(Duration::from_secs(1)))
            .build(now);
        Self {
            rtc,
            pending: None,
            local: HashMap::new(),
            remote: HashMap::new(),
        }
    }

    pub fn offer(&mut self, direction: Direction) -> Result<String> {
        let mut sdp = self.rtc.sdp_api();
        sdp.add_media(MediaKind::Video, direction, None, None, None);
        sdp.add_media(MediaKind::Audio, direction, None, None, None);
        sdp.add_channel_with_config(ChannelConfig {
            label: INPUT.into(),
            ordered: false,
            reliability: Reliability::MaxRetransmits { retransmits: 0 },
            ..ChannelConfig::default()
        });
        sdp.add_channel(CONTROL.into());
        let (offer, pending) = sdp.apply().ok_or_else(|| anyhow!("no SDP changes"))?;
        self.pending = Some(pending);
        Ok(offer.to_sdp_string())
    }

    pub fn answer(&mut self, offer: &str) -> Result<String> {
        self.remember_sdp_candidates(offer);
        let offer = SdpOffer::from_sdp_string(offer)?;
        Ok(self.rtc.sdp_api().accept_offer(offer)?.to_sdp_string())
    }

    pub fn accept_answer(&mut self, answer: &str) -> Result<()> {
        self.remember_sdp_candidates(answer);
        let answer = SdpAnswer::from_sdp_string(answer)?;
        let pending = self
            .pending
            .take()
            .ok_or_else(|| anyhow!("no pending offer"))?;
        Ok(self.rtc.sdp_api().accept_answer(pending, answer)?)
    }

    pub fn restart(&mut self) -> Result<String> {
        self.restart_with_candidates(true)
    }

    pub fn restart_with_candidates(&mut self, keep_local_candidates: bool) -> Result<String> {
        let mut sdp = self.rtc.sdp_api();
        sdp.ice_restart(keep_local_candidates);
        let (offer, pending) = sdp
            .apply()
            .ok_or_else(|| anyhow!("no ICE restart changes"))?;
        self.pending = Some(pending);
        Ok(offer.to_sdp_string())
    }

    fn remember_sdp_candidates(&mut self, sdp: &str) {
        for line in sdp
            .lines()
            .filter_map(|line| line.strip_prefix("a=candidate:"))
        {
            if let Ok(candidate) = Candidate::from_sdp_string(&format!("candidate:{line}")) {
                self.remote.insert(candidate.addr(), candidate.kind());
            }
        }
    }

    pub fn request_keyframe(&mut self, mid: Mid, kind: KeyframeRequestKind) -> Result<()> {
        let mut writer = self
            .rtc
            .writer(mid)
            .ok_or_else(|| anyhow!("media track not open"))?;
        Ok(writer.request_keyframe(None, kind)?)
    }

    pub fn add_local(&mut self, candidate: Candidate) -> bool {
        let addr = candidate.addr();
        let kind = candidate.kind();
        if self.rtc.add_local_candidate(candidate).is_none() {
            return false;
        }
        self.local.insert(addr, kind);
        true
    }

    pub fn add_remote(&mut self, candidate: Candidate) {
        self.remote.insert(candidate.addr(), candidate.kind());
        self.rtc.add_remote_candidate(candidate);
    }

    pub fn receive(
        &mut self,
        now: Instant,
        source: SocketAddr,
        destination: SocketAddr,
        packet: &[u8],
    ) -> Result<bool> {
        let input = Input::Receive(
            now,
            Receive::new(Protocol::Udp, source, destination, packet)?,
        );
        if !self.rtc.accepts(&input) {
            return Ok(false);
        }
        self.rtc.handle_input(input)?;
        Ok(true)
    }

    pub fn timeout(&mut self, now: Instant) -> Result<()> {
        Ok(self.rtc.handle_input(Input::Timeout(now))?)
    }

    pub fn poll(&mut self) -> Result<Output> {
        Ok(self.rtc.poll_output()?)
    }

    pub fn write_channel(&mut self, id: ChannelId, binary: bool, data: &[u8]) -> Result<bool> {
        let mut channel = self
            .rtc
            .channel(id)
            .ok_or_else(|| anyhow!("channel not open"))?;
        Ok(channel.write(binary, data)?)
    }

    pub fn supports_codec(&mut self, mid: Mid, codec: Codec) -> bool {
        self.rtc.writer(mid).is_some_and(|writer| {
            writer
                .payload_params()
                .any(|params| params.spec().codec == codec)
        })
    }

    pub fn write_media(
        &mut self,
        mid: Mid,
        codec: Codec,
        now: Instant,
        timestamp: MediaTime,
        frame: Vec<u8>,
    ) -> Result<()> {
        let writer = self
            .rtc
            .writer(mid)
            .ok_or_else(|| anyhow!("media track not open"))?;
        let pt = writer
            .payload_params()
            .find(|params| params.spec().codec == codec)
            .map(|params| params.pt())
            .ok_or_else(|| anyhow!("codec not negotiated: {codec:?}"))?;
        Ok(writer.write(pt, now, timestamp, frame)?)
    }

    pub fn route(&self, event: &Event) -> Option<Route> {
        let Event::PeerStats(stats) = event else {
            return None;
        };
        let pair = stats.selected_candidate_pair.as_ref()?;
        Some(Route {
            local: self
                .local
                .get(&pair.local.addr)
                .copied()
                .unwrap_or(CandidateKind::PeerReflexive),
            remote: self
                .remote
                .get(&pair.remote.addr)
                .copied()
                .unwrap_or(CandidateKind::PeerReflexive),
            rtt: pair.current_round_trip_time,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::net::UdpSocket;

    struct Endpoint {
        peer: Peer,
        socket: UdpSocket,
        events: VecDeque<Event>,
        nat_mapping: Option<UdpSocket>,
    }

    impl Endpoint {
        fn new(now: Instant) -> Self {
            let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
            socket.set_nonblocking(true).unwrap();
            Self {
                peer: Peer::new(now, false),
                socket,
                events: VecDeque::new(),
                nat_mapping: None,
            }
        }

        fn candidate(&self) -> Candidate {
            Candidate::host(self.socket.local_addr().unwrap(), "udp").unwrap()
        }

        fn tick(&mut self, now: Instant) {
            let mut packet = [0; 2048];
            let destination = self.socket.local_addr().unwrap();
            let wire = self.nat_mapping.as_ref().unwrap_or(&self.socket);
            self.peer.timeout(now).unwrap();
            while let Ok((len, source)) = wire.recv_from(&mut packet) {
                self.peer
                    .receive(now, source, destination, &packet[..len])
                    .unwrap();
            }
            loop {
                match self.peer.poll().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Transmit(tx) => {
                        wire.send_to(&tx.contents, tx.destination).unwrap();
                    }
                    Output::Event(event) => self.events.push_back(event),
                }
            }
        }

        fn channels(&self) -> HashMap<String, ChannelId> {
            self.events
                .iter()
                .filter_map(|event| match event {
                    Event::ChannelOpen(id, label) => Some((label.clone(), *id)),
                    _ => None,
                })
                .collect()
        }

        fn data(&self, id: ChannelId, bytes: &[u8]) -> bool {
            self.events.iter().any(|event| {
                matches!(event, Event::ChannelData(data) if data.id == id && data.data == bytes)
            })
        }
    }

    fn drive(now: &mut Instant, host: &mut Endpoint, client: &mut Endpoint, duration: Duration) {
        let deadline = *now + duration;
        while *now < deadline {
            host.tick(*now);
            client.tick(*now);
            *now += Duration::from_millis(5);
        }
    }

    #[test]
    fn udp_trickle_dtls_srtp_sctp_and_ice_restart() {
        let mut now = Instant::now();
        let mut host = Endpoint::new(now);
        let mut client = Endpoint::new(now);
        let offer = client.peer.offer(Direction::RecvOnly).unwrap();
        assert!(!offer.contains("a=candidate:"));
        let answer = host.peer.answer(&offer).unwrap();
        client.peer.accept_answer(&answer).unwrap();
        let hc = host.candidate();
        let cc = client.candidate();
        host.peer.add_local(hc.clone());
        client.peer.add_local(cc.clone());
        client
            .peer
            .add_remote(Candidate::from_sdp_string(&hc.to_sdp_string()).unwrap());
        host.peer
            .add_remote(Candidate::from_sdp_string(&cc.to_sdp_string()).unwrap());
        drive(&mut now, &mut host, &mut client, Duration::from_secs(3));
        let hc = host.channels();
        let cc = client.channels();
        assert_eq!(hc.len(), 2);
        assert_eq!(cc.len(), 2);
        for label in [INPUT, CONTROL] {
            assert!(host.peer.write_channel(hc[label], true, b"host").unwrap());
            assert!(client
                .peer
                .write_channel(cc[label], true, b"client")
                .unwrap());
        }

        let mids: HashMap<_, _> = host
            .events
            .iter()
            .filter_map(|event| match event {
                Event::MediaAdded(media) => Some((media.kind, media.mid)),
                _ => None,
            })
            .collect();
        let video = vec![0, 0, 0, 1, 0x65, 0x88, 0x84, 0x20];
        let audio = vec![0xfc, 0xff, 0xfe];
        for (kind, codec, frame) in [
            (MediaKind::Video, Codec::H264, video),
            (MediaKind::Audio, Codec::Opus, audio),
        ] {
            for index in 0..6 {
                host.peer
                    .write_media(
                        mids[&kind],
                        codec,
                        now,
                        MediaTime::from_micros(index * 20_000),
                        frame.clone(),
                    )
                    .unwrap();
                drive(&mut now, &mut host, &mut client, Duration::from_millis(20));
            }
        }
        drive(&mut now, &mut host, &mut client, Duration::from_secs(2));
        for label in [INPUT, CONTROL] {
            assert!(host.data(hc[label], b"client"));
            assert!(client.data(cc[label], b"host"));
        }
        for codec in [Codec::H264, Codec::Opus] {
            assert!(client.events.iter().any(
                |event| matches!(event, Event::MediaData(data) if data.params.spec().codec == codec)
            ));
        }
        assert!(client
            .events
            .iter()
            .filter_map(|event| client.peer.route(event))
            .any(|route| route.local == CandidateKind::Host
                && route.remote == CandidateKind::Host
                && route.rtt.is_some()));

        // The application socket remains bound to the same local address.
        // Only the external UDP mapping changes during network handover.
        let original_client = client.socket.local_addr().unwrap();
        let mapping = UdpSocket::bind("127.0.0.1:0").unwrap();
        mapping.set_nonblocking(true).unwrap();
        let remapped_client = mapping.local_addr().unwrap();
        client.nat_mapping = Some(mapping);
        assert!(client.peer.add_local(
            Candidate::server_reflexive(remapped_client, original_client, "udp").unwrap()
        ));
        let offer = client.peer.restart().unwrap();
        let answer = host.peer.answer(&offer).unwrap();
        client.peer.accept_answer(&answer).unwrap();
        drive(&mut now, &mut host, &mut client, Duration::from_secs(3));
        assert!(client
            .peer
            .write_channel(cc[CONTROL], true, b"after restart")
            .unwrap());
        drive(&mut now, &mut host, &mut client, Duration::from_secs(1));
        assert!(host.data(hc[CONTROL], b"after restart"));
        assert_eq!(client.socket.local_addr().unwrap(), original_client);
        assert!(host.events.iter().any(|event| {
            matches!(event, Event::PeerStats(stats) if stats.selected_candidate_pair.as_ref()
                .is_some_and(|pair| pair.remote.addr == remapped_client))
        }));
    }
}
