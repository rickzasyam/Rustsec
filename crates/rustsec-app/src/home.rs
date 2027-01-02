//! What the main window can do: sign in, share this PC, find the user's other PCs and visit them.

use crate::clip::ThisPc;
use crate::client::watch;
use crate::host::{share, Pc};
use crate::saved::{computer_name, Prefs, Saved};
use crate::viewer::{Shared, Viewer};
use anyhow::{Context, Result};
use rustsec_capture::dxgi::Screen;
use rustsec_net::find::{find, Listed};
use rustsec_net::link::{Client, Host, Reach};
use rustsec_net::visit::knock;
use rustsec_protocol::account::{sign_in, Account, DeviceId};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::watch;
use tokio::task::{spawn_blocking, JoinSet};
use tokio::time::timeout;

/// What the main window shows.
#[derive(Clone, Default)]
pub struct State {
    /// Empty until the login is ready.
    pub code: String,
    pub pcs: Vec<Listed>,
    pub looking: bool,
    /// How sharing this PC is going; empty when it is off.
    pub sharing: String,
    /// How visiting another PC is going.
    pub visit: Option<String>,
    /// Something the user should know.
    pub notice: String,
}

/// Changes what the main window shows and has it drawn again.
#[derive(Clone)]
pub struct Front {
    pub state: Arc<Mutex<State>>,
    pub wake: Arc<dyn Fn() + Send + Sync>,
}

impl Front {
    pub fn set(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state.lock().unwrap());
        (self.wake)();
    }
}

pub enum Do {
    Look,
    /// Also takes over a new name or port.
    Share(bool),
    Visit(Listed),
    Leave,
}

/// The parts of the world that tests replace.
pub struct World<S> {
    pub reach: Reach,
    pub device: DeviceId,
    pub pc: fn() -> Pc<S>,
    pub show: fn(&Viewer),
}

/// Runs while the user is signed in; ends when nobody can ask for anything any more.
pub async fn live<S: Screen + 'static>(world: World<S>, saved: Arc<Mutex<Saved>>, front: Front, mut todo: UnboundedReceiver<Do>) -> Result<()> {
    let World { reach, device, pc, show } = world;
    let secret = saved.lock().unwrap().secret.clone();
    let account = spawn_blocking(move || Account::from_secret(&secret)).await?;
    let client = Arc::new(Client::new(account.clone(), reach.clone()).await?);
    front.set(|s| s.code = account.code());
    let (shared_as, wanted) = watch::channel(None);
    let sharing = tokio::spawn(keep_sharing(account.clone(), reach.clone(), device, pc, front.clone(), wanted));
    let (mut looks, mut visits) = (JoinSet::new(), JoinSet::new());
    loop {
        tokio::select! {
            what = todo.recv() => match what {
                None => break,
                Some(Do::Share(on)) => {
                    let new = on.then(|| saved.lock().unwrap()).map(|s| (s.host_name.clone(), s.host_port));
                    shared_as.send_if_modified(|now| std::mem::replace(now, new.clone()) != new);
                }
                Some(Do::Look) if looks.is_empty() => {
                    front.set(|s| s.looking = true);
                    looks.spawn(look(client.clone(), device, saved.clone(), front.clone()));
                }
                Some(Do::Visit(pc)) if visits.is_empty() => {
                    front.set(|s| (s.visit, s.notice) = (Some(format!("Connecting to {}...", pc.name)), String::new()));
                    visits.spawn(visit(client.clone(), pc, saved.clone(), front.clone(), show));
                }
                Some(Do::Leave) => visits.abort_all(),
                Some(Do::Look | Do::Visit(_)) => {}
            },
            Some(_) = looks.join_next() => front.set(|s| s.looking = false),
            Some(end) = visits.join_next() => front.set(|s| {
                s.visit = None;
                if let Ok(Err(e)) = end {
                    s.notice = format!("{e:#}");
                }
            }),
        }
    }
    // Says goodbye everywhere, so that nobody waits for this PC.
    drop(shared_as);
    visits.shutdown().await;
    let _ = sharing.await;
    client.close().await;
    Ok(())
}

/// Shares this PC under the wanted name and port, for as long as there is one.
async fn keep_sharing<S: Screen + 'static>(
    account: Account,
    reach: Reach,
    device: DeviceId,
    pc: fn() -> Pc<S>,
    front: Front,
    mut wanted: watch::Receiver<Option<(String, u16)>>,
) {
    let say = |text: String| front.set(|s| s.sharing = text);
    while wanted.has_changed().is_ok() {
        let now = wanted.borrow_and_update().clone();
        let Some((name, port)) = now else {
            say(String::new());
            let _ = wanted.changed().await;
            continue;
        };
        say("Getting ready...".into());
        let ready = async {
            let mut host = Host::bind(account.clone(), &device, port, reach.clone()).await?;
            if matches!(reach, Reach::Internet) {
                host.announce(&name)?;
            }
            anyhow::Ok(host)
        };
        match ready.await {
            Ok(host) => share(host, pc, say, wanted.changed()).await,
            Err(e) => {
                say(format!("This PC cannot be shared: {e:#}"));
                let _ = timeout(Duration::from_secs(10), wanted.changed()).await;
            }
        }
    }
}

async fn look(client: Arc<Client>, me: DeviceId, saved: Arc<Mutex<Saved>>, front: Front) {
    let known = saved.lock().unwrap().pcs.clone();
    let (pcs, trouble) = find(&client, known, &me).await;
    let mut saved = saved.lock().unwrap();
    if saved.pcs != pcs {
        saved.pcs = pcs.clone();
        saved.save();
    }
    front.set(|s| {
        s.pcs = pcs;
        s.notice = trouble;
    });
}

/// Opens a window on another PC and stays until the user closes it. An error is for the user.
async fn visit(client: Arc<Client>, pc: Listed, saved: Arc<Mutex<Saved>>, front: Front, show: fn(&Viewer)) -> Result<()> {
    let name = &pc.name;
    let title = format!("{name} - Rustsec");
    let window = spawn_blocking(move || Viewer::open(&title, Arc::new(Shared::new(saved))));
    let link = knock(&client, &pc).await?;
    let (viewer, hands) = window.await?.context("This PC cannot show pictures")?;
    show(&viewer);
    front.set(|s| s.visit = Some(format!("Connected to {name}")));
    watch(&client, &pc, link, &viewer, hands, || Box::new(ThisPc)).await.with_context(|| format!("The connection to {name} ended"))
}

/// Makes a login out of what the user typed, or says what is wrong with it.
pub fn login(username: &str, password: &str) -> Result<Saved, &'static str> {
    let secret = sign_in(username, password)?;
    Ok(Saved {
        username: username.trim().into(),
        secret,
        host_name: computer_name(),
        host_port: 47960,
        auto_host_enabled: true,
        as_admin: false,
        prefs: Prefs::default(),
        pcs: vec![],
        file: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::tests::Quiet;
    use crate::painted::Painted;
    use std::time::Instant;
    use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
    use tokio::task::JoinHandle;

    struct Person {
        todo: UnboundedSender<Do>,
        state: Arc<Mutex<State>>,
        life: JoinHandle<Result<()>>,
    }

    impl Person {
        fn new(device: u8, port: u16) -> Self {
            let mut saved = login("ana", "kopi pahit 7 gelas").unwrap();
            saved.host_port = port;
            // Hands off the real clipboard and speakers.
            (saved.prefs.clipboard, saved.prefs.sound) = (false, false);
            let front = Front { state: Arc::default(), wake: Arc::new(|| ()) };
            let state = front.state.clone();
            let world = World::<Painted> { reach: Reach::ThisNetwork, device: [device; 16], pc: || Quiet::default().pc(), show: |_| () };
            let (todo, list) = unbounded_channel();
            let life = tokio::spawn(live(world, Arc::new(Mutex::new(saved)), front, list));
            Self { todo, state, life }
        }

        async fn until(&self, what: &str, ready: impl Fn(&State) -> bool) {
            let start = Instant::now();
            while !ready(&self.state.lock().unwrap()) {
                assert!(start.elapsed() < Duration::from_secs(8), "{what}");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn one_login_shares_a_pc_and_visits_it() {
        let port = std::net::UdpSocket::bind("0.0.0.0:0").unwrap().local_addr().unwrap().port();
        let (home, laptop) = (Person::new(1, port), Person::new(2, 0));
        home.until("no code", |s| s.code.len() == 4).await;
        laptop.until("another code", |s| s.code == home.state.lock().unwrap().code).await;
        home.todo.send(Do::Share(true)).ok().unwrap();
        home.until("not shared", |s| s.sharing.contains("Ready")).await;

        let pc = Listed { id: [1; 16], name: "home".into(), online: true, near: Some(([127, 0, 0, 1], port).into()) };
        laptop.todo.send(Do::Visit(pc.clone())).ok().unwrap();
        laptop.todo.send(Do::Visit(pc.clone())).ok().unwrap();
        laptop.until("not there", |s| s.visit.as_deref() == Some("Connected to home")).await;
        home.until("nobody came", |s| s.sharing.contains(&computer_name())).await;
        laptop.todo.send(Do::Leave).ok().unwrap();
        home.until("still there", |s| s.sharing.contains("Ready")).await;
        laptop.until("still away", |s| s.visit.is_none()).await;

        // After an update the visitor comes back without doing anything.
        laptop.todo.send(Do::Visit(pc)).ok().unwrap();
        home.until("nobody came again", |s| s.sharing.contains(&computer_name())).await;
        home.todo.send(Do::Share(false)).ok().unwrap();
        home.until("still shared", |s| s.sharing.is_empty()).await;
        home.todo.send(Do::Share(true)).ok().unwrap();
        home.until("nobody came back", |s| s.sharing.contains(&computer_name())).await;
        for person in [laptop, home] {
            drop(person.todo);
            tokio::time::timeout(Duration::from_secs(4), person.life).await.expect("signing out hangs").unwrap().unwrap();
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_pc_that_is_still_starting_is_waited_for() {
        let port = std::net::UdpSocket::bind("0.0.0.0:0").unwrap().local_addr().unwrap().port();
        let (home, laptop) = (Person::new(1, port), Person::new(2, 0));
        // Whoever answers there now has another login, so the first attempt fails at once.
        let other = Host::bind(Account::from_secret("other"), &[1; 16], port, Reach::ThisNetwork).await.unwrap();
        let pc = Listed { id: [1; 16], name: "home".into(), online: true, near: Some(([127, 0, 0, 1], port).into()) };
        laptop.todo.send(Do::Visit(pc)).ok().unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        laptop.until("gave up at once", |s| s.visit.is_some()).await;
        other.close().await;
        home.todo.send(Do::Share(true)).ok().unwrap();
        laptop.until("gave up", |s| s.visit.as_deref() == Some("Connected to home")).await;
    }
}
