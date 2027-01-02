//! Everything the two PCs say to each other.

use serde::{de::DeserializeOwned, Deserialize, Serialize};

pub fn encode<T: Serialize>(message: &T) -> Vec<u8> {
    postcard::to_allocvec(message).expect("plain data always encodes")
}

pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Option<T> {
    postcard::from_bytes(bytes).ok()
}

/// A message with raw data behind it.
pub fn split<T: DeserializeOwned>(bytes: &[u8]) -> Option<(T, &[u8])> {
    postcard::take_from_bytes(bytes).ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Codec {
    H264,
    Hevc,
}

/// Viewer to PC, on the control lane.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ToHost {
    Hello(Hello),
    Settings(Settings),
    SwitchMonitor,
    /// The decoder lost its place and needs a picture that stands on its own.
    Refresh,
    Key(InputKeyEvent),
    /// 0 left, 1 right, 2 middle, 3 back, 4 forward.
    Button { button: u8, down: bool, motion: Motion },
    /// 120 is one notch.
    Wheel { x: i16, y: i16, motion: Motion },
    Gamepad(InputGamepadEvent),
    /// How the viewer is doing, for the log on the PC.
    Report(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hello {
    pub name: String,
    /// Pictures per second the viewer's screen can show.
    pub hz: u16,
    /// Whether it can lay exact tiles over the video.
    pub tiles: bool,
    pub settings: Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub codec: Codec,
    pub max_kbps: u32,
    /// Desktop size to switch the PC to; `None` leaves it alone.
    pub size: Option<(u16, u16)>,
    pub smooth_first: bool,
    pub lock_bitrate: bool,
    pub sound: bool,
    pub clipboard: bool,
}

/// PC to viewer, on the control lane.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ToClient {
    Cursor(Cursor),
    Shape(CursorShape),
    Rumble { large: u8, small: u8 },
    /// Why there is no picture. The next picture settles it.
    Trouble(String),
    /// Whether Windows ignores what the viewer clicks and types.
    Ignored(bool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub visible: bool,
    /// A game holds the mouse: send movement instead of positions.
    pub grabbed: bool,
    pub at: (u16, u16),
}

/// A pointer picture exactly as Windows hands it out (DXGI_OUTDUPL_POINTER_SHAPE_INFO).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorShape {
    pub kind: u32,
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub hot: (i32, i32),
    pub data: Vec<u8>,
}

/// Datagrams: the newest one is all that counts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Quick {
    Motion(Motion),
    Got(Got),
    Sound(Vec<u8>),
}

/// The viewer's receipt: the newest message that arrived on the video lane and on the tiles lane,
/// and the newest one from the video lane that is on the screen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Got {
    pub video: u32,
    pub tiles: u32,
    pub shown: u32,
}

/// Put before the data on the picture lanes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Head {
    /// Counts the messages on this lane, for the receipt.
    pub id: u32,
    /// Which picture of the screen this comes from.
    pub scene: u32,
    /// The PC's own clock when this left, in microseconds. It starts anywhere and wraps around.
    pub sent: u32,
    /// How long before that the picture had appeared on the PC, in tenths of a millisecond.
    pub age: u16,
    pub load: Load,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Load {
    /// A whole picture as video, with one bit per tile that is new in it.
    Video { codec: Codec, key: bool, width: u16, height: u16, changed: Vec<u8> },
    /// Exact tiles: place on the grid and size of each one's data.
    Tiles(Vec<(u16, u32)>),
}

/// Where the mouse is and how far it has moved in total, so a lost datagram loses nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Motion {
    pub seq: u32,
    pub grabbed: bool,
    /// 0 to 65535 across the shared screen.
    pub at: (u16, u16),
    pub total: (i32, i32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Move {
    To(u16, u16),
    By(i32, i32),
}

/// Turns motions, which may be lost or late, into mouse movement on the PC.
#[derive(Default)]
pub struct MotionTracker {
    last: Option<Motion>,
}

impl MotionTracker {
    pub fn moved(&mut self, m: Motion) -> Option<Move> {
        let Some(last) = self.last.replace(m) else {
            return (!m.grabbed).then_some(Move::To(m.at.0, m.at.1));
        };
        if m.seq.wrapping_sub(last.seq) as i32 <= 0 {
            self.last = Some(last);
            return None;
        }
        if m.grabbed {
            let by = (m.total.0.wrapping_sub(last.total.0), m.total.1.wrapping_sub(last.total.1));
            return (by != (0, 0)).then_some(Move::By(by.0, by.1));
        }
        (last.grabbed || m.at != last.at).then_some(Move::To(m.at.0, m.at.1))
    }

    /// Movement to make before a click and after it.
    pub fn clicked(&mut self, m: Motion) -> (Option<Move>, Option<Move>) {
        match self.last {
            // Newer motions overtook this click: make it where the user made it, then go back.
            Some(last) if m.seq.wrapping_sub(last.seq) as i32 <= 0 => {
                let away = !m.grabbed && !last.grabbed && m.at != last.at;
                (away.then_some(Move::To(m.at.0, m.at.1)), away.then_some(Move::To(last.at.0, last.at.1)))
            }
            _ => (self.moved(m), None),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputKeyEvent {
    pub vk_code: u16,
    pub scan_code: u16,
    pub pressed: bool,
    pub extended: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputGamepadEvent {
    pub controller_index: u8,
    pub buttons: u16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub thumb_lx: i16,
    pub thumb_ly: i16,
    pub thumb_rx: i16,
    pub thumb_ry: i16,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seq: u32, x: u16, y: u16) -> Motion {
        Motion { seq, grabbed: false, at: (x, y), total: (0, 0) }
    }

    fn by(seq: u32, x: i32, y: i32) -> Motion {
        Motion { seq, grabbed: true, at: (0, 0), total: (x, y) }
    }

    #[test]
    fn messages_survive_the_trip_and_garbage_is_refused() {
        let hello = ToHost::Hello(Hello {
            name: "laptop".into(),
            hz: 60,
            tiles: true,
            settings: Settings { codec: Codec::Hevc, max_kbps: 10_000, size: Some((1920, 1080)), smooth_first: false, lock_bitrate: false, sound: true, clipboard: true },
        });
        assert_eq!(decode::<ToHost>(&encode(&hello)), Some(hello.clone()));
        let load = Load::Video { codec: Codec::Hevc, key: true, width: 2560, height: 1440, changed: vec![1; 110] };
        let head = Head { id: 9, scene: 12, sent: u32::MAX, age: 70, load };
        assert_eq!(decode::<Head>(&encode(&head)), Some(head));
        assert_eq!(decode::<ToHost>(&encode(&hello)[..5]), None);
        assert_eq!(decode::<Quick>(&[250, 1, 2, 3]), None);
    }

    #[test]
    fn a_picture_head_stops_where_the_picture_starts() {
        let head = Head { id: 1, scene: 1, sent: 5, age: 0, load: Load::Tiles(vec![(3, 2)]) };
        let mut message = encode(&head);
        message.extend([0xAA, 0xBB]);
        assert_eq!(split::<Head>(&message), Some((head, &[0xAA, 0xBB][..])));
    }

    #[test]
    fn a_lost_motion_loses_no_movement_and_a_late_one_is_ignored() {
        let mut t = MotionTracker::default();
        assert_eq!(t.moved(by(1, 10, 0)), None, "nothing to compare with yet");
        assert_eq!(t.moved(by(4, 25, -5)), Some(Move::By(15, -5)));
        assert_eq!(t.moved(by(3, 20, -5)), None);
        assert_eq!(t.moved(by(5, 25, -5)), None, "the mouse stood still");
        assert_eq!(t.moved(at(6, 100, 200)), Some(Move::To(100, 200)));
        assert_eq!(t.moved(at(7, 100, 200)), None);
    }

    #[test]
    fn a_late_click_lands_where_it_was_made_and_the_pointer_returns() {
        let mut t = MotionTracker::default();
        t.moved(at(1, 10, 10));
        assert_eq!(t.clicked(at(2, 20, 20)), (Some(Move::To(20, 20)), None));
        t.moved(at(5, 90, 90));
        assert_eq!(t.clicked(at(3, 30, 30)), (Some(Move::To(30, 30)), Some(Move::To(90, 90))));
        assert_eq!(t.clicked(at(5, 90, 90)), (None, None));
    }

    #[test]
    fn a_shot_in_a_game_counts_the_movement_before_it() {
        let mut t = MotionTracker::default();
        t.moved(by(1, 0, 0));
        assert_eq!(t.clicked(by(4, 30, 0)), (Some(Move::By(30, 0)), None));
        assert_eq!(t.moved(by(3, 20, 0)), None);
        assert_eq!(t.clicked(by(2, 10, 0)), (None, None), "that movement is already in");
        assert_eq!(t.moved(by(6, 31, 1)), Some(Move::By(1, 1)));
    }

    #[test]
    fn grabbing_the_mouse_does_not_make_it_jump() {
        let mut t = MotionTracker::default();
        t.moved(Motion { seq: 1, grabbed: false, at: (5, 5), total: (4000, 4000) });
        assert_eq!(t.moved(Motion { seq: 2, grabbed: true, at: (5, 5), total: (4003, 4000) }), Some(Move::By(3, 0)));
        assert_eq!(t.moved(Motion { seq: 3, grabbed: false, at: (5, 5), total: (4003, 4000) }), Some(Move::To(5, 5)));
    }
}
