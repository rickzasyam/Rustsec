//! Watches another PC: keeps the connection and passes everything on.

use crate::clip::{self, Board};
use crate::host::{sender, spawn};
use crate::painter::Paint;
use crate::sound;
use crate::viewer::{Order, Viewer};
use anyhow::Result;
use rustsec_net::find::Listed;
use rustsec_net::link::{Client, Lane, Link, LinkTx};
use rustsec_net::visit::{self, Counts, Hands, News, View};
use rustsec_protocol::wire::*;
use std::sync::{mpsc, Arc};
use tokio::sync::watch;

/// Keeps the window going until the user closes it. An error is something to tell the user.
pub async fn watch(client: &Client, pc: &Listed, link: Link, viewer: &Viewer, hands: Hands, board: impl Fn() -> Box<dyn Board + Send> + Sync) -> Result<()> {
    visit::watch(client, pc, link, &Window { viewer, board }, hands).await
}

struct Window<'v, B> {
    viewer: &'v Viewer,
    board: B,
}

impl<B: Fn() -> Box<dyn Board + Send> + Sync> View for Window<'_, B> {
    fn hello(&self) -> Hello {
        self.viewer.hello()
    }

    fn counts(&self) -> Counts {
        self.viewer.shared.counts.lock().unwrap().take()
    }

    fn begin<'a>(&'a self, tx: &Arc<LinkTx>, shown: watch::Sender<u32>) -> Box<dyn FnMut(News) + Send + 'a> {
        let (viewer, shared) = (self.viewer, &self.viewer.shared);
        let _ = viewer.paint.send(Paint::Fresh(shown));
        // These end with this connection.
        let ((copies, arrivals), (sounds, to_play)) = (mpsc::channel(), mpsc::channel());
        let (board, to, saved) = ((self.board)(), sender(tx), shared.saved.clone());
        spawn("clipboard", move || clip::share(board, true, arrivals, || saved.lock().unwrap().prefs.clipboard, |copy| _ = to(Lane::Clipboard, &[copy])));
        spawn("sound", move || sound::play(to_play));
        Box::new(move |news| match news {
            News::Picture(lane, message, since) => _ = viewer.paint.send(Paint::Message(lane, message, since)),
            News::Sound(piece) => if shared.saved.lock().unwrap().prefs.sound {
                let _ = sounds.send(piece);
            },
            News::Copy(copy) => _ = copies.send(copy),
            News::Word(ToClient::Cursor(cursor)) => viewer.tell(Order::Cursor(cursor)),
            News::Word(ToClient::Shape(shape)) => viewer.tell(Order::Shape(shape)),
            News::Word(ToClient::Rumble { large, small }) => *shared.shake.lock().unwrap() = (large, small),
            News::Word(ToClient::Trouble(_) | ToClient::Ignored(_)) => {}
            News::Status(text) => *shared.status.lock().unwrap() = text,
            News::Stats(line) => *shared.stats.lock().unwrap() = line,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip::tests::{text, Paper};
    use crate::host::tests::{Quiet, PC};
    use crate::viewer::tests::Hidden;
    use crate::viewer::Shared;
    use rustsec_net::link::Reach;
    use rustsec_protocol::account::Account;
    use std::net::SocketAddr;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};
    use tokio::task::JoinHandle;
    use tokio::time::sleep;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::*;

    const MS: Duration = Duration::from_millis(1);

    /// Somebody at a laptop whose window cannot be seen.
    struct Seat {
        window: isize,
        shared: Arc<Shared>,
        board: Paper,
        watching: JoinHandle<Result<()>>,
    }

    impl Seat {
        async fn take(near: SocketAddr) -> Self {
            let Hidden { viewer, hands } = Hidden::new();
            let (window, shared, board) = (viewer.window, viewer.shared.clone(), Paper::default());
            board.write(&text("from the laptop"));
            let paper = board.clone();
            let watching = tokio::spawn(async move {
                let client = Client::new(Account::from_secret("mine"), Reach::ThisNetwork).await?;
                let pc = Listed { id: PC, name: "home".into(), online: true, near: Some(near) };
                let link = client.connect(&pc.id, pc.near.as_slice()).await?;
                watch(&client, &pc, link, &viewer, hands, || Box::new(paper.clone())).await
            });
            Self { window, shared, board, watching }
        }

        fn message(&self, message: u32, w: usize, l: isize) {
            let _ = unsafe { PostMessageW(HWND(self.window as _), message, WPARAM(w), LPARAM(l)) };
        }

        async fn until(&self, what: &str, ready: impl Fn(&Shared) -> bool) {
            let start = Instant::now();
            while !ready(&self.shared) {
                assert!(start.elapsed() < Duration::from_secs(15), "{what}; status \"{}\"", self.shared.status.lock().unwrap());
                sleep(5 * MS).await;
            }
        }

        async fn picture(&self) {
            self.until("no picture", |s| *s.picture.lock().unwrap() == (640, 360)).await;
            self.until("still busy", |s| s.status.lock().unwrap().is_empty()).await;
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_picture_arrives_and_the_hands_reach_the_pc() {
        let (pc, near) = Quiet::share_at(0).await;
        let seat = Seat::take(near).await;
        seat.picture().await;
        assert_eq!(*seat.shared.picture.lock().unwrap(), (640, 360));
        seat.message(WM_MOUSEMOVE, 0, 5000 | 5000 << 16);
        pc.until("to 639,359").await;
        seat.message(WM_KEYDOWN, 0x41, 1 | 30 << 16);
        pc.until("key 30 down").await;
        while pc.board.read() != Some(text("from the laptop")) {
            sleep(5 * MS).await;
        }
        pc.board.write(&text("from the PC"));
        seat.until("no clipboard", |_| seat.board.read() == Some(text("from the PC"))).await;
        seat.until("no numbers", |s| s.stats.lock().unwrap().contains("Same network")).await;
        seat.message(WM_CLOSE, 0, 0);
        assert!(seat.watching.await.unwrap().is_ok());
        pc.until("key 30 up").await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_broken_line_is_repaired() {
        let (pc, near) = Quiet::share_at(0).await;
        let seat = Seat::take(near).await;
        seat.picture().await;
        pc.stop();
        *seat.shared.picture.lock().unwrap() = (0, 0);
        seat.until("the loss was not noticed", |s| s.status.lock().unwrap().contains("Reconnecting")).await;
        // The user does not wait idly.
        seat.message(WM_KEYDOWN, 0x41, 1 | 30 << 16);
        let _again = Quiet::share_at(near.port()).await;
        seat.picture().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_game_that_ended_during_a_break_lets_go_of_the_mouse() {
        let (pc, near) = Quiet::share_at(0).await;
        let seat = Seat::take(near).await;
        seat.picture().await;
        *pc.pointer.lock().unwrap() = None;
        seat.message(WM_MOUSEMOVE, 0, 100 | 100 << 16);
        sleep(300 * MS).await;
        pc.stop();
        *seat.shared.picture.lock().unwrap() = (0, 0);
        let (pc, ..) = Quiet::share_at(near.port()).await;
        seat.picture().await;
        for _ in 0..50 {
            seat.message(WM_MOUSEMOVE, 0, 5000 | 5000 << 16);
            sleep(10 * MS).await;
        }
        pc.until("to 639,359").await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_window_ends_when_another_device_takes_over() {
        let (_pc, near) = Quiet::share_at(0).await;
        let first = Seat::take(near).await;
        first.picture().await;
        let second = Seat::take(near).await;
        let end = tokio::time::timeout(5000 * MS, first.watching).await.expect("it goes on").unwrap();
        assert!(end.unwrap_err().to_string().contains("another device took over"));
        second.picture().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_window_says_why_there_is_no_picture() {
        let (pc, near) = Quiet::share_at(0).await;
        pc.dark.store(true, Ordering::Relaxed);
        let seat = Seat::take(near).await;
        seat.until("it does not say why", |s| s.status.lock().unwrap().contains("locked")).await;
        pc.dark.store(false, Ordering::Relaxed);
        seat.picture().await;
    }
}
