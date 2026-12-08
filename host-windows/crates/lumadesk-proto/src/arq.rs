//! Lightweight ordered reliable ARQ framing running inside UDP channel `0x01` (ReliableControl).
//! Multiplexes 3 logical streams over the single UDP 4-tuple:
//! - stream_id 0: Control (auth, config, cursor shapes, clipboard, stats, power)
//! - stream_id 1: File Transfer (yields bandwidth to video pacing)
//! - stream_id 2: Remote Terminal (ConPTY interactive shell)

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};

use crate::MAX_ARQ_CHUNK_PAYLOAD;

pub const ARQ_HEADER_LEN: usize = 12;

pub const STREAM_CONTROL: u8 = 0;
pub const STREAM_FILE: u8 = 1;
pub const STREAM_TERMINAL: u8 = 2;

pub const ARQ_FLAG_ACK: u8 = 0x01;
pub const ARQ_FLAG_FIN: u8 = 0x02;
pub const ARQ_FLAG_MSG_START: u8 = 0x04;
pub const ARQ_FLAG_MSG_END: u8 = 0x08;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArqPacket {
    pub stream_id: u8,
    pub arq_flags: u8,
    pub msg_seq: u32,
    pub ack_seq: u32,
    pub ack_sack_mask: u16,
    pub payload: Vec<u8>,
}

impl ArqPacket {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(ARQ_HEADER_LEN + self.payload.len());
        out.push(self.stream_id);
        out.push(self.arq_flags);
        out.extend_from_slice(&self.msg_seq.to_le_bytes());
        out.extend_from_slice(&self.ack_seq.to_le_bytes());
        out.extend_from_slice(&self.ack_sack_mask.to_le_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < ARQ_HEADER_LEN {
            return Err(anyhow!("ARQ packet shorter than 12-byte header"));
        }
        Ok(Self {
            stream_id: bytes[0],
            arq_flags: bytes[1],
            msg_seq: u32::from_le_bytes(bytes[2..6].try_into().unwrap()),
            ack_seq: u32::from_le_bytes(bytes[6..10].try_into().unwrap()),
            ack_sack_mask: u16::from_le_bytes(bytes[10..12].try_into().unwrap()),
            payload: bytes[12..].to_vec(),
        })
    }
}

struct InFlightChunk {
    pkt: ArqPacket,
    first_sent: Instant,
    last_sent: Instant,
    retries: u32,
    sack_holes: u8,
}

/// Per-logical-stream ARQ sender/receiver engine (reusable across Control, File, Terminal).
pub struct ArqStreamEngine {
    pub stream_id: u8,
    next_tx_seq: u32,
    in_flight: BTreeMap<u32, InFlightChunk>,
    pending_tx: VecDeque<ArqPacket>,

    next_rx_seq: u32,
    rx_ooo: BTreeMap<u32, ArqPacket>,
    assembling_msg: Vec<u8>,
    ready_messages: VecDeque<Vec<u8>>,
    ack_dirty: bool,
    pub max_window: usize,
    pub rto: Duration,
    chunk_payload: usize,
    srtt_ms: f64,
    rttvar_ms: f64,
}

impl ArqStreamEngine {
    pub fn new(stream_id: u8) -> Self {
        Self {
            stream_id,
            next_tx_seq: 1,
            in_flight: BTreeMap::new(),
            pending_tx: VecDeque::new(),
            next_rx_seq: 1,
            rx_ooo: BTreeMap::new(),
            assembling_msg: Vec::new(),
            ready_messages: VecDeque::new(),
            ack_dirty: false,
            max_window: if stream_id == STREAM_FILE { 32 } else { 64 },
            rto: Duration::from_millis(if stream_id == STREAM_FILE { 120 } else { 90 }),
            chunk_payload: MAX_ARQ_CHUNK_PAYLOAD,
            srtt_ms: 0.0,
            rttvar_ms: 0.0,
        }
    }

    /// Sets a smaller fragmentation ceiling for a new transport path.
    pub fn with_chunk_payload(mut self, ceiling: usize) -> Self {
        self.set_chunk_payload(ceiling);
        self
    }

    /// Sets the chunk ceiling for new messages without reassigning existing sequence numbers.
    pub fn set_chunk_payload(&mut self, ceiling: usize) {
        self.chunk_payload = ceiling.clamp(1, usize::from(u16::MAX) - ARQ_HEADER_LEN);
    }

    pub fn set_max_window(&mut self, max_window: usize) {
        self.max_window = max_window.max(1);
    }

    /// Updates dynamic Jacobson/Karels RTO from a verified (non-retransmitted) RTT sample.
    pub fn update_rtt_sample(&mut self, rtt: Duration) {
        let sample_ms = (rtt.as_secs_f64() * 1000.0).clamp(1.0, 1500.0);
        if self.srtt_ms <= 0.0 {
            self.srtt_ms = sample_ms;
            self.rttvar_ms = sample_ms * 0.5;
        } else {
            let diff = (self.srtt_ms - sample_ms).abs();
            self.rttvar_ms = 0.75 * self.rttvar_ms + 0.25 * diff;
            self.srtt_ms = 0.875 * self.srtt_ms + 0.125 * sample_ms;
        }
        let raw_rto = self.srtt_ms + (4.0 * self.rttvar_ms).max(12.0);
        let (min_ms, max_ms) = if self.stream_id == STREAM_FILE {
            (60.0, 450.0)
        } else {
            (35.0, 260.0)
        };
        self.rto = Duration::from_millis(raw_rto.clamp(min_ms, max_ms).round() as u64);
    }

    /// Splits a logical message into <=1120B ARQ chunks and queues them for reliable delivery.
    pub fn queue_message(&mut self, message: &[u8]) {
        if message.is_empty() {
            return;
        }
        let chunks: Vec<&[u8]> = message.chunks(self.chunk_payload).collect();
        let total = chunks.len();
        for (idx, chunk) in chunks.into_iter().enumerate() {
            let mut flags = 0u8;
            if idx == 0 {
                flags |= ARQ_FLAG_MSG_START;
            }
            if idx + 1 == total {
                flags |= ARQ_FLAG_MSG_END;
            }
            let seq = self.next_tx_seq;
            self.next_tx_seq = self.next_tx_seq.wrapping_add(1).max(1);
            self.pending_tx.push_back(ArqPacket {
                stream_id: self.stream_id,
                arq_flags: flags,
                msg_seq: seq,
                ack_seq: self.cumulative_ack(),
                ack_sack_mask: self.sack_mask(),
                payload: chunk.to_vec(),
            });
        }
    }

    pub fn in_flight_count(&self) -> usize {
        self.in_flight.len()
    }

    pub fn pending_count(&self) -> usize {
        self.pending_tx.len()
    }

    pub(crate) fn last_pending_sequence(&self) -> Option<u32> {
        self.pending_tx.back().map(|packet| packet.msg_seq)
    }

    fn cumulative_ack(&self) -> u32 {
        self.next_rx_seq.saturating_sub(1)
    }

    fn sack_mask(&self) -> u16 {
        let mut mask = 0u16;
        for bit in 0..16u32 {
            let seq = self.next_rx_seq + 1 + bit;
            if self.rx_ooo.contains_key(&seq) {
                mask |= 1u16 << bit;
            }
        }
        mask
    }

    /// Processes an incoming ARQ packet and returns any newly completed whole messages.
    pub fn on_receive(&mut self, pkt: ArqPacket) -> Vec<Vec<u8>> {
        // 1. Process cumulative ACK + 16-bit SACK + Karn-safe dynamic RTT + SACK hole tracking
        if pkt.ack_seq > 0 {
            let now = Instant::now();
            let ack = pkt.ack_seq;
            let mut rtt_sample: Option<Duration> = None;
            let mut highest_sacked: u32 = ack;
            self.in_flight.retain(|&seq, chunk| {
                if seq <= ack {
                    if chunk.retries == 0 {
                        rtt_sample = Some(now.saturating_duration_since(chunk.first_sent));
                    }
                    false
                } else {
                    true
                }
            });
            for bit in 0..16u32 {
                if (pkt.ack_sack_mask & (1u16 << bit)) != 0 {
                    let sacked = ack + 2 + bit;
                    highest_sacked = highest_sacked.max(sacked);
                    if let Some(chunk) = self.in_flight.remove(&sacked) {
                        if chunk.retries == 0 {
                            rtt_sample = Some(now.saturating_duration_since(chunk.first_sent));
                        }
                    }
                }
            }
            if let Some(sample) = rtt_sample {
                if sample >= Duration::from_millis(1) {
                    self.update_rtt_sample(sample);
                }
            }
            if highest_sacked > ack {
                for (&seq, chunk) in self.in_flight.iter_mut() {
                    if seq < highest_sacked {
                        chunk.sack_holes = chunk.sack_holes.saturating_add(1);
                    }
                }
            }
        }

        // 2. Process data payload if not pure ACK
        if pkt.msg_seq > 0 && !pkt.payload.is_empty() {
            self.ack_dirty = true;
            if pkt.msg_seq >= self.next_rx_seq && self.rx_ooo.len() < 512 {
                self.rx_ooo.entry(pkt.msg_seq).or_insert(pkt);
                while let Some(next_pkt) = self.rx_ooo.remove(&self.next_rx_seq) {
                    self.next_rx_seq += 1;
                    if (next_pkt.arq_flags & ARQ_FLAG_MSG_START) != 0 {
                        self.assembling_msg.clear();
                    }
                    self.assembling_msg.extend_from_slice(&next_pkt.payload);
                    if (next_pkt.arq_flags & ARQ_FLAG_MSG_END) != 0 {
                        let done = std::mem::take(&mut self.assembling_msg);
                        self.ready_messages.push_back(done);
                    }
                }
            }
        }

        self.ready_messages.drain(..).collect()
    }

    /// Collects packets ready to transmit right now (new window slots + fast/timed-out retransmissions + pure ACK).
    pub fn poll_transmit(&mut self, now: Instant) -> Vec<ArqPacket> {
        self.poll_transmit_budget(now, usize::MAX)
    }

    /// Bounded variant of `poll_transmit` that caps newly dequeued packets per tick (for bulk file QoS pacing).
    pub fn poll_transmit_budget(&mut self, now: Instant, max_new_pkts: usize) -> Vec<ArqPacket> {
        self.poll_transmit_limits(now, max_new_pkts, usize::MAX, |_| 0)
    }

    /// Accounts for the wire budget before mutating queues, including retries and ACKs.
    pub fn poll_transmit_limits(
        &mut self,
        now: Instant,
        max_new_pkts: usize,
        mut bytes: usize,
        wire_size: impl Fn(usize) -> usize,
    ) -> Vec<ArqPacket> {
        let mut out = Vec::new();
        let ack = self.cumulative_ack();
        let sack = self.sack_mask();
        let fast_retx_threshold: u8 = if self.stream_id == STREAM_FILE { 3 } else { 2 };
        let min_fast_gap = (self.rto / 2).min(Duration::from_millis(20));

        // 1. Retransmit SACK-detected holes or expired in-flight packets with exponential backoff
        for chunk in self.in_flight.values_mut() {
            let eff_rto = (self.rto.saturating_mul(1u32 << chunk.retries.min(3)))
                .min(Duration::from_millis(900));
            let elapsed = now.duration_since(chunk.last_sent);
            let fast_due = chunk.sack_holes >= fast_retx_threshold && elapsed >= min_fast_gap;
            if fast_due || elapsed >= eff_rto {
                let cost = wire_size(ARQ_HEADER_LEN + chunk.pkt.payload.len());
                if cost > bytes {
                    break;
                }
                bytes -= cost;
                chunk.pkt.ack_seq = ack;
                chunk.pkt.ack_sack_mask = sack;
                chunk.last_sent = now;
                chunk.retries = chunk.retries.saturating_add(1);
                chunk.sack_holes = 0;
                out.push(chunk.pkt.clone());
                self.ack_dirty = false;
            }
        }

        // 2. Send new queued chunks up to window & per-tick burst limit
        let mut sent_new = 0usize;
        while self.in_flight.len() < self.max_window && sent_new < max_new_pkts {
            let Some(next) = self.pending_tx.front() else {
                break;
            };
            let cost = wire_size(ARQ_HEADER_LEN + next.payload.len());
            if cost > bytes {
                break;
            }
            bytes -= cost;
            let mut pkt = self.pending_tx.pop_front().expect("pending chunk exists");
            pkt.ack_seq = ack;
            pkt.ack_sack_mask = sack;
            let seq = pkt.msg_seq;
            out.push(pkt.clone());
            self.in_flight.insert(
                seq,
                InFlightChunk {
                    pkt,
                    first_sent: now,
                    last_sent: now,
                    retries: 0,
                    sack_holes: 0,
                },
            );
            sent_new += 1;
            self.ack_dirty = false;
        }

        // 3. Send standalone ACK if needed
        if self.ack_dirty && wire_size(ARQ_HEADER_LEN) <= bytes {
            self.ack_dirty = false;
            out.push(ArqPacket {
                stream_id: self.stream_id,
                arq_flags: ARQ_FLAG_ACK,
                msg_seq: 0,
                ack_seq: ack,
                ack_sack_mask: sack,
                payload: Vec::new(),
            });
        }

        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arq_delivers_large_message_under_loss_and_reordering() {
        let mut tx = ArqStreamEngine::new(STREAM_CONTROL);
        let mut rx = ArqStreamEngine::new(STREAM_CONTROL);
        let payload: Vec<u8> = (0..5000).map(|i| ((i * 19 + 3) & 0xFF) as u8).collect();

        tx.queue_message(&payload);
        let t0 = Instant::now();
        let pkts = tx.poll_transmit(t0);
        assert_eq!(pkts.len(), 5);

        // Drop packet index 1 and reorder packets 2, 3, 4 before delivering
        let mut delivered = Vec::new();
        for &idx in &[0usize, 3, 2, 4] {
            let wire = pkts[idx].encode();
            let dec = ArqPacket::decode(&wire).unwrap();
            delivered.extend(rx.on_receive(dec));
        }
        assert!(delivered.is_empty());

        // Receiver emits SACK ack -> Sender learns packets 0,2,3,4 arrived; only packet 1 retransmits after RTO
        let acks = rx.poll_transmit(t0);
        for a in acks {
            tx.on_receive(a);
        }
        let retx = tx.poll_transmit(t0 + Duration::from_millis(130));
        assert_eq!(retx.len(), 1);
        assert_eq!(retx[0].msg_seq, 2);

        delivered.extend(rx.on_receive(retx[0].clone()));
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0], payload);
    }

    #[test]
    fn arq_dynamic_rto_and_sack_fast_retransmit() {
        let mut tx = ArqStreamEngine::new(STREAM_CONTROL);
        tx.update_rtt_sample(Duration::from_millis(20));
        tx.update_rtt_sample(Duration::from_millis(22));
        assert!(
            tx.rto <= Duration::from_millis(65) && tx.rto >= Duration::from_millis(35),
            "expected tightened dynamic control RTO, got {:?}",
            tx.rto
        );

        let mut rx = ArqStreamEngine::new(STREAM_CONTROL);
        let payload: Vec<u8> = (0..4000).map(|i| (i & 0xFF) as u8).collect();
        tx.queue_message(&payload);
        let t0 = Instant::now();
        let pkts = tx.poll_transmit(t0);
        assert!(pkts.len() >= 4);

        // Deliver pkt 0, drop pkt 1, then deliver pkt 2 and pkt 3 one by one so 2 SACK ACKs arrive
        rx.on_receive(pkts[0].clone());
        rx.on_receive(pkts[2].clone());
        for a in rx.poll_transmit(t0) {
            tx.on_receive(a);
        }
        rx.on_receive(pkts[3].clone());
        for a in rx.poll_transmit(t0) {
            tx.on_receive(a);
        }

        // Fast retransmit triggers at +22ms (well before RTO!)
        let fast = tx.poll_transmit(t0 + Duration::from_millis(22));
        assert_eq!(fast.len(), 1);
        assert_eq!(fast[0].msg_seq, pkts[1].msg_seq);
    }
}
