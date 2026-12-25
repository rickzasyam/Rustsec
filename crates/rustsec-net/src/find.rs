//! Finds the user's other PCs: who is on the list, and who answers on this network.

use crate::directory::Pc;
use crate::lan::{self, Near};
use crate::link::Client;
use rustsec_protocol::account::DeviceId;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::time::Duration;

/// Another PC of this user.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Listed {
    pub id: DeviceId,
    pub name: String,
    #[serde(skip)]
    pub online: bool,
    /// Its address, if it is on the same home network.
    #[serde(skip)]
    pub near: Option<SocketAddr>,
}

/// The PCs as they are now, and what the user should know about it. `known` is the last answer.
pub async fn find(client: &Client, known: Vec<Listed>, me: &DeviceId) -> (Vec<Listed>, String) {
    let board = async { client.directory()?.list().await };
    let (board, near) = tokio::join!(board, lan::listen(&client.account, Duration::from_millis(1800)));
    let board = board.inspect_err(|e| tracing::warn!("{e:#}"));
    let near = near.inspect_err(|e| tracing::warn!("nobody can be heard on this network: {e:#}"));
    let trouble = if board.is_err() { "The list of your PCs is out of reach. Is this device online?" } else { "" };
    (merge(known, board.ok(), near.unwrap_or_default(), me), trouble.into())
}

/// The new list: what the notice board says, and who answered on this network.
fn merge(old: Vec<Listed>, board: Option<Vec<Pc>>, near: Vec<Near>, me: &DeviceId) -> Vec<Listed> {
    let mut all: Vec<Listed> = match board {
        Some(pcs) => pcs.into_iter().map(|p| Listed { id: p.id, name: p.name, online: p.online, near: None }).collect(),
        None => old.into_iter().map(|p| Listed { online: false, near: None, ..p }).collect(),
    };
    for pc in near {
        all.retain(|p| p.id != pc.id);
        all.push(Listed { id: pc.id, name: pc.name, online: true, near: Some(pc.addr) });
    }
    all.retain(|p| p.id != *me);
    all.sort_by_key(|p| (p.near.is_none(), !p.online, p.name.to_lowercase()));
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_knows_what_is_near_and_keeps_names_without_internet() {
        let me = [9; 16];
        let pc = |id: u8, name: &str, online| Pc { id: [id; 16], name: name.into(), online };
        let near = |id: u8, name: &str| Near { id: [id; 16], name: name.into(), addr: ([192, 168, 2, id], 47960).into() };
        let all = merge(vec![], Some(vec![pc(1, "office", false), pc(9, "this one", true), pc(2, "home", true), pc(3, "attic", false)]), vec![near(3, "attic 2")], &me);
        let short = |all: &[Listed]| all.iter().map(|p| (p.name.clone(), p.online, p.near.is_some())).collect::<Vec<_>>();
        assert_eq!(short(&all), [("attic 2".into(), true, true), ("home".into(), true, false), ("office".into(), false, false)]);
        let cut_off = merge(all, None, vec![near(2, "home"), near(9, "this one")], &me);
        assert_eq!(short(&cut_off), [("home".into(), true, true), ("attic 2".into(), false, false), ("office".into(), false, false)]);
    }
}
