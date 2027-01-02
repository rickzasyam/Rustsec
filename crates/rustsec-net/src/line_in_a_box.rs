//! An internet line in a box, so tests can measure a bad connection without leaving this PC.

use iroh::endpoint::transports::{CustomEndpoint, CustomSender, CustomTransport, RecvInfo, Transmit};
use iroh_base::CustomAddr;
use std::io;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy)]
pub struct Line {
    pub kbps: u64,
    pub one_way_ms: u64,
    /// How much traffic the slowest router holds back before it throws packets away.
    pub queue_ms: u64,
    pub loss: f64,
}

/// One device's plug on the line.
#[derive(Debug, Clone)]
pub struct Plug {
    name: &'static str,
    out: Arc<Mutex<Wire>>,
    inbox: Arc<Mutex<mpsc::UnboundedReceiver<Vec<u8>>>>,
    addresses: n0_watcher::Watchable<Vec<CustomAddr>>,
}

#[derive(Debug)]
struct Wire {
    line: Line,
    free_at: Instant,
    dice: u64,
    deliver: std::sync::mpsc::Sender<(Instant, Vec<u8>)>,
}

pub fn plug_in(down: Line, up: Line) -> (Plug, Plug) {
    rustsec_capture::be_quick(); // or Windows makes some packets 15 ms late
    let wire = |line| {
        let (deliver, due) = std::sync::mpsc::channel::<(Instant, Vec<u8>)>();
        let (arrive, inbox) = mpsc::unbounded_channel();
        std::thread::spawn(move || {
            for (at, packet) in due {
                while let Some(left) = at.checked_duration_since(Instant::now()) {
                    if left > Duration::from_millis(1) {
                        std::thread::sleep(left - Duration::from_millis(1));
                    } else {
                        std::thread::yield_now();
                    }
                }
                if arrive.send(packet).is_err() {
                    break;
                }
            }
        });
        let wire = Wire { line, free_at: Instant::now(), dice: 0x9E37_79B9_7F4A_7C15, deliver };
        (Arc::new(Mutex::new(wire)), Arc::new(Mutex::new(inbox)))
    };
    let (down_out, down_in) = wire(down);
    let (up_out, up_in) = wire(up);
    let plug = |name, out, inbox| Plug { name, out, inbox, addresses: n0_watcher::Watchable::new(vec![address(name)]) };
    (plug("pc", down_out, up_in), plug("laptop", up_out, down_in))
}

impl Plug {
    /// Nothing that leaves here gets through for so long, like to a phone whose radio sleeps.
    pub fn sleep(&self, time: Duration) {
        let mut wire = self.out.lock().unwrap();
        wire.free_at = wire.free_at.max(Instant::now() + time);
    }
}

impl Wire {
    fn send(&mut self, packet: &[u8]) {
        let now = Instant::now();
        let start = self.free_at.max(now);
        if start - now > Duration::from_millis(self.line.queue_ms) {
            return;
        }
        let bits = (packet.len() + 28) as u64 * 8;
        self.free_at = start + Duration::from_nanos(bits * 1_000_000 / self.line.kbps);
        self.dice ^= self.dice << 13;
        self.dice ^= self.dice >> 7;
        self.dice ^= self.dice << 17;
        if (self.dice % 1_000_000) as f64 >= self.line.loss * 1e6 {
            let at = self.free_at + Duration::from_millis(self.line.one_way_ms);
            let _ = self.deliver.send((at, packet.to_vec()));
        }
    }
}

pub fn address(name: &str) -> CustomAddr {
    CustomAddr::from((0x20, name.as_bytes()))
}

impl CustomTransport for Plug {
    fn bind(&self) -> io::Result<Box<dyn CustomEndpoint>> {
        Ok(Box::new(self.clone()))
    }
}

impl CustomEndpoint for Plug {
    fn watch_local_addrs(&self) -> n0_watcher::Direct<Vec<CustomAddr>> {
        self.addresses.watch()
    }

    fn create_sender(&self) -> Arc<dyn CustomSender> {
        Arc::new(self.clone())
    }

    fn poll_recv(
        &mut self,
        cx: &mut Context,
        bufs: &mut [io::IoSliceMut<'_>],
        metas: &mut [noq_udp::RecvMeta],
        infos: &mut [RecvInfo],
    ) -> Poll<io::Result<usize>> {
        let mut packets = Vec::new();
        let n = match self.inbox.lock().unwrap().poll_recv_many(cx, &mut packets, bufs.len()) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(0) => return Poll::Ready(Err(io::Error::other("unplugged"))),
            Poll::Ready(n) => n,
        };
        let other = if self.name == "pc" { "laptop" } else { "pc" };
        for (i, packet) in packets.iter().enumerate() {
            bufs[i][..packet.len()].copy_from_slice(packet);
            (metas[i].len, metas[i].stride) = (packet.len(), packet.len());
            infos[i] = RecvInfo::new(address(other), Some(address(self.name)));
        }
        Poll::Ready(Ok(n))
    }
}

impl CustomSender for Plug {
    fn is_valid_send_addr(&self, addr: &CustomAddr) -> bool {
        addr.id() == 0x20
    }

    fn poll_send(
        &self,
        _: &mut Context,
        _: &CustomAddr,
        _: Option<&CustomAddr>,
        transmit: &Transmit<'_>,
    ) -> Poll<io::Result<()>> {
        let mut wire = self.out.lock().unwrap();
        for packet in transmit.contents.chunks(transmit.segment_size.unwrap_or(usize::MAX)) {
            wire.send(packet);
        }
        Poll::Ready(Ok(()))
    }
}
