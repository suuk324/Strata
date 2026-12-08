use std::net::SocketAddr;
use std::time::Duration;

use futures_util::future::join_all;
use tokio::net::{lookup_host, UdpSocket};
use tokio::time::timeout;

use super::nat::{classify_mapping, probe_nat, probe_stun, DEFAULT_STUN_SERVERS};
use super::relay::{TurnMeasurement, TurnNode, TurnProtocol, TurnTransportRace};
use super::signal::NatProfile;
use super::udp::{BufferSizes, DualUdp, NetworkInventory};

#[derive(Debug)]
pub struct StunStatus {
    pub server: &'static str,
    pub mapped: Option<SocketAddr>,
    pub rtt: Option<Duration>,
}

#[derive(Debug)]
pub struct V5DiagReport {
    pub local_addr: SocketAddr,
    pub nat_profile: Option<NatProfile>,
    pub stun: Vec<StunStatus>,
    pub inventory: Option<NetworkInventory>,
    pub socket_buffers: Option<(BufferSizes, BufferSizes)>,
    pub custom_turn: Option<TurnStatus>,
    pub cloudflare_turn: Option<TurnStatus>,
    pub recommendations_zh: Vec<&'static str>,
}

#[derive(Debug)]
pub struct TurnStatus {
    pub host: String,
    pub protocols: [(TurnProtocol, Option<TurnMeasurement>); 3],
}

impl V5DiagReport {
    pub fn summary_zh(&self) -> &'static str {
        match self.nat_profile.map(|profile| profile.mapping) {
            Some(super::signal::Mapping::Cone) => "多个探测服务器看到了相同的公网地址和端口。",
            Some(super::signal::Mapping::Symmetric) => {
                "更换探测服务器时，公网地址或端口发生了变化。"
            }
            None if self.stun.iter().any(|status| status.mapped.is_some()) => {
                "至少一个探测服务器可达，暂时无法判断公网端口是否稳定。"
            }
            None => "探测服务器均未在限时内回应，暂时无法判断公网端口。",
        }
    }
}

/// Uses a caller-supplied dedicated socket to preserve the selected outgoing interface.
pub async fn diagnose_stun(
    socket: &UdpSocket,
    deadline: Duration,
) -> std::io::Result<V5DiagReport> {
    let local_addr = socket.local_addr()?;
    let resolved = join_all(DEFAULT_STUN_SERVERS.map(|server| async move {
        timeout(deadline, lookup_host(server))
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(|mut iter| iter.find(|address| address.is_ipv4() == local_addr.is_ipv4()))
    }))
    .await;
    let endpoints: Vec<_> = resolved.iter().flatten().copied().collect();
    let samples = probe_stun(socket, &endpoints, deadline).await;
    let nat_profile = classify_mapping(&samples, None);
    let stun = DEFAULT_STUN_SERVERS
        .into_iter()
        .zip(resolved)
        .map(|(server, address)| {
            let sample = samples.iter().find(|s| Some(s.server) == address);
            StunStatus {
                server,
                mapped: sample.map(|status| status.mapped),
                rtt: sample.map(|status| status.rtt),
            }
        })
        .collect();
    Ok(V5DiagReport {
        local_addr,
        nat_profile,
        stun,
        inventory: None,
        socket_buffers: None,
        custom_turn: None,
        cloudflare_turn: None,
        recommendations_zh: Vec::new(),
    })
}

pub async fn diagnose_network(
    timeout_budget: Duration,
    turn: Option<&TurnTransportRace>,
) -> std::io::Result<V5DiagReport> {
    let udp = DualUdp::bind(0)?;
    let resolve = join_all(DEFAULT_STUN_SERVERS.map(|server| async move {
        timeout(timeout_budget, lookup_host(server))
            .await
            .ok()?
            .ok()?
            .find(SocketAddr::is_ipv4)
    }));
    let run_turn = |node: Option<TurnNode>| async move {
        let (Some(race), Some(node)) = (turn, node) else {
            return None;
        };
        if !node.valid() {
            return None;
        }
        let protocols = race.diagnose(&node).await;
        Some(TurnStatus {
            host: node.host,
            protocols,
        })
    };
    let (resolved, custom_turn, cloudflare_turn) = tokio::join!(
        async {
            let resolved = resolve.await;
            let servers: Vec<_> = resolved.iter().flatten().copied().collect();
            let measured = probe_nat(&udp, &servers, timeout_budget).await;
            (resolved, measured)
        },
        run_turn(turn.and_then(|race| race.custom.clone())),
        run_turn(turn.and_then(|race| race.cloudflare.clone())),
    );
    let (resolved, measured) = resolved;
    let stun = DEFAULT_STUN_SERVERS
        .into_iter()
        .zip(resolved)
        .map(|(server, address)| {
            let sample = measured
                .samples
                .iter()
                .find(|sample| Some(sample.server) == address);
            StunStatus {
                server,
                mapped: sample.map(|sample| sample.mapped),
                rtt: sample.map(|sample| sample.rtt),
            }
        })
        .collect();
    let mut recommendations_zh = Vec::new();
    let inventory = udp.inventory().clone();
    if measured.samples.is_empty() {
        recommendations_zh.push("STUN 均未回应。检查防火墙是否允许 UDP，或换一条网络再试。");
    }
    if measured
        .profile
        .is_some_and(|profile| profile.mapping == super::signal::Mapping::Symmetric)
    {
        recommendations_zh
            .push("公网端口会随目标变化。可优先使用 IPv6 或已连接的组网，必要时启用 TURN。");
    }
    if inventory.tun_proxy && inventory.physical_v4.is_none() && cfg!(windows) {
        recommendations_zh
            .push("检测到代理虚拟网卡，但未找到可用的物理 IPv4 默认路由。请检查物理网卡网关。");
    }
    for status in [&custom_turn, &cloudflare_turn].into_iter().flatten() {
        if !status
            .protocols
            .iter()
            .any(|(_, result)| result.is_some_and(|m| m.loss_pct() < 5.0))
        {
            recommendations_zh.push(
                "有一组 TURN 没有达到可用标准。检查服务器地址、凭据及 UDP/TCP 3478 和 TLS 443。",
            );
        }
    }
    Ok(V5DiagReport {
        local_addr: udp.socket(false).local_addr()?,
        nat_profile: measured.profile,
        stun,
        inventory: Some(inventory),
        socket_buffers: Some(udp.buffers()),
        custom_turn,
        cloudflare_turn,
        recommendations_zh,
    })
}
