//! Keeps the clipboards of the two PCs the same.

use rustsec_capture::clipboard::{clipboard_sequence_number, get_clipboard_content, set_clipboard_content, ClipboardContent};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

/// Larger copies stay on their own PC. That is room for a picture of three 4K screens.
const MOST: usize = 128 << 20;

/// A clipboard; tests use one in memory.
pub trait Board {
    /// Changes whenever something is copied.
    fn number(&self) -> u32;
    fn read(&self) -> Option<ClipboardContent>;
    fn write(&self, content: &ClipboardContent);
}

pub struct ThisPc;

impl Board for ThisPc {
    fn number(&self) -> u32 {
        clipboard_sequence_number()
    }
    fn read(&self) -> Option<ClipboardContent> {
        get_clipboard_content(MOST)
    }
    fn write(&self, content: &ClipboardContent) {
        set_clipboard_content(content);
    }
}

pub struct Copies {
    board: Box<dyn Board + Send>,
    seen: u32,
    /// Fingerprint of what both PCs have.
    both: u64,
}

fn fingerprint(content: &ClipboardContent) -> u64 {
    let mut hash = DefaultHasher::new();
    match content {
        ClipboardContent::Text(text) => text.hash(&mut hash),
        ClipboardContent::ImageDib(image) => image.hash(&mut hash),
    }
    hash.finish()
}

impl Copies {
    /// `now`: what is on the clipboard already counts as just copied.
    pub fn new(board: Box<dyn Board + Send>, now: bool) -> Self {
        let seen = board.number().wrapping_sub(now.into());
        Self { board, seen, both: 0 }
    }

    /// What was copied here since the last call, ready to send.
    pub fn copied(&mut self) -> Option<Vec<u8>> {
        let number = self.board.number();
        if std::mem::replace(&mut self.seen, number) == number {
            return None;
        }
        let content = self.board.read()?;
        let print = fingerprint(&content);
        if std::mem::replace(&mut self.both, print) == print {
            return None;
        }
        let (kind, data) = match &content {
            ClipboardContent::Text(text) => (0, text.as_bytes()),
            ClipboardContent::ImageDib(image) => (1, &image[..]),
        };
        Some([&[kind], &zstd::bulk::compress(data, 1).ok()?[..]].concat())
    }

    /// Something was copied on the other PC.
    pub fn arrived(&mut self, message: &[u8]) {
        let Some((kind, data)) = message.split_first() else { return };
        let Ok(data) = zstd::bulk::decompress(data, MOST) else { return };
        let content = match kind {
            _ if data.is_empty() => return,
            0 => ClipboardContent::Text(String::from_utf8_lossy(&data).into_owned()),
            1 => ClipboardContent::ImageDib(data),
            _ => return,
        };
        self.both = fingerprint(&content);
        self.board.write(&content);
        self.seen = self.board.number();
    }
}

/// Runs until nothing can arrive any more. `on` tells whether the user wants this right now.
pub fn share(board: Box<dyn Board + Send>, now: bool, arrivals: Receiver<Vec<u8>>, on: impl Fn() -> bool, send: impl Fn(&[u8])) {
    let mut copies = Copies::new(board, now);
    loop {
        match arrivals.recv_timeout(Duration::from_millis(100)) {
            Ok(message) if on() => copies.arrived(&message),
            Err(RecvTimeoutError::Disconnected) => return,
            _ => {}
        }
        if let Some(message) = copies.copied().filter(|_| on()) {
            send(&message);
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    pub struct Paper(Arc<Mutex<(u32, Option<ClipboardContent>)>>);

    impl Board for Paper {
        fn number(&self) -> u32 {
            self.0.lock().unwrap().0
        }
        fn read(&self) -> Option<ClipboardContent> {
            self.0.lock().unwrap().1.clone()
        }
        fn write(&self, content: &ClipboardContent) {
            let number = self.number() + 1;
            *self.0.lock().unwrap() = (number, Some(content.clone()));
        }
    }

    pub fn text(s: &str) -> ClipboardContent {
        ClipboardContent::Text(s.into())
    }

    #[test]
    fn a_copy_appears_on_the_other_pc_and_does_not_come_back() {
        let (laptop, pc) = (Paper::default(), Paper::default());
        laptop.write(&text("before"));
        pc.write(&text("old"));
        let (mut here, mut there) = (Copies::new(Box::new(laptop.clone()), true), Copies::new(Box::new(pc.clone()), false));
        assert_eq!(there.copied(), None, "the PC's old clipboard must not replace the laptop's");
        there.arrived(&here.copied().expect("the laptop brings its clipboard along"));
        assert_eq!(pc.read(), Some(text("before")));
        assert_eq!((here.copied(), there.copied()), (None, None));

        let image = ClipboardContent::ImageDib((0..200_000u32).map(|i| (i / 999) as u8).collect());
        pc.write(&image);
        let message = there.copied().unwrap();
        assert!(message.len() < 20_000, "{} bytes", message.len());
        here.arrived(&message);
        assert_eq!(laptop.read(), Some(image));
        assert_eq!((here.copied(), there.copied()), (None, None));
    }

    #[test]
    fn a_program_that_rewrites_the_clipboard_starts_no_endless_loop() {
        let laptop = Paper::default();
        let mut here = Copies::new(Box::new(laptop.clone()), false);
        let mut there = Copies::new(Box::new(Paper::default()), true);
        there.board.write(&text("x"));
        here.arrived(&there.copied().unwrap());
        laptop.write(&text("x"));
        assert_eq!(here.copied(), None);
        laptop.write(&text("y"));
        assert!(here.copied().is_some());
        laptop.write(&text("x"));
        assert!(here.copied().is_some(), "copied again by the user");
    }

    #[test]
    fn nonsense_changes_nothing() {
        let laptop = Paper::default();
        let mut here = Copies::new(Box::new(laptop.clone()), false);
        for message in [&[][..], &[0], &[0, 1, 2, 3], &[7, 40, 181, 47, 253]] {
            here.arrived(message);
        }
        assert_eq!(laptop.number(), 0);
    }
}
