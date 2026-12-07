//! Shared TURN relay transactions for an already authorized host route.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};

use super::turn_socket::TurnSocket;
use crate::turn::{
    build_allocate_request, build_channel_bind_request, build_refresh_request, compute_turn_ha1,
    new_tx_id, parse_authenticated_message, parse_channel_data, parse_turn_message,
    wrap_channel_data, TurnAuthContext, TurnMessage, MSG_ALLOCATE_ERR, MSG_CHANNEL_BIND_ERR,
    MSG_REFRESH_ERR,
};
use crate::MAX_UDP_DATAGRAM;

const CHANNEL: u16 = 0x4000;
const ALLOCATION_LIFETIME: u32 = 600;
const CHANNEL_REFRESH: Duration = Duration::from_secs(240);
const REQUEST_LIMIT: Duration = Duration::from_secs(3);

#[derive(Debug, thiserror::Error)]
#[error("等待 TURN 服务器响应超时")]
pub(crate) struct TurnUnavailable;

struct Authentication {
    username: String,
    realm: String,
    nonce: String,
    key: [u8; 16],
}

impl Authentication {
    fn context(&self) -> TurnAuthContext<'_> {
        TurnAuthContext {
            username: &self.username,
            realm: &self.realm,
            nonce: &self.nonce,
            ha1_key: &self.key,
        }
    }
}

#[derive(Clone, Copy)]
enum Operation {
    Refresh,
    Bind,
}

struct Request {
    operation: Operation,
    id: [u8; 12],
    bytes: Vec<u8>,
    deadline: Instant,
    next_send: Instant,
    interval: Duration,
    nonce_retried: bool,
}

pub struct TurnRelay {
    socket: TurnSocket,
    peer: SocketAddr,
    relayed: SocketAddr,
    auth: Authentication,
    refresh_at: Instant,
    bind_at: Instant,
    maintenance: Option<Request>,
    packet: [u8; 4096],
}

impl TurnRelay {
    pub(super) fn uses_stream(&self) -> bool {
        self.socket.reliable()
    }

    /// Opens the relay before signaling advertises the outgoing allocation to the host.
    pub fn open(
        server: SocketAddr,
        peer: SocketAddr,
        username: &str,
        password: &str,
        stopped: impl Fn() -> bool,
    ) -> Result<Self> {
        ensure!(!stopped(), "连接已取消");
        Self::open_on(TurnSocket::udp(server)?, peer, username, password, stopped)
    }

    pub(crate) fn open_on(
        mut socket: TurnSocket,
        peer: SocketAddr,
        username: &str,
        password: &str,
        stopped: impl Fn() -> bool,
    ) -> Result<Self> {
        ensure!(!stopped(), "连接已取消");
        ensure!(
            !username.is_empty() && username.len() <= 512 && !password.is_empty(),
            "TURN 凭据无效"
        );
        let id = new_tx_id();
        let response = exchange(
            &mut socket,
            &id,
            &build_allocate_request(&id, ALLOCATION_LIFETIME, None),
            MSG_ALLOCATE_ERR,
            None,
            &stopped,
        )?;
        let TurnMessage::ErrorResponse {
            code: 401,
            realm: Some(realm),
            nonce: Some(nonce),
            ..
        } = response
        else {
            bail!("TURN 服务器未提供长期凭据验证");
        };
        ensure!(!realm.is_empty() && !nonce.is_empty(), "TURN 验证参数无效");
        let mut auth = Authentication {
            username: username.to_owned(),
            key: compute_turn_ha1(username, &realm, password),
            realm,
            nonce,
        };
        let mut allocate = |auth: &Authentication| {
            let id = new_tx_id();
            let request = build_allocate_request(&id, ALLOCATION_LIFETIME, Some(&auth.context()));
            exchange(
                &mut socket,
                &id,
                &request,
                MSG_ALLOCATE_ERR,
                Some(&auth.key),
                &stopped,
            )
        };
        let mut allocation = allocate(&auth)?;
        if update_nonce(&mut auth, &allocation) {
            allocation = allocate(&auth)?;
        }
        let TurnMessage::AllocateSuccess {
            relayed_addr,
            lifetime_secs,
            ..
        } = allocation
        else {
            bail!("TURN 服务器拒绝分配中继");
        };
        let now = Instant::now();
        let mut path = Self {
            socket,
            peer,
            relayed: relayed_addr,
            auth,
            refresh_at: now + renew_in(lifetime_secs),
            bind_at: now + CHANNEL_REFRESH,
            maintenance: None,
            packet: [0; 4096],
        };
        ensure!(
            lifetime_secs > 0 && relayed_addr.is_ipv4() == peer.is_ipv4(),
            "TURN 中继地址与对端类型不兼容"
        );
        let mut binding = path.bind(&stopped)?;
        if update_nonce(&mut path.auth, &binding) {
            binding = path.bind(&stopped)?;
        }
        ensure!(
            matches!(binding, TurnMessage::ChannelBindSuccess { .. }),
            "TURN 服务器拒绝绑定对端"
        );
        Ok(path)
    }

    pub fn relayed_addr(&self) -> SocketAddr {
        self.relayed
    }

    fn bind(&mut self, stopped: &impl Fn() -> bool) -> Result<TurnMessage> {
        let id = new_tx_id();
        let bytes = build_channel_bind_request(&id, CHANNEL, self.peer, &self.auth.context());
        exchange(
            &mut self.socket,
            &id,
            &bytes,
            MSG_CHANNEL_BIND_ERR,
            Some(&self.auth.key),
            stopped,
        )
    }

    pub(crate) fn send(&mut self, payload: &[u8]) -> Result<()> {
        ensure!(
            payload.len() <= MAX_UDP_DATAGRAM,
            "远控数据超过 TURN 负载上限"
        );
        self.socket.send(&wrap_channel_data(CHANNEL, payload))?;
        Ok(())
    }

    pub(crate) fn recv(&mut self, payload: &mut [u8]) -> Result<Option<usize>> {
        self.maintain()?;
        let Some(len) = self.socket.recv(&mut self.packet)? else {
            return Ok(None);
        };
        let packet = &self.packet[..len];
        if let Some((channel, body)) = parse_channel_data(packet) {
            return Ok(if channel == CHANNEL {
                copy_payload(body, payload)
            } else {
                None
            });
        }
        if let Some(TurnMessage::DataIndication { peer_addr, data }) = parse_turn_message(packet) {
            return Ok(if peer_addr == self.peer {
                copy_payload(&data, payload)
            } else {
                None
            });
        }
        if let Some(request) = &self.maintenance {
            let error = match request.operation {
                Operation::Refresh => MSG_REFRESH_ERR,
                Operation::Bind => MSG_CHANNEL_BIND_ERR,
            };
            if let Some(response) =
                transaction_response(packet, &request.id, error, Some(&self.auth.key))
            {
                self.accept_maintenance(response)?;
            }
        }
        Ok(None)
    }

    fn start_request(&mut self, op: Operation, nonce_retried: bool, now: Instant) {
        let id = new_tx_id();
        let auth = self.auth.context();
        let bytes = match op {
            Operation::Refresh => build_refresh_request(&id, ALLOCATION_LIFETIME, &auth),
            Operation::Bind => build_channel_bind_request(&id, CHANNEL, self.peer, &auth),
        };
        self.maintenance = Some(Request {
            operation: op,
            id,
            bytes,
            deadline: now + REQUEST_LIMIT,
            next_send: now,
            interval: Duration::from_millis(200),
            nonce_retried,
        });
    }

    fn maintain(&mut self) -> Result<()> {
        let now = Instant::now();
        if self.maintenance.is_none() {
            if now >= self.refresh_at {
                self.start_request(Operation::Refresh, false, now);
            } else if now >= self.bind_at {
                self.start_request(Operation::Bind, false, now);
            }
        }
        if let Some(request) = &mut self.maintenance {
            ensure!(now < request.deadline, "TURN 中继续期超时");
            if now >= request.next_send {
                self.socket.send(&request.bytes)?;
                request.next_send = if self.socket.reliable() {
                    request.deadline
                } else {
                    now + request.interval
                };
                request.interval = (request.interval * 2).min(Duration::from_millis(800));
            }
        }
        Ok(())
    }

    fn accept_maintenance(&mut self, response: TurnMessage) -> Result<()> {
        let request = self
            .maintenance
            .take()
            .expect("called for an active transaction");
        let now = Instant::now();
        match (request.operation, &response) {
            (Operation::Refresh, TurnMessage::RefreshSuccess { lifetime_secs, .. })
                if *lifetime_secs > 0 =>
            {
                self.refresh_at = now + renew_in(*lifetime_secs);
            }
            (Operation::Bind, TurnMessage::ChannelBindSuccess { .. }) => {
                self.bind_at = now + CHANNEL_REFRESH;
            }
            _ if !request.nonce_retried && update_nonce(&mut self.auth, &response) => {
                self.start_request(request.operation, true, now);
            }
            _ => bail!("TURN 服务器拒绝续期"),
        }
        Ok(())
    }
}

fn copy_payload(data: &[u8], output: &mut [u8]) -> Option<usize> {
    if data.len() > output.len() || data.len() > MAX_UDP_DATAGRAM {
        return None;
    }
    output[..data.len()].copy_from_slice(data);
    Some(data.len())
}

impl Drop for TurnRelay {
    fn drop(&mut self) {
        let request = build_refresh_request(&new_tx_id(), 0, &self.auth.context());
        let _ = self.socket.send(&request);
    }
}

fn renew_in(lifetime: u32) -> Duration {
    (Duration::from_secs(u64::from(lifetime)) / 2).min(CHANNEL_REFRESH)
}

fn update_nonce(auth: &mut Authentication, response: &TurnMessage) -> bool {
    if let TurnMessage::ErrorResponse {
        code: 438,
        realm,
        nonce: Some(nonce),
        ..
    } = response
    {
        if !nonce.is_empty() && realm.as_ref().is_none_or(|realm| *realm == auth.realm) {
            auth.nonce.clone_from(nonce);
            return true;
        }
    }
    false
}

fn exchange(
    socket: &mut TurnSocket,
    id: &[u8; 12],
    bytes: &[u8],
    error_type: u16,
    key: Option<&[u8; 16]>,
    stopped: &impl Fn() -> bool,
) -> Result<TurnMessage> {
    let mut next_send = Instant::now();
    let deadline = next_send + REQUEST_LIMIT;
    let mut interval = Duration::from_millis(200);
    let mut buffer = [0; 4096];
    loop {
        ensure!(!stopped(), "连接已取消");
        let now = Instant::now();
        ensure!(now < deadline, TurnUnavailable);
        if now >= next_send {
            socket.send(bytes).context(TurnUnavailable)?;
            next_send = if socket.reliable() {
                deadline
            } else {
                now + interval
            };
            interval = (interval * 2).min(Duration::from_millis(800));
        }
        if let Some(len) = socket.recv(&mut buffer).context(TurnUnavailable)? {
            if let Some(response) = transaction_response(&buffer[..len], id, error_type, key) {
                return Ok(response);
            }
        }
    }
}

fn transaction_response(
    bytes: &[u8],
    id: &[u8; 12],
    error_type: u16,
    key: Option<&[u8; 16]>,
) -> Option<TurnMessage> {
    if bytes.len() < 20 || &bytes[8..20] != id {
        return None;
    }
    let kind = u16::from_be_bytes([bytes[0], bytes[1]]);
    if kind == error_type {
        return parse_turn_message(bytes);
    }
    if kind == error_type - 0x10 {
        return key.and_then(|key| parse_authenticated_message(bytes, key));
    }
    None
}
