use serde::{Deserialize, Serialize};
use std::net::SocketAddr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NatType {
    Unknown,
    OpenInternet,
    /// Cone NAT (Full / Restricted / Port-Restricted) — UDP hole punching succeeds reliably!
    EasyCone,
    /// Symmetric NAT (common on cellular 4G/5G or strict corporate firewalls) — requires port prediction or relay.
    HardSymmetric,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CandidateKind {
    LanV4,
    LanV6,
    WanV6,
    StunV4,
    PredictedV4,
    Relay,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointCandidate {
    pub kind: CandidateKind,
    pub addr: SocketAddr,
    pub priority: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostCapabilities {
    pub gpu_name: String,
    pub supports_nvenc: bool,
    pub supports_hevc_10bit: bool,
    pub supports_chroma_444: bool,
    pub max_width: u16,
    pub max_height: u16,
    pub max_fps: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostRecord {
    pub peer_id: String,
    pub display_name: String,
    pub os: String,
    pub online: bool,
    pub nat_type: NatType,
    pub capabilities: HostCapabilities,
    pub candidates: Vec<EndpointCandidate>,
}

/// Messages sent from Host or Client to the Signaling Server over WebSocket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ClientToSignal {
    Authenticate {
        account_token: String,
        peer_id: String,
        display_name: String,
        is_host: bool,
    },
    PublishHost {
        record: HostRecord,
    },
    ListHosts,
    RequestSession {
        target_host_id: String,
        client_nat: NatType,
        client_candidates: Vec<EndpointCandidate>,
    },
    AcceptSession {
        session_id: u32,
        target_client_id: String,
        host_nat: NatType,
        host_candidates: Vec<EndpointCandidate>,
    },
    RequestRelay {
        session_id: u32,
        peer_id: String,
    },
    Heartbeat,
}

/// Messages sent from the Signaling Server back to Host or Client.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum SignalToClient {
    Authenticated {
        peer_id: String,
        relay_addr: Option<SocketAddr>,
    },
    Error {
        message: String,
    },
    HostList {
        hosts: Vec<HostRecord>,
    },
    IncomingSession {
        session_id: u32,
        client_peer_id: String,
        client_name: String,
        client_nat: NatType,
        client_candidates: Vec<EndpointCandidate>,
    },
    SessionReady {
        session_id: u32,
        host_peer_id: String,
        host_nat: NatType,
        host_candidates: Vec<EndpointCandidate>,
        relay_addr: Option<SocketAddr>,
    },
    RelayAllocated {
        session_id: u32,
        relay_addr: SocketAddr,
    },
    Pong,
}
