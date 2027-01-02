//! The road between two of the user's devices: one encrypted QUIC connection (iroh).
//! It tries the direct way through both home routers, falls back to a relay that cannot
//! read anything, and keeps going when the laptop changes Wi-Fi.

use anyhow::{anyhow, bail, ensure, Context, Result};
use iroh::endpoint::{
    presets, Accepting, Connection, ConnectionError, Controller, ControllerFactory, ControllerMetrics, QuicTransportConfig,
    RecvStream, RelayMode, RttEstimator, SendStream,
};
use iroh::{Endpoint, EndpointAddr, SecretKey, TransportAddr};
use noq_proto::congestion::CubicConfig;
use rustsec_protocol::account::{Account, DeviceId};
use std::fmt;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Mutex, Semaphore};
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::directory::Directory;
use crate::lan;
use crate::pace::Pace;

pub const ALPN: &[u8] = b"rustsec/2";
const LOGIN_TIME: Duration = Duration::from_secs(5);

/// Separate queues inside the connection, most urgent first. One lane never waits for another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Lane {
    Control = 0,
    Video = 1,
    Clipboard = 2,
    Tiles = 3,
}

const LANES: [Lane; 4] = [Lane::Control, Lane::Video, Lane::Clipboard, Lane::Tiles];

impl Lane {
    /// Largest message accepted from the other side, so a broken peer cannot fill the memory.
    fn limit(self) -> usize {
        match self {
            Lane::Control => 1 << 20,
            Lane::Video | Lane::Tiles => 32 << 20,
            Lane::Clipboard => 64 << 20,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// Reliable and in order within its lane.
    Message(Lane, Vec<u8>),
    /// Fastest, but may be lost or arrive out of order.
    Datagram(Vec<u8>),
}

#[derive(Debug, Clone)]
pub enum Reach {
    /// Reachable from anywhere: n0's public servers introduce the two devices and, when no
    /// direct way exists, pass the encrypted traffic on.
    Internet,
    /// Only by address, without any outside server.
    ThisNetwork,
    #[cfg(test)]
    Box(crate::line_in_a_box::Plug, iroh::address_lookup::memory::MemoryLookup),
    /// As if no direct way existed.
    #[cfg(test)]
    OnlyRelay,
}

/// Congestion control for live pictures. QUIC's usual ones slow down on every lost packet, which
/// on Wi-Fi turns 3 % loss into half a second of delay. Here the host sets the speed itself, from
/// how late the pictures arrive (see [`crate::pace`]).
#[derive(Debug, Clone)]
struct Live {
    speed: Arc<AtomicU64>,
    /// See [`Host::packets`].
    packets: Arc<std::sync::Mutex<Vec<(Instant, Duration)>>>,
    rtt: f64,
}

impl ControllerFactory for Live {
    fn build(self: Arc<Self>, _: Instant, _: u16) -> Box<dyn Controller> {
        self.clone_box()
    }
}

impl Controller for Live {
    fn on_ack(&mut self, now: Instant, sent: Instant, bytes: u64, _: u64, _: bool, rtt: &RttEstimator) {
        self.rtt = rtt.get().as_secs_f64();
        // Small ones may only test another way, or are answered late.
        if bytes > 1000 {
            let mut packets = self.packets.lock().unwrap();
            if packets.len() == 10_000 {
                packets.clear(); // nobody asks
            }
            packets.push((sent, now - sent));
        }
    }
    fn on_congestion_event(&mut self, _: Instant, _: Instant, _: bool, _: bool, _: u64, _: u64) {}
    fn on_mtu_update(&mut self, _: u16) {}
    fn window(&self) -> u64 {
        ((self.speed.load(Relaxed) as f64 * (self.rtt + 0.05)) as u64).max(self.initial_window())
    }
    fn metrics(&self) -> ControllerMetrics {
        let mut m = ControllerMetrics::default();
        m.congestion_window = self.window();
        m.pacing_rate = Some(self.speed.load(Relaxed));
        m
    }
    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(self.clone())
    }
    fn initial_window(&self) -> u64 {
        64_000
    }
    fn into_any(self: Box<Self>) -> Box<dyn std::any::Any> {
        self
    }
}

async fn endpoint(reach: Reach, key: SecretKey, port: u16, control: Arc<dyn ControllerFactory + Send + Sync>) -> Result<Endpoint> {
    let transport = QuicTransportConfig::builder()
        .max_concurrent_uni_streams((LANES.len() as u32).into())
        .stream_receive_window((8u32 << 20).into())
        // Room for a whole clipboard picture, so it never blocks the keys written after it.
        .send_window(128 << 20)
        .keep_alive_interval(Duration::from_secs(2))
        .max_idle_timeout(Some(Duration::from_secs(10).try_into()?))
        .congestion_controller_factory(control)
        .build();
    let builder = || {
        match &reach {
            #[cfg(test)]
            Reach::Box(plug, known) => Endpoint::builder(presets::Minimal)
                .relay_mode(RelayMode::Disabled)
                .clear_ip_transports()
                .add_custom_transport(Arc::new(plug.clone()))
                .address_lookup(known.clone()),
            #[cfg(test)]
            Reach::OnlyRelay => Endpoint::builder(presets::N0).clear_ip_transports(),
            Reach::Internet => Endpoint::builder(presets::N0),
            Reach::ThisNetwork => Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled),
        }
        .secret_key(key.clone())
        .alpns(vec![ALPN.to_vec()])
        .transport_config(transport.clone())
    };
    if port != 0 {
        // The usual port has a firewall rule and keeps the router's answer stable. The last session
        // may hold it for a moment; when another program has it, any other port works too.
        for _ in 0..20 {
            if let Ok(ep) = builder().bind_addr(SocketAddr::from(([0, 0, 0, 0], port)))?.bind().await {
                return Ok(ep);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    Ok(builder().bind().await?)
}

/// A PC that shares its screen. Dropping it takes the PC off the network.
pub struct Host {
    endpoint: Endpoint,
    account: Account,
    device: DeviceId,
    speed: Arc<AtomicU64>,
    packets: Arc<std::sync::Mutex<Vec<(Instant, Duration)>>>,
    links: mpsc::Receiver<Link>,
    tasks: JoinSet<()>,
}

impl Host {
    pub async fn bind(account: Account, device: &DeviceId, port: u16, reach: Reach) -> Result<Self> {
        let speed = Arc::new(AtomicU64::new(10_000_000 / 8 * 5));
        let packets = Arc::default();
        let control = Arc::new(Live { speed: speed.clone(), packets: Arc::clone(&packets), rtt: 0.1 });
        let key = SecretKey::from_bytes(&account.host_key(device));
        let endpoint = endpoint(reach, key, port, control).await?;
        let (tx, links) = mpsc::channel(4);
        let mut tasks = JoinSet::new();
        let (ep, login) = (endpoint.clone(), account.clone());
        tasks.spawn(async move {
            let waiting = Arc::new(Semaphore::new(16));
            while let Some(incoming) = ep.accept().await {
                let Ok(permit) = waiting.clone().try_acquire_owned() else {
                    incoming.refuse();
                    continue;
                };
                // Late answers to the PC's own questions about its address end up here, too.
                let Ok(visitor) = incoming.accept() else { continue };
                let (login, tx) = (login.clone(), tx.clone());
                tokio::spawn(async move {
                    match timeout(LOGIN_TIME, check_login(visitor, &login)).await {
                        Ok(Ok(link)) => drop(tx.send(link).await),
                        Ok(Err(e)) => tracing::warn!("refused a connection: {e:#}"),
                        Err(_) => tracing::warn!("refused a connection: no login in time"),
                    }
                    drop(permit);
                });
            }
        });
        Ok(Self { endpoint, account, device: *device, speed, packets, links, tasks })
    }

    /// Makes the PC easy to find: calls out on the home network and keeps it on the user's list.
    pub fn announce(&mut self, name: &str) -> Result<()> {
        let (account, id, name, port) = (self.account.clone(), self.device, name.to_string(), self.port());
        let directory = Directory::new(&self.endpoint, account.clone())?;
        let listed = name.clone();
        self.tasks.spawn(async move {
            loop {
                let wait = match directory.add(&id, &listed).await {
                    Ok(()) => 300,
                    Err(e) => {
                        tracing::warn!("could not update the PC list: {e:#}");
                        30
                    }
                };
                tokio::time::sleep(Duration::from_secs(wait)).await;
            }
        });
        self.tasks.spawn(async move {
            if let Err(e) = lan::announce(account, id, name, port).await {
                tracing::warn!("no announcement on the home network: {e:#}");
            }
        });
        Ok(())
    }

    /// How fast packets leave: well above what is being sent, so a picture is not spread out over
    /// time, but less so once the line has shown its limit.
    pub fn pace(&self, pace: &Pace) {
        let times = if pace.limited() { 2.5 } else { 5.0 };
        self.speed.store((pace.target_kbps() as f64 * 125.0 * times) as u64, Relaxed);
    }

    /// The packets that were answered since the last call: when each left, and its round trip. Whole
    /// pictures take longer, because the line needs time for each of their packets.
    pub fn packets(&self) -> Vec<(Instant, Duration)> {
        std::mem::take(&mut self.packets.lock().unwrap())
    }

    pub fn port(&self) -> u16 {
        self.endpoint.bound_sockets().first().map_or(0, |a| a.port())
    }

    /// The next device that proved it knows the login. Everyone else is turned away unseen.
    pub async fn accept(&mut self) -> Option<Link> {
        self.links.recv().await
    }

    pub async fn close(self) {
        self.endpoint.close().await;
    }
}

fn channel_id(conn: &Connection) -> Result<[u8; 32]> {
    let mut id = [0; 32];
    conn.export_keying_material(&mut id, b"rustsec login", b"").map_err(|_| anyhow!("no channel id"))?;
    Ok(id)
}

/// Dropping the connection on any error hangs up, so a refused device learns nothing.
async fn check_login(visitor: Accepting, account: &Account) -> Result<Link> {
    let conn = visitor.await?;
    let mut control = conn.accept_uni().await?;
    let mut hello = [0; 33];
    control.read_exact(&mut hello).await?;
    let proof = blake3::Hash::from_slice(&hello[1..])?;
    if hello[0] != Lane::Control as u8 || proof != account.proof(&channel_id(&conn)?) {
        bail!("wrong login");
    }
    let answer = open_lane(&conn, Lane::Control).await?;
    Ok(Link::new(conn, answer, control))
}

/// The device the user sits at.
pub struct Client {
    endpoint: Endpoint,
    pub(crate) account: Account,
    reach: Reach,
}

impl Client {
    pub async fn new(account: Account, reach: Reach) -> Result<Self> {
        // Not BBR: it takes the little that leaves this side for all that the line can carry, and
        // then the mouse and the receipts have to wait.
        let control = Arc::new(CubicConfig::default());
        Ok(Self { endpoint: endpoint(reach.clone(), SecretKey::generate(), 0, control).await?, account, reach })
    }

    pub fn directory(&self) -> Result<Directory> {
        ensure!(!matches!(self.reach, Reach::ThisNetwork), "the list of PCs is on the internet");
        Directory::new(&self.endpoint, self.account.clone())
    }

    /// `near` are addresses already known from the home network; the rest is looked up.
    pub async fn connect(&self, device: &DeviceId, near: &[SocketAddr]) -> Result<Link> {
        let pc = SecretKey::from_bytes(&self.account.host_key(device)).public();
        let addr = near.iter().fold(EndpointAddr::new(pc), |a, ip| a.with_ip_addr(*ip));
        let conn = self.endpoint.connect(addr, ALPN).await.context("the PC did not answer")?;
        let mut control = open_lane(&conn, Lane::Control).await?;
        control.write_all(self.account.proof(&channel_id(&conn)?).as_bytes()).await?;
        let mut answer = timeout(LOGIN_TIME, conn.accept_uni()).await.context("no answer to the login")??;
        answer.read_exact(&mut [0; 1]).await?;
        Ok(Link::new(conn, control, answer))
    }

    /// Phones have to say so. A PC notices by itself.
    pub async fn network_changed(&self) {
        self.endpoint.network_change().await;
    }

    pub async fn close(&self) {
        self.endpoint.close().await;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    SameNetwork,
    Internet,
    Relay,
}

impl fmt::Display for Route {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Route::SameNetwork => "Same network",
            Route::Internet => "Direct over the internet",
            Route::Relay => "Over a relay",
        })
    }
}

#[derive(Debug, Clone)]
pub struct PathInfo {
    pub route: Route,
    pub remote: String,
    pub rtt: Duration,
    /// These three count from the moment this way was found.
    pub received_bytes: u64,
    pub sent_packets: u64,
    pub lost_packets: u64,
}

/// An open connection. Dropping it hangs up.
pub struct Link {
    pub tx: Arc<LinkTx>,
    events: mpsc::Receiver<Event>,
}

/// The sending half, shared by the threads that produce pictures, sound and input.
pub struct LinkTx {
    conn: Connection,
    lanes: [Mutex<Option<SendStream>>; LANES.len()],
}

/// Closing twice would replace what the other side said.
fn hang_up(conn: &Connection, code: u32, reason: &str) {
    if conn.close_reason().is_none() {
        conn.close(code.into(), reason.as_bytes());
    }
}

async fn open_lane(conn: &Connection, lane: Lane) -> Result<SendStream> {
    let mut stream = conn.open_uni().await?;
    stream.set_priority(-(lane as i32))?;
    stream.write_all(&[lane as u8]).await?;
    Ok(stream)
}

async fn read_lane(mut stream: RecvStream, lane: Option<Lane>, events: mpsc::Sender<Event>) -> Result<()> {
    let lane = match lane {
        Some(lane) => lane,
        None => {
            let mut kind = [0; 1];
            stream.read_exact(&mut kind).await?;
            *LANES.get(kind[0] as usize).context("unknown lane")?
        }
    };
    loop {
        let mut len = [0; 4];
        stream.read_exact(&mut len).await?;
        let len = u32::from_be_bytes(len) as usize;
        if len > lane.limit() {
            bail!("a {len}-byte message is too large for {lane:?}");
        }
        let mut message = vec![0; len];
        stream.read_exact(&mut message).await?;
        events.send(Event::Message(lane, message)).await?;
    }
}

impl Link {
    fn new(conn: Connection, control_out: SendStream, control_in: RecvStream) -> Self {
        let (tx, events) = mpsc::channel(64);
        let (streams, lane_tx) = (conn.clone(), tx.clone());
        tokio::spawn(async move {
            let mut next = Some((control_in, Some(Lane::Control)));
            while let Some((stream, lane)) = next {
                let (conn, tx) = (streams.clone(), lane_tx.clone());
                tokio::spawn(async move {
                    // Lanes stay open for the whole session, so any end means the connection is over.
                    if let Err(e) = read_lane(stream, lane, tx).await {
                        hang_up(&conn, 2, &e.to_string());
                    }
                });
                next = streams.accept_uni().await.ok().map(|s| (s, None));
            }
        });
        let datagrams = conn.clone();
        tokio::spawn(async move {
            while let Ok(data) = datagrams.read_datagram().await {
                if tx.send(Event::Datagram(data.to_vec())).await.is_err() {
                    break;
                }
            }
        });
        let lanes = [Mutex::new(Some(control_out)), Mutex::default(), Mutex::default(), Mutex::default()];
        Self { tx: Arc::new(LinkTx { conn, lanes }), events }
    }

    /// `None` once the connection is over.
    pub async fn recv(&mut self) -> Option<Event> {
        self.events.recv().await
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.tx.close("");
    }
}

impl LinkTx {
    /// Queues one message, given in pieces. Never cancel this half-way: the lane would break.
    pub async fn send(&self, lane: Lane, parts: &[&[u8]]) -> Result<()> {
        let len = parts.iter().map(|p| p.len()).sum::<usize>();
        ensure!(len <= lane.limit(), "a {len}-byte message is too large for {lane:?}");
        let mut message = Vec::with_capacity(4 + len);
        message.extend((len as u32).to_be_bytes());
        parts.iter().for_each(|p| message.extend_from_slice(p));
        let mut slot = self.lanes[lane as usize].lock().await;
        if slot.is_none() {
            *slot = Some(open_lane(&self.conn, lane).await?);
        }
        let stream = slot.as_mut().expect("opened above");
        Ok(stream.write_chunk(message.into()).await?)
    }

    pub fn send_datagram(&self, data: Vec<u8>) {
        // A lost datagram is normal; a dead connection shows up in `recv`.
        let _ = self.conn.send_datagram(data.into());
    }

    pub fn close(&self, reason: &str) {
        hang_up(&self.conn, 0, reason);
    }

    /// What the other side said when it hung up on purpose. A broken line says nothing, and is worth
    /// another try.
    pub fn goodbye(&self) -> Option<String> {
        match self.conn.close_reason()? {
            ConnectionError::ApplicationClosed(c) if c.error_code == 0u32.into() && !c.reason.is_empty() => {
                Some(String::from_utf8_lossy(&c.reason).into_owned())
            }
            _ => None,
        }
    }

    /// Why the connection ended, once it has.
    pub fn end(&self) -> Option<String> {
        self.conn.close_reason().map(|r| r.to_string())
    }

    /// The way the traffic takes right now.
    pub fn path(&self) -> Option<PathInfo> {
        let paths = self.conn.paths();
        let path = paths.iter().find(|p| p.is_selected())?;
        let (route, remote) = match path.remote_addr() {
            TransportAddr::Ip(ip) => (if is_home(ip) { Route::SameNetwork } else { Route::Internet }, ip.to_string()),
            other => (Route::Relay, other.to_string()),
        };
        let stats = path.stats();
        let (received_bytes, sent_packets, lost_packets) = (stats.udp_rx.bytes, stats.sent_packets, stats.lost_packets);
        Some(PathInfo { route, remote, rtt: path.rtt(), received_bytes, sent_packets, lost_packets })
    }
}

fn is_home(addr: &SocketAddr) -> bool {
    match addr.ip() {
        std::net::IpAddr::V4(ip) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
        std::net::IpAddr::V6(ip) => ip.is_loopback() || ip.is_unicast_link_local() || ip.is_unique_local(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PC: DeviceId = [7; 16];

    async fn host(secret: &str) -> (Host, SocketAddr) {
        let host = Host::bind(Account::from_secret(secret), &PC, 0, Reach::ThisNetwork).await.unwrap();
        let near = SocketAddr::from(([127, 0, 0, 1], host.port()));
        (host, near)
    }

    async fn pair() -> (Host, Client, Link, Link) {
        let (mut host, near) = host("mine").await;
        let client = Client::new(Account::from_secret("mine"), Reach::ThisNetwork).await.unwrap();
        let near = [near];
        let (a, b) = tokio::join!(client.connect(&PC, &near), host.accept());
        (host, client, a.unwrap(), b.unwrap())
    }

    /// Someone who learned the PC's public address and key, but not the login.
    async fn stranger(near: SocketAddr, proof: impl FnOnce([u8; 32]) -> Vec<u8>) -> iroh::endpoint::Connection {
        let ep = Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled).bind().await.unwrap();
        let pc = SecretKey::from_bytes(&Account::from_secret("mine").host_key(&PC)).public();
        let conn = ep.connect(EndpointAddr::new(pc).with_ip_addr(near), ALPN).await.unwrap();
        let mut channel = [0; 32];
        conn.export_keying_material(&mut channel, b"rustsec login", b"").unwrap();
        let mut s = conn.open_uni().await.unwrap();
        s.write_all(&proof(channel)).await.unwrap();
        s.write_all(&[0, 0, 0, 1, 9]).await.unwrap();
        std::mem::forget((ep, s)); // stays connected until the host ends it
        conn
    }

    #[tokio::test]
    async fn same_login_connects_and_keys_arrive_in_order() {
        let (_h, _c, client, mut host) = pair().await;
        for i in 0..500u32 {
            client.tx.send(Lane::Control, &[&i.to_be_bytes()]).await.unwrap();
        }
        for i in 0..500u32 {
            assert_eq!(host.recv().await, Some(Event::Message(Lane::Control, i.to_be_bytes().to_vec())));
        }
        host.tx.send(Lane::Video, &[b"head", b"picture"]).await.unwrap();
        let mut client = client;
        assert_eq!(client.recv().await, Some(Event::Message(Lane::Video, b"headpicture".to_vec())));
        client.tx.send_datagram(b"move".to_vec());
        assert_eq!(host.recv().await, Some(Event::Datagram(b"move".to_vec())));
        assert_eq!(client.tx.path().unwrap().route, Route::SameNetwork);
    }

    #[tokio::test]
    async fn without_the_login_nothing_gets_in() {
        let (mut host, near) = host("mine").await;
        let other = Client::new(Account::from_secret("other"), Reach::ThisNetwork).await.unwrap();
        assert!(other.connect(&PC, &[near]).await.is_err(), "another account must not even find the PC");

        let guess = stranger(near, |_| [&[0u8][..], &[1; 32]].concat()).await;
        let replayed = stranger(near, |_| {
            [&[0u8][..], Account::from_secret("mine").proof(&[5; 32]).as_bytes()].concat()
        })
        .await;
        assert!(timeout(Duration::from_secs(1), host.accept()).await.is_err(), "a stranger got in");
        assert!(guess.close_reason().is_some() && replayed.close_reason().is_some());

        // Control: the same raw client with the right proof does get in, so the checks above mean something.
        let _owner = stranger(near, |channel| {
            [&[0u8][..], Account::from_secret("mine").proof(&channel).as_bytes()].concat()
        })
        .await;
        let mut link = timeout(Duration::from_secs(1), host.accept()).await.unwrap().unwrap();
        assert_eq!(link.recv().await, Some(Event::Message(Lane::Control, vec![9])));
    }

    #[tokio::test]
    async fn silent_strangers_do_not_hold_up_the_owner() {
        let (mut host, near) = host("mine").await;
        for _ in 0..3 {
            stranger(near, |_| vec![0]).await;
        }
        let client = Client::new(Account::from_secret("mine"), Reach::ThisNetwork).await.unwrap();
        let start = Instant::now();
        let near = [near];
        let (link, accepted) = tokio::join!(client.connect(&PC, &near), host.accept());
        assert!(link.is_ok() && accepted.is_some());
        assert!(start.elapsed() < Duration::from_secs(2), "waited {:?}", start.elapsed());
    }

    #[tokio::test]
    async fn keys_overtake_a_large_clipboard_that_still_arrives_whole() {
        let (_h, _c, client, mut host) = pair().await;
        let image: Vec<u8> = (0..20_000_000u32).map(|i| (i * 7 / 3) as u8).collect();
        client.tx.send(Lane::Clipboard, &[&image]).await.unwrap();
        client.tx.send(Lane::Control, &[b"key"]).await.unwrap();
        assert_eq!(host.recv().await, Some(Event::Message(Lane::Control, b"key".to_vec())));
        assert!(host.recv().await == Some(Event::Message(Lane::Clipboard, image)));
    }

    #[tokio::test]
    async fn sharing_again_keeps_the_port_if_nobody_else_has_it() {
        let (old, _client, _laptop, link) = pair().await;
        let port = old.port();
        old.close().await;
        // The last session takes a moment to end.
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            drop(link);
        });
        let again = Host::bind(Account::from_secret("mine"), &PC, port, Reach::ThisNetwork).await.unwrap();
        assert_eq!(again.port(), port);
        let other = std::net::UdpSocket::bind("0.0.0.0:0").unwrap().local_addr().unwrap().port();
        let _holds_it = std::net::UdpSocket::bind(("0.0.0.0", other)).unwrap();
        let elsewhere = Host::bind(Account::from_secret("mine"), &PC, other, Reach::ThisNetwork).await.unwrap();
        assert_ne!(elsewhere.port(), other);
    }

    #[tokio::test]
    async fn dropping_the_host_frees_its_port() {
        let (host, near) = host("mine").await;
        drop(host);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(std::net::UdpSocket::bind(("0.0.0.0", near.port())).is_ok());
    }

    #[tokio::test]
    async fn a_message_that_is_too_large_does_not_end_the_connection() {
        let (_h, _c, client, mut host) = pair().await;
        assert!(client.tx.send(Lane::Control, &[&vec![0; 1 << 20], b"!"]).await.is_err());
        client.tx.send(Lane::Control, &[b"next"]).await.unwrap();
        assert_eq!(host.recv().await, Some(Event::Message(Lane::Control, b"next".to_vec())));
    }

    #[tokio::test]
    async fn a_goodbye_differs_from_a_broken_line() {
        let (_h, _c, mut client, host) = pair().await;
        host.tx.close("another device took over");
        assert_eq!(timeout(Duration::from_secs(1), client.recv()).await.unwrap(), None);
        assert_eq!(client.tx.goodbye().as_deref(), Some("another device took over"));

        let (_h, _c, mut client, host) = pair().await;
        drop(host);
        assert_eq!(timeout(Duration::from_secs(1), client.recv()).await.unwrap(), None);
        assert_eq!(client.tx.goodbye(), None);
    }

    #[tokio::test]
    async fn hanging_up_is_noticed_at_once() {
        let (_h, _c, client, mut host) = pair().await;
        drop(client);
        assert_eq!(timeout(Duration::from_secs(1), host.recv()).await.unwrap(), None);
    }

    #[tokio::test]
    async fn without_outside_servers_the_public_list_is_not_asked() {
        let client = Client::new(Account::from_secret("mine"), Reach::ThisNetwork).await.unwrap();
        assert!(client.directory().is_err());
    }

    /// The real thing, with a login that is thrown away afterwards:
    /// `cargo test -p rustsec-net -- --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs the internet"]
    async fn the_login_alone_finds_a_pc_over_the_real_internet() {
        for reach in [Reach::Internet, Reach::OnlyRelay] {
            let account = Account::from_secret(&SecretKey::generate().public().to_string());
            let start = Instant::now();
            let mut host = Host::bind(account.clone(), &PC, 0, reach.clone()).await.unwrap();
            host.announce("throwaway").unwrap();
            let client = Client::new(account, reach.clone()).await.unwrap();
            let board = client.directory().unwrap();
            loop {
                let list = timeout(Duration::from_secs(10), board.list()).await;
                if matches!(&list, Ok(Ok(pcs)) if pcs.iter().any(|p| p.id == PC && p.online)) {
                    break;
                }
                assert!(start.elapsed() < Duration::from_secs(30), "never on the list: {list:?}");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            let (listed, start) = (start.elapsed(), Instant::now());
            let mut link = timeout(Duration::from_secs(20), client.connect(&PC, &[])).await.expect("no answer").unwrap();
            let connected = start.elapsed();
            let mut server = host.accept().await.unwrap();
            tokio::spawn(async move {
                while let Some(Event::Datagram(d)) = server.recv().await {
                    server.tx.send_datagram(d);
                }
            });
            let mut trips = vec![];
            for i in 0..100 {
                let sent = Instant::now();
                link.tx.send_datagram(vec![i]);
                if timeout(Duration::from_secs(1), link.recv()).await.is_ok() {
                    trips.push(sent.elapsed());
                }
            }
            trips.sort();
            let path = link.tx.path().unwrap();
            println!("{reach:?}: listed after {listed:.1?}, connected after {connected:.1?}, there and back {:.1?} (worst {:.1?}), {} of 100 came back, {:?} via {}",
                trips[trips.len() / 2], trips.last().unwrap(), trips.len(), path.route, path.remote);
            assert!(trips.len() >= 90 && (path.route == Route::Relay) == matches!(reach, Reach::OnlyRelay));
        }
    }
}
