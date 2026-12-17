//! Which flow is the game server, window after window. Pure: no I/O, unit-tested on any platform.
//!
//! Adapted from BetterFleet (https://github.com/zelytra/BetterFleet, Apache License 2.0), whose field reports shaped
//! every rule below. In short, two flows matter while in game:
//! - the gameplay HOST: very busy (50-90 packets/s), proves the player is in a game, but its Azure address is shared by
//!   several servers, so it is not an identity;
//! - the session COORDINATOR: sparse (a packet every few seconds), two-way, on another local socket, and the same
//!   ip:port for everyone on the same server. That is the server identity.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::flows::{FlowKey, FlowStat};

/// Minimum packets of the host flow in one capture window: far above the coordinator's drip (5-6 per window), far
/// below any real host (~94 per 2 s window at the weakest).
pub const MIN_SERVER_PACKETS: u32 = 25;
/// Minimum ACCUMULATED packets of the coordinator flow to be trusted as the server identity.
const MIN_SESSION_PACKETS: u32 = 3;
/// Minimum capture windows the coordinator flow must have been seen in. It talks all session long (2 packets in, 2 out,
/// about every 10 s in the field), while the matchmaking probes of other servers come in a single burst: they must not
/// become the identity.
const MIN_SESSION_WINDOWS: u32 = 2;
/// Keep the game through brief gaps of traffic; only fall back to the menu after this much silence.
const SERVER_LOST_GRACE: Duration = Duration::from_secs(12);
/// How long the flows of the previous game stay ignored after a server change (their teardown lingers).
const QUARANTINE_TTL: Duration = Duration::from_secs(60);
/// The previous identity is let back in earlier if it still talks past this point: the game put the player back on the
/// same server.
const IDENTITY_PROBATION: Duration = Duration::from_secs(6);

/// Busiest plausible flow with at least `min_packets`: the gameplay host.
pub fn pick_server_flow(flows: &[FlowStat], min_packets: u32) -> Option<&FlowStat> {
    flows
        .iter()
        .filter(|f| f.plausible && f.packets >= min_packets)
        .max_by(|a, b| a.packets.cmp(&b.packets).then(a.bytes.cmp(&b.bytes)))
}

/// A capture that saw no outbound packet at all is receive-only (some network stacks never hand the sent packets to
/// SIO_RCVALL), not a set of one-way peers: two-way traffic cannot be required then.
fn capture_is_receive_only(flows: &[FlowStat]) -> bool {
    !flows.is_empty() && flows.iter().all(|f| f.outbound == 0)
}

/// The session coordinator: sparse, two-way, plausible, seen in several windows, not on the game socket, not talking to
/// a gameplay host address, and at least 4x quieter than the host. The most regular one wins.
pub fn pick_session_flow<'a>(
    flows: &'a [FlowStat],
    excluded_local_port: Option<u16>,
    host_ips: &HashSet<String>,
) -> Option<&'a FlowStat> {
    let host = pick_server_flow(flows, 1);
    let receive_only = capture_is_receive_only(flows);
    flows
        .iter()
        .filter(|f| {
            f.plausible
                && f.packets >= MIN_SESSION_PACKETS
                && f.windows >= MIN_SESSION_WINDOWS
                && f.inbound > 0
                && (f.outbound > 0 || receive_only)
                && excluded_local_port != Some(f.local_port)
                // The game may move its host flow to another local socket: that flow, young in the accumulation, would
                // pass every volume test below. Its address gives it away (field log, 2026-12-17).
                && !host_ips.contains(&f.remote_ip)
                && host.map_or(true, |h| !std::ptr::eq(*f, h))
                && host.map_or(true, |h| f.packets.saturating_mul(4) <= h.packets)
        })
        // Ties must not fall through to HashMap order, or the locked identity becomes random.
        .max_by(|a, b| {
            a.windows
                .cmp(&b.windows)
                .then(a.packets.cmp(&b.packets))
                .then(a.bytes.cmp(&b.bytes))
                .then(b.local_port.cmp(&a.local_port))
                .then(b.remote_ip.cmp(&a.remote_ip))
                .then(b.remote_port.cmp(&a.remote_port))
        })
}

/// Sticky identity: once locked, it only moves to a candidate seen in at least twice as many windows. A lock on what
/// turned out to be a gameplay host address is dropped.
fn update_session_lock(
    locked: Option<FlowKey>,
    accumulated: &[FlowStat],
    game_local_port: Option<u16>,
    host_ips: &HashSet<String>,
) -> Option<FlowKey> {
    let locked = locked.filter(|(_, ip, _)| !host_ips.contains(ip));
    let Some(candidate) = pick_session_flow(accumulated, game_local_port, host_ips) else {
        return locked;
    };
    let Some(lock) = locked else {
        return Some(candidate.key());
    };
    if candidate.matches(&lock) {
        return Some(lock);
    }
    let locked_windows = accumulated.iter().find(|f| f.matches(&lock)).map_or(0, |f| f.windows);
    if locked_windows == 0 || candidate.windows >= locked_windows.saturating_mul(2) {
        Some(candidate.key())
    } else {
        Some(lock)
    }
}

fn merge_flows(acc: &mut HashMap<FlowKey, FlowStat>, window: &[FlowStat]) {
    for flow in window {
        acc.entry(flow.key())
            .and_modify(|e| {
                e.packets += flow.packets;
                e.bytes += flow.bytes;
                e.inbound += flow.inbound;
                e.outbound += flow.outbound;
                e.windows += flow.windows;
            })
            .or_insert_with(|| flow.clone());
    }
}

fn drop_quarantined(window: &[FlowStat], quarantine: &HashSet<FlowKey>) -> Vec<FlowStat> {
    window.iter().filter(|f| !quarantine.contains(&f.key())).cloned().collect()
}

/// Any plausible packet on the game's local port proves the game alive, however quiet the window.
fn socket_alive(window: &[FlowStat], local_port: u16) -> bool {
    window.iter().any(|f| f.local_port == local_port && f.plausible && f.packets > 0)
}

/// Verdict of one capture window.
#[derive(Debug, PartialEq)]
pub enum WindowOutcome {
    /// The player is in a game; `session` is the server identity once resolved.
    InGame { host_ip: String, session: Option<(String, u16)>, event: GameEvent },
    /// No host this window, but within the grace: keep the status.
    Holding { session: Option<(String, u16)> },
    /// The grace just expired: show the menu, but keep the identity in case the exit was false.
    FellBack,
    /// Plain menu.
    Menu,
    /// Host-class traffic on another socket, seen once: maybe a burst, the next window decides.
    HostPending { host_ip: String, local_port: u16 },
}

#[derive(Debug, PartialEq)]
pub enum GameEvent {
    Entered,
    NewGame { local_port: u16 },
    HostMigrated { from: String },
    /// The same host endpoint now talks on another local socket: same game, the identity is kept.
    SocketMoved { from: u16, to: u16 },
    Resumed,
    Steady,
}

/// Verdict when the game runs but has no UDP socket.
#[derive(Debug, PartialEq)]
pub enum SocketlessOutcome {
    Launching,
    Holding,
    FellBack,
    Away,
}

enum SocketPick {
    Host(FlowStat),
    /// The connection's host endpoint, on another local socket.
    Moved(FlowStat),
    Pending(FlowStat),
    None,
}

/// Everything detection remembers about the current game, and when it may be forgotten:
/// - the identity is wiped only when the game closes or a NEW game socket appears (sustained for two windows);
/// - silence past the grace only demotes the status to the menu;
/// - the host address may move on the same socket (Steam Datagram Relay reroutes): same game;
/// - the host endpoint may move to another local socket: same game too.
pub struct DetectionState {
    flows: HashMap<FlowKey, FlowStat>,
    /// (host ip, host port, game local port).
    connection: Option<(String, u16, u16)>,
    /// Gameplay host addresses seen since the game started: never the identity.
    host_ips: HashSet<String>,
    locked_session: Option<FlowKey>,
    quarantine: HashSet<FlowKey>,
    quarantine_born: Option<Instant>,
    identity_probation: Option<FlowKey>,
    last_traffic: Option<Instant>,
    fallen_back: bool,
    pending_socket: Option<u16>,
}

impl Default for DetectionState {
    fn default() -> Self {
        Self::new()
    }
}

impl DetectionState {
    pub fn new() -> Self {
        DetectionState {
            flows: HashMap::new(),
            connection: None,
            host_ips: HashSet::new(),
            locked_session: None,
            quarantine: HashSet::new(),
            quarantine_born: None,
            identity_probation: None,
            last_traffic: None,
            fallen_back: false,
            pending_socket: None,
        }
    }

    /// Accumulated flows of the current game, busiest first (for the diagnostic).
    pub fn accumulated(&self) -> Vec<FlowStat> {
        let mut flows: Vec<FlowStat> = self.flows.values().cloned().collect();
        flows.sort_by(|a, b| b.packets.cmp(&a.packets).then(a.key().cmp(&b.key())));
        flows
    }

    fn locked_endpoint(&self) -> Option<(String, u16)> {
        self.locked_session.as_ref().map(|(_, ip, port)| (ip.clone(), *port))
    }

    fn accumulate(&mut self, clean_window: &[FlowStat]) {
        merge_flows(&mut self.flows, clean_window);
        let accumulated: Vec<FlowStat> = self.flows.values().cloned().collect();
        self.locked_session = update_session_lock(
            self.locked_session.take(),
            &accumulated,
            self.connection.as_ref().map(|(_, _, local)| *local),
            &self.host_ips,
        );
    }

    /// 1. the socket of the locked identity is never a host candidate (the coordinator bursts at join);
    /// 2. the current game socket keeps the connection while it clears the floor itself;
    /// 3. the connection's host endpoint on another socket is the same game, adopted at once;
    /// 4. another floor-clearing socket must clear it again next window to be believed.
    fn pick_game_socket(&mut self, clean_window: &[FlowStat]) -> SocketPick {
        let connection_port = self.connection.as_ref().map(|(_, _, local)| *local);
        let identity_port = self
            .locked_session
            .as_ref()
            .map(|(port, _, _)| *port)
            .filter(|port| Some(*port) != connection_port);
        let candidates: Vec<FlowStat> = clean_window
            .iter()
            .filter(|f| Some(f.local_port) != identity_port)
            .cloned()
            .collect();
        let Some(loudest) = pick_server_flow(&candidates, MIN_SERVER_PACKETS).cloned() else {
            self.pending_socket = None;
            return SocketPick::None;
        };
        let Some(connection_port) = connection_port else {
            self.pending_socket = None;
            return SocketPick::Host(loudest);
        };
        if loudest.local_port == connection_port {
            self.pending_socket = None;
            return SocketPick::Host(loudest);
        }
        let on_current: Vec<FlowStat> = candidates
            .iter()
            .filter(|f| f.local_port == connection_port)
            .cloned()
            .collect();
        if let Some(current) = pick_server_flow(&on_current, MIN_SERVER_PACKETS) {
            self.pending_socket = None;
            return SocketPick::Host(current.clone());
        }
        if let Some((ip, port, _)) = &self.connection {
            if loudest.remote_ip == *ip && loudest.remote_port == *port {
                self.pending_socket = None;
                return SocketPick::Moved(loudest);
            }
        }
        if self.pending_socket == Some(loudest.local_port) {
            self.pending_socket = None;
            SocketPick::Host(loudest)
        } else {
            self.pending_socket = Some(loudest.local_port);
            SocketPick::Pending(loudest)
        }
    }

    /// Feeds one capture window at `now`.
    pub fn on_window(&mut self, window: &[FlowStat], now: Instant) -> WindowOutcome {
        if let Some(born) = self.quarantine_born {
            if now.saturating_duration_since(born) > QUARANTINE_TTL {
                self.quarantine.clear();
                self.quarantine_born = None;
                self.identity_probation = None;
            }
        }
        if let (Some(key), Some(born)) = (self.identity_probation.clone(), self.quarantine_born) {
            let settled = now.saturating_duration_since(born) >= IDENTITY_PROBATION;
            let still_talking = window.iter().any(|f| f.packets > 0 && f.matches(&key));
            if settled && still_talking {
                self.quarantine.remove(&key);
                self.identity_probation = None;
            }
        }

        let clean_window = drop_quarantined(window, &self.quarantine);
        let (host, moved) = match self.pick_game_socket(&clean_window) {
            SocketPick::Host(host) => (Some(host), false),
            SocketPick::Moved(host) => (Some(host), true),
            SocketPick::None => (None, false),
            SocketPick::Pending(host) => {
                if let Some((_, _, local_port)) = &self.connection {
                    if socket_alive(&clean_window, *local_port) {
                        self.last_traffic = Some(now);
                    }
                }
                return WindowOutcome::HostPending { host_ip: host.remote_ip, local_port: host.local_port };
            }
        };

        match host {
            Some(host) => {
                let event = match &self.connection {
                    None => {
                        self.connection = Some((host.remote_ip.clone(), host.remote_port, host.local_port));
                        GameEvent::Entered
                    }
                    Some((_, _, from)) if moved => {
                        let from = *from;
                        self.connection = Some((host.remote_ip.clone(), host.remote_port, host.local_port));
                        GameEvent::SocketMoved { from, to: host.local_port }
                    }
                    Some((ip, _, local_port)) if *local_port == host.local_port => {
                        let migrated = (*ip != host.remote_ip).then(|| ip.clone());
                        self.connection = Some((host.remote_ip.clone(), host.remote_port, host.local_port));
                        if self.fallen_back {
                            GameEvent::Resumed
                        } else if let Some(from) = migrated {
                            GameEvent::HostMigrated { from }
                        } else {
                            GameEvent::Steady
                        }
                    }
                    Some((_, _, old_local_port)) => {
                        // A new game socket: quarantine the dead socket's flows and the old identity, keep the rest
                        // (the next server's coordinator may already be in the old flows).
                        let old_local_port = *old_local_port;
                        self.quarantine = self
                            .flows
                            .keys()
                            .filter(|(local, _, _)| *local == old_local_port)
                            .cloned()
                            .collect();
                        if let Some(locked) = self.locked_session.take() {
                            self.quarantine.insert(locked.clone());
                            self.identity_probation = Some(locked);
                        }
                        self.quarantine_born = Some(now);
                        self.flows.clear();
                        // host_ips is kept: the previous game's host keeps talking on other sockets for a while, and a
                        // host address is never a coordinator anyway (field log 2026-12-17).
                        self.connection = Some((host.remote_ip.clone(), host.remote_port, host.local_port));
                        GameEvent::NewGame { local_port: host.local_port }
                    }
                };
                self.host_ips.insert(host.remote_ip.clone());
                self.fallen_back = false;
                self.last_traffic = Some(now);
                let clean_window = drop_quarantined(&clean_window, &self.quarantine);
                self.accumulate(&clean_window);
                WindowOutcome::InGame { host_ip: host.remote_ip, session: self.locked_endpoint(), event }
            }
            None => {
                let Some((_, _, local_port)) = &self.connection else {
                    return WindowOutcome::Menu;
                };
                if self.fallen_back {
                    return WindowOutcome::Menu;
                }
                if socket_alive(&clean_window, *local_port) {
                    self.last_traffic = Some(now);
                }
                let silent_for = self
                    .last_traffic
                    .map(|last| now.saturating_duration_since(last))
                    .unwrap_or_default();
                if silent_for > SERVER_LOST_GRACE {
                    self.fallen_back = true;
                    WindowOutcome::FellBack
                } else {
                    // The coordinator drips a packet every few seconds: host-silent windows still count.
                    self.accumulate(&clean_window);
                    WindowOutcome::Holding { session: self.locked_endpoint() }
                }
            }
        }
    }

    /// The game runs but enumerated no UDP port this cycle.
    pub fn on_socketless(&mut self, now: Instant) -> SocketlessOutcome {
        if self.connection.is_none() {
            return SocketlessOutcome::Launching;
        }
        if self.fallen_back {
            return SocketlessOutcome::Away;
        }
        let silent_for = self
            .last_traffic
            .map(|last| now.saturating_duration_since(last))
            .unwrap_or_default();
        if silent_for > SERVER_LOST_GRACE {
            self.fallen_back = true;
            SocketlessOutcome::FellBack
        } else {
            SocketlessOutcome::Holding
        }
    }

    /// The game process is gone: forget everything.
    pub fn on_game_closed(&mut self) {
        *self = Self::new();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flow(local_port: u16, ip: &str, port: u16, packets: u32, inbound: u32, outbound: u32) -> FlowStat {
        FlowStat {
            local_port,
            remote_ip: ip.into(),
            remote_port: port,
            packets,
            bytes: u64::from(packets) * 76,
            inbound,
            outbound,
            plausible: crate::flows::is_plausible_sot_port(port),
            windows: 1,
        }
    }

    const HOST: (u16, &str, u16) = (61390, "51.103.45.67", 30970);
    const COORD: (u16, &str, u16) = (51485, "20.33.49.115", 31260);

    fn host(packets: u32) -> FlowStat {
        flow(HOST.0, HOST.1, HOST.2, packets, packets / 2, packets - packets / 2)
    }

    fn coord(inbound: u32, outbound: u32) -> FlowStat {
        flow(COORD.0, COORD.1, COORD.2, inbound + outbound, inbound, outbound)
    }

    fn session(outcome: &WindowOutcome) -> Option<(String, u16)> {
        match outcome {
            WindowOutcome::InGame { session, .. } | WindowOutcome::Holding { session } => session.clone(),
            _ => None,
        }
    }

    #[test]
    fn coordinator_is_resolved_across_windows() {
        let mut state = DetectionState::new();
        let t = Instant::now();
        let first = state.on_window(&[host(180), coord(1, 0)], t);
        assert!(matches!(first, WindowOutcome::InGame { event: GameEvent::Entered, session: None, .. }));
        state.on_window(&[host(180), coord(0, 1)], t + Duration::from_secs(3));
        let third = state.on_window(&[host(180), coord(1, 0)], t + Duration::from_secs(6));
        assert_eq!(session(&third), Some((COORD.1.into(), COORD.2)));
    }

    #[test]
    fn the_host_is_never_the_identity() {
        let mut state = DetectionState::new();
        let t = Instant::now();
        for i in 0..5 {
            let outcome = state.on_window(&[host(180)], t + Duration::from_secs(3 * i));
            assert_eq!(session(&outcome), None);
        }
    }

    #[test]
    fn menu_without_traffic() {
        let mut state = DetectionState::new();
        assert_eq!(state.on_window(&[], Instant::now()), WindowOutcome::Menu);
    }

    #[test]
    fn a_coordinator_burst_is_not_a_new_game() {
        let mut state = DetectionState::new();
        let t = Instant::now();
        for i in 0..3 {
            state.on_window(&[host(180), coord(1, 1)], t + Duration::from_secs(3 * i));
        }
        // The coordinator clears the host floor once: its socket holds the identity, so it is not even pending.
        let burst = state.on_window(&[host(180), coord(20, 20)], t + Duration::from_secs(9));
        assert!(matches!(burst, WindowOutcome::InGame { event: GameEvent::Steady, .. }));
        assert_eq!(session(&burst), Some((COORD.1.into(), COORD.2)));
    }

    #[test]
    fn a_new_socket_needs_two_windows_and_resets_the_identity() {
        let mut state = DetectionState::new();
        let t = Instant::now();
        for i in 0..3 {
            state.on_window(&[host(180), coord(1, 1)], t + Duration::from_secs(3 * i));
        }
        let new_host = flow(62000, "51.103.99.1", 30500, 200, 100, 100);
        let new_coord = flow(51485, "20.40.1.2", 32000, 2, 1, 1);
        let once = state.on_window(&[new_host.clone(), new_coord.clone()], t + Duration::from_secs(10));
        assert!(matches!(once, WindowOutcome::HostPending { local_port: 62000, .. }));
        let twice = state.on_window(&[new_host.clone(), new_coord.clone()], t + Duration::from_secs(13));
        assert!(matches!(twice, WindowOutcome::InGame { event: GameEvent::NewGame { local_port: 62000 }, .. }));
        let later = state.on_window(&[new_host, new_coord], t + Duration::from_secs(16));
        assert_eq!(session(&later), Some(("20.40.1.2".into(), 32000)));
    }

    #[test]
    fn host_migration_keeps_the_identity() {
        let mut state = DetectionState::new();
        let t = Instant::now();
        for i in 0..3 {
            state.on_window(&[host(180), coord(1, 1)], t + Duration::from_secs(3 * i));
        }
        let moved = flow(HOST.0, "51.103.10.10", 30971, 180, 90, 90);
        let outcome = state.on_window(&[moved], t + Duration::from_secs(9));
        assert!(matches!(outcome, WindowOutcome::InGame { event: GameEvent::HostMigrated { .. }, .. }));
        assert_eq!(session(&outcome), Some((COORD.1.into(), COORD.2)));
    }

    #[test]
    fn silence_falls_back_then_resumes_with_the_same_identity() {
        let mut state = DetectionState::new();
        let t = Instant::now();
        for i in 0..3 {
            state.on_window(&[host(180), coord(1, 1)], t + Duration::from_secs(3 * i));
        }
        assert!(matches!(state.on_window(&[], t + Duration::from_secs(12)), WindowOutcome::Holding { .. }));
        assert_eq!(state.on_window(&[], t + Duration::from_secs(22)), WindowOutcome::FellBack);
        assert_eq!(state.on_window(&[], t + Duration::from_secs(25)), WindowOutcome::Menu);
        let back = state.on_window(&[host(180)], t + Duration::from_secs(28));
        assert!(matches!(back, WindowOutcome::InGame { event: GameEvent::Resumed, .. }));
        assert_eq!(session(&back), Some((COORD.1.into(), COORD.2)));
    }

    #[test]
    fn a_whisper_on_the_game_socket_keeps_the_game_alive() {
        let mut state = DetectionState::new();
        let t = Instant::now();
        state.on_window(&[host(180)], t);
        for i in 1..10 {
            let outcome = state.on_window(&[host(3)], t + Duration::from_secs(3 * i));
            assert!(matches!(outcome, WindowOutcome::Holding { .. }), "window {i}: {outcome:?}");
        }
    }

    #[test]
    fn receive_only_capture_still_resolves() {
        let mut state = DetectionState::new();
        let t = Instant::now();
        let rx_host = flow(HOST.0, HOST.1, HOST.2, 90, 90, 0);
        let mut last = WindowOutcome::Menu;
        for i in 0..3 {
            last = state.on_window(&[rx_host.clone(), coord(1, 0)], t + Duration::from_secs(3 * i));
        }
        assert_eq!(session(&last), Some((COORD.1.into(), COORD.2)));
    }

    /// Field log 2026-12-17: the game moved its host flow (same remote ip:port) to another local socket. The young flow
    /// was locked as the identity, then barred from being the game socket, and the player fell back to the menu.
    #[test]
    fn a_host_moving_to_another_socket_keeps_the_game_and_the_identity() {
        let mut state = DetectionState::new();
        let t = Instant::now();
        for i in 0..20 {
            state.on_window(&[host(120), coord(1, 1)], t + Duration::from_secs(3 * i));
        }
        let moved = flow(50669, HOST.1, HOST.2, 120, 60, 60);
        for i in 20..30 {
            let outcome = state.on_window(&[moved.clone()], t + Duration::from_secs(3 * i));
            assert!(matches!(outcome, WindowOutcome::InGame { .. }), "window {i}: {outcome:?}");
            assert_eq!(session(&outcome), Some((COORD.1.into(), COORD.2)), "window {i}");
            if i == 20 {
                assert!(matches!(outcome, WindowOutcome::InGame { event: GameEvent::SocketMoved { from: 61390, to: 50669 }, .. }));
            }
        }
    }

    /// Field log 2026-12-17: a sparse flow to the host address (other port, other socket) became the identity.
    #[test]
    fn a_flow_to_the_host_address_is_never_the_identity() {
        let mut state = DetectionState::new();
        let t = Instant::now();
        let mut last = WindowOutcome::Menu;
        for i in 0..6 {
            let to_host_ip = flow(57931, HOST.1, 31339, 2, 1, 1);
            last = state.on_window(&[host(120), to_host_ip], t + Duration::from_secs(3 * i));
        }
        assert_eq!(session(&last), None);
    }

    /// Field log 2026-12-17: after a server change, the PREVIOUS host endpoint was locked as the new identity.
    #[test]
    fn the_previous_host_is_never_the_new_identity() {
        let mut state = DetectionState::new();
        let t = Instant::now();
        for i in 0..5 {
            state.on_window(&[host(120), coord(1, 1)], t + Duration::from_secs(3 * i));
        }
        let new_host = flow(55918, "20.19.166.251", 30500, 120, 60, 60);
        let old_host_elsewhere = flow(62000, HOST.1, HOST.2, 4, 2, 2);
        let mut last = WindowOutcome::Menu;
        for i in 5..12 {
            last = state.on_window(&[new_host.clone(), old_host_elsewhere.clone()], t + Duration::from_secs(3 * i));
        }
        assert_ne!(session(&last).map(|(ip, _)| ip), Some(HOST.1.to_string()));
    }

    /// Matchmaking probes: a burst to another server in one window must not beat the regular coordinator.
    #[test]
    fn a_one_window_burst_is_not_the_identity() {
        let mut state = DetectionState::new();
        let t = Instant::now();
        let probe = flow(57940, "20.157.22.132", 31426, 12, 6, 6);
        let first = state.on_window(&[host(120), probe], t);
        assert_eq!(session(&first), None);
        let mut last = WindowOutcome::Menu;
        for i in 1..4 {
            last = state.on_window(&[host(120), coord(1, 1)], t + Duration::from_secs(3 * i));
        }
        assert_eq!(session(&last), Some((COORD.1.into(), COORD.2)));
    }

    #[test]
    fn socketless_game_is_launching_until_connected() {
        let mut state = DetectionState::new();
        assert_eq!(state.on_socketless(Instant::now()), SocketlessOutcome::Launching);
    }
}
