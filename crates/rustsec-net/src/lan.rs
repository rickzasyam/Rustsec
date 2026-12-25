//! Finds the user's PCs on the same home network, without the internet.

use anyhow::Result;
use rustsec_protocol::account::{Account, DeviceId};
use rustsec_protocol::wire;
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket as StdUdpSocket};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::time::timeout;

pub const LAN_DISCOVERY_PORT: u16 = 47950;

/// Device, name and port. Sealed with the login, so nobody else on the same Wi-Fi can read or fake it.
type Beacon = (DeviceId, String, u16);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Near {
    pub id: DeviceId,
    pub name: String,
    pub addr: SocketAddr,
}

fn beacon(account: &Account, id: &DeviceId, name: &str, port: u16) -> Vec<u8> {
    account.seal(&wire::encode::<Beacon>(&(*id, name.into(), port)))
}

/// The PC behind a beacon, if it belongs to this account.
fn read(account: &Account, bytes: &[u8], from: IpAddr) -> Option<Near> {
    let (id, name, port) = wire::decode::<Beacon>(&account.open(bytes)?)?;
    Some(Near { id, name, addr: (from, port).into() })
}

/// Calls out every 1.5 seconds, for as long as it runs.
pub async fn announce(account: Account, id: DeviceId, name: String, port: u16) -> Result<()> {
    let socket = UdpSocket::bind("0.0.0.0:0").await?;
    socket.set_broadcast(true)?;
    let call = beacon(&account, &id, &name, port);
    loop {
        // Fails while the network is away; the next try may work.
        let _ = socket.send_to(&call, (Ipv4Addr::BROADCAST, LAN_DISCOVERY_PORT)).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
    }
}

pub async fn listen(account: &Account, time: Duration) -> Result<Vec<Near>> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    socket.set_nonblocking(true)?;
    socket.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, LAN_DISCOVERY_PORT)).into())?;
    let socket = UdpSocket::from_std(StdUdpSocket::from(socket))?;
    let mut found = BTreeMap::new();
    let mut buf = [0; 2048];
    let _ = timeout(time, async {
        loop {
            // Windows reports earlier unreachable targets here; that is not the end.
            let Ok((n, from)) = socket.recv_from(&mut buf).await else { continue };
            if let Some(pc) = read(account, &buf[..n], from.ip()) {
                found.insert(pc.id, pc);
            }
        }
    })
    .await;
    Ok(found.into_values().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_my_own_pcs_are_listed() {
        let (mine, other) = (Account::from_secret("mine"), Account::from_secret("neighbour"));
        let home = IpAddr::from([192, 168, 2, 9]);
        let call = beacon(&mine, &[5; 16], "PC rumah", 47960);
        assert_eq!(read(&mine, &call, home), Some(Near { id: [5; 16], name: "PC rumah".into(), addr: (home, 47960).into() }));
        assert_eq!(read(&other, &call, home), None);
        assert!(!call.windows(8).any(|bytes| bytes == b"PC rumah"), "everybody on the same Wi-Fi can read the name");
        assert_eq!(read(&mine, b"nonsense from another program", home), None);
        assert_eq!(read(&mine, &call[..call.len() - 1], home), None);
    }
}
