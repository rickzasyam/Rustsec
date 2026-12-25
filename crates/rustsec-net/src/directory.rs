//! The list of the user's PCs, so the laptop only needs the login. It is one note on a public
//! notice board (n0's pkarr server): the board sees scrambled text under a random-looking key.

use anyhow::{Context, Result};
use data_encoding::BASE64URL_NOPAD;
use iroh::address_lookup::pkarr::{PkarrError, PkarrRelayClient, N0_DNS_PKARR_RELAY_PROD};
use iroh::address_lookup::Error as LookupError;
use iroh::{Endpoint, SecretKey};
use iroh_dns::pkarr::SignedPacket;
use iroh_dns::IROH_TXT_NAME;
use rustsec_protocol::account::{Account, DeviceId};
use std::error::Error;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::timeout;

/// The board usually answers within a second. A question that got lost would be waited for forever.
const PATIENCE: Duration = Duration::from_secs(8);
/// A PC announces itself every five minutes (iroh does this), so an older sign of life means off.
const ALIVE: Duration = Duration::from_secs(7 * 60);
/// What fits in one note.
const MOST_PCS: usize = 7;
const NAME: &str = "_rustsec";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pc {
    pub id: DeviceId,
    pub name: String,
    pub online: bool,
}

#[derive(Clone)]
pub struct Directory {
    board: PkarrRelayClient,
    account: Account,
}

impl Directory {
    pub fn new(endpoint: &Endpoint, account: Account) -> Result<Self> {
        Self::on(N0_DNS_PKARR_RELAY_PROD, endpoint, account)
    }

    fn on(board: &str, endpoint: &Endpoint, account: Account) -> Result<Self> {
        let board = PkarrRelayClient::new(board.parse()?, endpoint.tls_config().clone(), endpoint.dns_resolver()?.clone());
        Ok(Self { board, account })
    }

    /// The PCs on the list, newest first, and when it was written.
    async fn read(&self) -> Result<(Vec<(DeviceId, String)>, SystemTime)> {
        let list = SecretKey::from_bytes(&self.account.list_key()).public();
        let note = match timeout(PATIENCE, self.board.resolve(list)).await.context("the PC list does not answer")? {
            Ok(note) => note,
            // Only a clear "not here" means an empty list. Any other trouble must not wipe it.
            Err(e) if is_missing(&e) => return Ok((vec![], UNIX_EPOCH)),
            Err(e) => return Err(e).context("the PC list is out of reach"),
        };
        let pcs = note.txt_records(NAME).into_iter().filter_map(|text| {
            let entry = self.account.open(&BASE64URL_NOPAD.decode(text.as_bytes()).ok()?)?;
            let (id, name) = entry.split_at_checked(16)?;
            Some((id.try_into().ok()?, String::from_utf8_lossy(name).into_owned()))
        });
        Ok((pcs.collect(), written(&note)))
    }

    pub async fn list(&self) -> Result<Vec<Pc>> {
        let checks: Vec<_> = self.read().await?.0.into_iter().map(|(id, name)| {
            let (board, key) = (self.board.clone(), SecretKey::from_bytes(&self.account.host_key(&id)).public());
            tokio::spawn(async move {
                // While it starts, a PC has a note without a way to reach it.
                let alive = |n: SignedPacket| written(&n) + ALIVE > SystemTime::now() && !n.txt_records(IROH_TXT_NAME).is_empty();
                let online = timeout(PATIENCE, board.resolve(key)).await.is_ok_and(|n| n.is_ok_and(alive));
                Pc { id, name, online }
            })
        }).collect();
        let mut pcs = vec![];
        for check in checks {
            pcs.push(check.await?);
        }
        Ok(pcs)
    }

    /// Puts this PC on the list and leaves the others there.
    pub async fn add(&self, id: &DeviceId, name: &str) -> Result<()> {
        let name: String = name.chars().take(32).collect();
        let (mut pcs, written) = self.read().await?;
        // The board forgets notes after about a week, so a list is renewed every day.
        if pcs.contains(&(*id, name.clone())) && written + Duration::from_secs(86_400) > SystemTime::now() {
            return Ok(());
        }
        pcs.retain(|p| p.0 != *id);
        pcs.insert(0, (*id, name));
        pcs.truncate(MOST_PCS);
        let key = SecretKey::from_bytes(&self.account.list_key());
        let entries = pcs.iter().map(|(id, name)| BASE64URL_NOPAD.encode(&self.account.seal(&[id, name.as_bytes()].concat())));
        let note = SignedPacket::from_txt_strings(&key, NAME, entries, 300)?;
        Ok(timeout(PATIENCE, self.board.publish(&note)).await.context("the PC list does not answer")??)
    }
}

fn is_missing(e: &LookupError) -> bool {
    let mut cause = e.source();
    while let Some(e) = cause {
        if let Some(PkarrError::HttpRequest { status, .. }) = e.downcast_ref() {
            return status.as_u16() == 404;
        }
        cause = e.source();
    }
    false
}

fn written(note: &SignedPacket) -> SystemTime {
    UNIX_EPOCH + Duration::from_micros(note.timestamp().as_micros())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    type Notes = Arc<Mutex<HashMap<String, Vec<u8>>>>;

    /// A notice board with the same rules as the real one, minus the internet.
    async fn board() -> (String, Notes, Arc<Mutex<bool>>) {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/pkarr", server.local_addr().unwrap());
        let (notes, broken) = (Notes::default(), Arc::new(Mutex::new(false)));
        let (n, b) = (notes.clone(), broken.clone());
        tokio::spawn(async move {
            while let Ok((mut s, _)) = server.accept().await {
                let mut request = Vec::new();
                let (head, want) = loop {
                    let mut part = [0; 4096];
                    let got = s.read(&mut part).await.unwrap();
                    request.extend_from_slice(&part[..got]);
                    if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&request[..end]).to_lowercase();
                        let len = head.split("content-length: ").nth(1).map_or(0, |l| l.lines().next().unwrap().parse().unwrap());
                        break (end + 4, len);
                    }
                };
                while request.len() < head + want {
                    let mut part = [0; 4096];
                    let got = s.read(&mut part).await.unwrap();
                    request.extend_from_slice(&part[..got]);
                }
                let first = String::from_utf8_lossy(&request[..head]).lines().next().unwrap().to_string();
                let path = first.split(' ').nth(1).unwrap().to_string();
                let (status, body) = if *b.lock().unwrap() {
                    ("500 Oops", vec![])
                } else if first.starts_with("PUT") {
                    n.lock().unwrap().insert(path, request[head..].to_vec());
                    ("204 No Content", vec![])
                } else {
                    n.lock().unwrap().get(&path).map_or(("404 Not Found", vec![]), |v| ("200 OK", v.clone()))
                };
                let answer = format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
                s.write_all(&[answer.as_bytes(), &body].concat()).await.unwrap();
            }
        });
        (url, notes, broken)
    }

    async fn directory(url: &str, secret: &str) -> Directory {
        let endpoint = Endpoint::builder(iroh::endpoint::presets::Minimal).bind().await.unwrap();
        Directory::on(url, &endpoint, Account::from_secret(secret)).unwrap()
    }

    #[tokio::test]
    async fn the_login_alone_finds_every_pc_and_shows_which_is_on() {
        let (url, notes, _) = board().await;
        let mine = directory(&url, "mine").await;
        assert_eq!(mine.list().await.unwrap(), vec![]);
        mine.add(&[1; 16], "PC rumah").await.unwrap();
        mine.add(&[2; 16], "PC kantor").await.unwrap();
        mine.add(&[3; 16], "PC adik").await.unwrap();
        // The second PC is on: iroh keeps its own note fresh. The third is just starting.
        for (id, way) in [(2, &["relay=x"][..]), (3, &[])] {
            let key = SecretKey::from_bytes(&Account::from_secret("mine").host_key(&[id; 16]));
            mine.board.publish(&SignedPacket::from_txt_strings(&key, IROH_TXT_NAME, way, 30).unwrap()).await.unwrap();
        }

        let mut pcs = mine.list().await.unwrap();
        pcs.sort_by_key(|p| p.id);
        assert_eq!(pcs, vec![
            Pc { id: [1; 16], name: "PC rumah".into(), online: false },
            Pc { id: [2; 16], name: "PC kantor".into(), online: true },
            Pc { id: [3; 16], name: "PC adik".into(), online: false },
        ]);
        assert_eq!(directory(&url, "someone else").await.list().await.unwrap(), vec![]);
        let all = notes.lock().unwrap().values().flatten().copied().collect::<Vec<u8>>();
        assert!(!String::from_utf8_lossy(&all).contains("rumah"), "the board can read names");
    }

    #[tokio::test]
    async fn a_new_name_replaces_the_old_one_and_the_oldest_pc_makes_room() {
        let (url, ..) = board().await;
        let mine = directory(&url, "mine").await;
        for i in 0..10u8 {
            mine.add(&[i; 16], &format!("{i} é PC dengan nama yang sangat panjang sekali")).await.unwrap();
        }
        mine.add(&[9; 16], "baru").await.unwrap();
        let pcs = mine.list().await.unwrap();
        assert_eq!((pcs.len(), &pcs[0].name[..]), (MOST_PCS, "baru"));
        assert!(pcs.iter().all(|p| p.id[0] > 2));
    }

    #[tokio::test]
    async fn trouble_on_the_board_never_wipes_the_list() {
        let (url, _, broken) = board().await;
        let mine = directory(&url, "mine").await;
        mine.add(&[1; 16], "PC rumah").await.unwrap();
        *broken.lock().unwrap() = true;
        assert!(mine.list().await.is_err());
        assert!(mine.add(&[2; 16], "PC kantor").await.is_err());
        *broken.lock().unwrap() = false;
        assert_eq!(mine.list().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_question_that_got_lost_is_not_waited_for_forever() {
        // Takes the question, but never answers.
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mine = directory(&format!("http://{}/pkarr", silent.local_addr().unwrap()), "mine").await;
        let both = async { tokio::join!(mine.list(), mine.add(&[1; 16], "PC rumah")) };
        let (list, add) = tokio::time::timeout(Duration::from_secs(12), both).await.expect("still waiting");
        assert!(list.is_err() && add.is_err());
    }
}
