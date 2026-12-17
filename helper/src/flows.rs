//! UDP flows of the game, aggregated from captured IP packets. Pure: no I/O, unit-tested on any platform.
//!
//! Adapted from BetterFleet (https://github.com/zelytra/BetterFleet, Apache License 2.0).

use std::collections::{HashMap, HashSet};

/// (game local port, remote ip, remote port).
pub type FlowKey = (u16, String, u16);

/// One observed UDP conversation between a game-owned local port and a remote peer.
#[derive(Clone, Debug, PartialEq)]
pub struct FlowStat {
    pub local_port: u16,
    pub remote_ip: String,
    pub remote_port: u16,
    pub packets: u32,
    pub bytes: u64,
    pub inbound: u32,
    pub outbound: u32,
    /// Remote port in the range Sea of Thieves game servers use.
    pub plausible: bool,
    /// Capture windows the flow was seen in: 1 for one window, summed when windows are accumulated. Tells the session
    /// coordinator (a packet every few seconds, all session long) from a one-off burst (matchmaking probes).
    pub windows: u32,
}

impl FlowStat {
    pub fn key(&self) -> FlowKey {
        (self.local_port, self.remote_ip.clone(), self.remote_port)
    }

    pub fn matches(&self, key: &FlowKey) -> bool {
        self.local_port == key.0 && self.remote_ip == key.1 && self.remote_port == key.2
    }
}

/// Sea of Thieves game servers (gameplay host and session coordinator) listen on [30000, 40000).
pub fn is_plausible_sot_port(port: u16) -> bool {
    (30000..40000).contains(&port)
}

/// Aggregates packets into per-flow statistics.
#[derive(Default)]
pub struct FlowAggregator {
    map: HashMap<FlowKey, FlowStat>,
}

impl FlowAggregator {
    pub fn observe(&mut self, local_port: u16, remote_ip: &str, remote_port: u16, len: usize, inbound: bool) {
        let entry = self
            .map
            .entry((local_port, remote_ip.to_string(), remote_port))
            .or_insert_with(|| FlowStat {
                local_port,
                remote_ip: remote_ip.to_string(),
                remote_port,
                packets: 0,
                bytes: 0,
                inbound: 0,
                outbound: 0,
                plausible: is_plausible_sot_port(remote_port),
                windows: 1,
            });
        entry.packets += 1;
        entry.bytes += len as u64;
        if inbound {
            entry.inbound += 1;
        } else {
            entry.outbound += 1;
        }
    }

    /// The flows, busiest first (then bytes, then local port, for a stable order).
    pub fn take_sorted(&mut self) -> Vec<FlowStat> {
        let mut flows: Vec<FlowStat> = std::mem::take(&mut self.map).into_values().collect();
        flows.sort_by(|a, b| {
            b.packets
                .cmp(&a.packets)
                .then(b.bytes.cmp(&a.bytes))
                .then(a.local_port.cmp(&b.local_port))
        });
        flows
    }
}

/// Parses one raw IPv4 packet and, when it is UDP on one of the game's ports, returns
/// (game local port, remote ip, remote port, inbound).
pub fn parse_game_packet(bytes: &[u8], game_ports: &HashSet<u16>) -> Option<(u16, String, u16, bool)> {
    if bytes.len() < 20 || bytes[0] >> 4 != 4 {
        return None;
    }
    let header_len = usize::from(bytes[0] & 0x0f) * 4;
    // Protocol 17 = UDP. A non-first fragment carries no UDP header.
    let fragment_offset = (u16::from(bytes[6] & 0x1f) << 8) | u16::from(bytes[7]);
    if header_len < 20 || bytes[9] != 17 || fragment_offset != 0 || bytes.len() < header_len + 8 {
        return None;
    }
    let source = std::net::Ipv4Addr::new(bytes[12], bytes[13], bytes[14], bytes[15]);
    let destination = std::net::Ipv4Addr::new(bytes[16], bytes[17], bytes[18], bytes[19]);
    let source_port = u16::from_be_bytes([bytes[header_len], bytes[header_len + 1]]);
    let destination_port = u16::from_be_bytes([bytes[header_len + 2], bytes[header_len + 3]]);

    if game_ports.contains(&source_port) {
        Some((source_port, destination.to_string(), destination_port, false))
    } else if game_ports.contains(&destination_port) {
        Some((destination_port, source.to_string(), source_port, true))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn udp_packet(src: [u8; 4], sport: u16, dst: [u8; 4], dport: u16) -> Vec<u8> {
        let mut p = vec![0u8; 28];
        p[0] = 0x45;
        p[9] = 17;
        p[12..16].copy_from_slice(&src);
        p[16..20].copy_from_slice(&dst);
        p[20..22].copy_from_slice(&sport.to_be_bytes());
        p[22..24].copy_from_slice(&dport.to_be_bytes());
        p
    }

    #[test]
    fn parses_both_directions() {
        let ports: HashSet<u16> = [59639].into();
        let out = udp_packet([192, 168, 1, 10], 59639, [20, 33, 49, 115], 31260);
        assert_eq!(
            parse_game_packet(&out, &ports),
            Some((59639, "20.33.49.115".into(), 31260, false))
        );
        let inc = udp_packet([20, 33, 49, 115], 31260, [192, 168, 1, 10], 59639);
        assert_eq!(
            parse_game_packet(&inc, &ports),
            Some((59639, "20.33.49.115".into(), 31260, true))
        );
    }

    #[test]
    fn ignores_other_ports_tcp_and_fragments() {
        let ports: HashSet<u16> = [59639].into();
        assert_eq!(parse_game_packet(&udp_packet([1, 1, 1, 1], 1, [2, 2, 2, 2], 2), &ports), None);
        let mut tcp = udp_packet([1, 1, 1, 1], 59639, [2, 2, 2, 2], 2);
        tcp[9] = 6;
        assert_eq!(parse_game_packet(&tcp, &ports), None);
        let mut fragment = udp_packet([1, 1, 1, 1], 59639, [2, 2, 2, 2], 2);
        fragment[7] = 10;
        assert_eq!(parse_game_packet(&fragment, &ports), None);
        assert_eq!(parse_game_packet(&[0x45, 0, 0], &ports), None);
    }

    #[test]
    fn busiest_flow_first() {
        let mut agg = FlowAggregator::default();
        agg.observe(50001, "162.254.1.1", 27017, 60, true);
        for i in 0..20 {
            agg.observe(59639, "20.1.2.3", 35000, 120, i % 2 == 0);
        }
        let flows = agg.take_sorted();
        assert_eq!(flows[0].local_port, 59639);
        assert_eq!(flows[0].packets, 20);
        assert!(flows[0].plausible);
        assert!(!flows[1].plausible);
    }
}
