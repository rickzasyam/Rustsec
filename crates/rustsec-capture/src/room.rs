//! Room for the network. Windows and Tailscale pass every packet on in threads of normal priority: behind
//! a render that fills the processor they come 5 to 100 ms late, however quick Rustsec itself is.

use crate::rights::mine;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;
use windows::core::Owned;
use windows::Win32::Foundation::{FILETIME, HANDLE};
use windows::Win32::System::ProcessStatus::K32EnumProcesses;
use windows::Win32::System::Threading::*;

/// While this exists, programs that fill the processor wait for all others.
pub struct Room {
    waiting: Arc<AtomicUsize>,
    /// The thread ends with it.
    _stay: Sender<()>,
}

impl Room {
    pub fn keep() -> Self {
        let (stay, left) = channel();
        let waiting = Arc::new(AtomicUsize::new(0));
        let count = waiting.clone();
        std::thread::spawn(move || {
            let mut queue = Queue::default();
            loop {
                count.store(queue.look(), Ordering::Relaxed);
                if left.recv_timeout(Duration::from_secs(1)) != Err(RecvTimeoutError::Timeout) {
                    break;
                }
            }
        });
        Self { waiting, _stay: stay }
    }

    /// How many programs have to wait.
    pub fn waiting(&self) -> usize {
        self.waiting.load(Ordering::Relaxed)
    }
}

/// Dropping it lets all programs go on.
#[derive(Default)]
struct Queue {
    programs: HashMap<u32, Program>,
    /// How much of its time the processor was idle, and all its time, when we looked last.
    time: (u64, u64),
}

struct Program {
    handle: Owned<HANDLE>,
    used: u64,
    waits: bool,
}

/// In units of 100 ns, added up over all processors.
fn time(t: FILETIME) -> u64 {
    u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime)
}

impl Program {
    /// Not the ones that belong to somebody else. Windows says no to most of them by itself, but not to
    /// an administrator.
    fn open(id: u32) -> Option<Self> {
        let rights = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_INFORMATION;
        let handle = unsafe { Owned::new(OpenProcess(rights, false, id).ok()?) };
        if !mine(id) {
            return None;
        }
        let mut new = Self { handle, used: 0, waits: false };
        new.used();
        Some(new)
    }

    /// What it has used of the processor since the last time.
    fn used(&mut self) -> u64 {
        let [mut begun, mut ended, mut kernel, mut user] = [FILETIME::default(); 4];
        let _ = unsafe { GetProcessTimes(*self.handle, &mut begun, &mut ended, &mut kernel, &mut user) };
        let now = time(kernel) + time(user);
        now.saturating_sub(std::mem::replace(&mut self.used, now))
    }

    /// A program that has chosen a priority itself keeps it.
    fn set(&mut self, waits: bool) {
        let (from, to) = if waits { (NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS) } else { (BELOW_NORMAL_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS) };
        let done = unsafe { GetPriorityClass(*self.handle) == from.0 && SetPriorityClass(*self.handle, to).is_ok() };
        self.waits = waits && done;
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        if self.waits {
            self.set(false);
        }
    }
}

impl Queue {
    /// Looks at every program that runs, and says how many have to wait.
    fn look(&mut self) -> usize {
        let (mut ids, mut size) = ([0; 4096], 0);
        let [mut idle, mut kernel, mut user] = [FILETIME::default(); 3];
        unsafe {
            let _ = K32EnumProcesses(ids.as_mut_ptr(), size_of_val(&ids) as u32, &mut size);
            let _ = GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user));
        }
        // Windows counts the idle time as the kernel's.
        let now = (time(idle), time(kernel) + time(user));
        let last = std::mem::replace(&mut self.time, now);
        self.sort(&ids[..size as usize / 4], now.0.saturating_sub(last.0), now.1.saturating_sub(last.1));
        self.programs.values().filter(|p| p.waits).count()
    }

    /// `all` is the time that the processor had since the last look, `idle` the part of it that nobody needed.
    fn sort(&mut self, ids: &[u32], idle: u64, all: u64) {
        self.programs.retain(|id, _| ids.contains(id));
        for &id in ids {
            if !self.programs.contains_key(&id) {
                self.programs.extend(Program::open(id).map(|new| (id, new)));
            }
        }
        let mut programs: Vec<_> = self.programs.values_mut().map(|p| (p.used(), p)).collect();
        programs.sort_by_key(|(used, _)| Reverse(*used));
        let now: Vec<_> = programs.iter().map(|(used, p)| (*used, p.waits)).collect();
        for ((_, program), waits) in programs.into_iter().zip(choose(&now, idle, all)) {
            if program.waits != waits {
                program.set(waits);
            }
        }
    }
}

/// Who has to wait. Of each program, the biggest first, it takes what it used and whether it waits already.
fn choose(programs: &[(u64, bool)], idle: u64, all: u64) -> Vec<bool> {
    let full = idle * 5 < all;
    let behind: u64 = programs.iter().filter(|(_, waits)| *waits).map(|(used, _)| used).sum();
    let mut ahead = all.saturating_sub(idle + behind);
    let wait = |&(used, waits): &(u64, bool)| {
        let big = used * 100 > all;
        if waits {
            // While the processor is full, a program that waits may look calm only because it gets nothing.
            return full || big;
        }
        let waits = full && big && ahead * 2 > all;
        if waits {
            ahead = ahead.saturating_sub(used);
        }
        waits
    };
    programs.iter().map(wait).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::time::Instant;

    struct Running(Child);

    impl Running {
        fn new(what: &str) -> Self {
            let flags = CREATE_NO_WINDOW | NORMAL_PRIORITY_CLASS;
            Self(Command::new("cmd").args(["/c", what]).creation_flags(flags.0).stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap())
        }

        fn waits(&self) -> bool {
            unsafe { GetPriorityClass(HANDLE(self.0.as_raw_handle())) == BELOW_NORMAL_PRIORITY_CLASS.0 }
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
        }
    }

    #[test]
    fn the_biggest_wait_until_the_others_need_less_than_half() {
        let (still, waits) = (false, true);
        assert_eq!(choose(&[(900, still), (50, still)], 0, 1000), [waits, still], "a render lets the rest go first");
        assert_eq!(choose(&[(25, still); 40], 0, 1000).iter().filter(|w| **w).count(), 20, "many small ones fill it too");
        assert_eq!(choose(&[(700, still), (50, still)], 250, 1000), [still, still], "there is room for everybody");
        assert_eq!(choose(&[(700, waits), (250, still)], 0, 1000), [waits, still], "a program that is just being opened");
        assert_eq!(choose(&[(900, still), (0, waits)], 0, 1000), [waits, waits], "it gets nothing, that is not calm");
        assert_eq!(choose(&[(600, waits)], 300, 1000), [waits], "without it the processor would be full again");
        assert_eq!(choose(&[(5, waits)], 900, 1000), [still], "it has calmed down");
    }

    /// As administrator Rustsec could make Windows itself wait.
    #[test]
    fn what_belongs_to_somebody_else_never_waits() {
        let list = Command::new("tasklist").args(["/fi", "imagename eq winlogon.exe", "/fo", "csv", "/nh"]).output().unwrap();
        let list = String::from_utf8_lossy(&list.stdout);
        let windows = list.split('"').nth(3).unwrap().parse().unwrap();
        assert!(Program::open(windows).is_none());
        assert!(Program::open(std::process::id()).is_some());
    }

    #[test]
    fn a_program_that_fills_the_processor_waits_for_the_others() {
        let (busy, calm) = (Running::new("for /l %i in (1,0,2) do @rem"), Running::new("pause"));
        let processors = std::thread::available_parallelism().unwrap().get() as u64;
        let (mut queue, mut last) = (Queue::default(), Instant::now());
        let mut look = |queue: &mut Queue, full: bool| {
            std::thread::sleep(Duration::from_millis(300));
            let all = last.elapsed().as_nanos() as u64 / 100 * processors;
            last = Instant::now();
            queue.sort(&[busy.0.id(), calm.0.id()], if full { 0 } else { all }, all);
            (busy.waits(), calm.waits())
        };
        look(&mut queue, true);
        assert_eq!(look(&mut queue, false), (false, false));
        assert_eq!(look(&mut queue, true), (true, false));
        queue.sort(&[calm.0.id()], 0, 1);
        assert!(!busy.waits(), "it is no longer in the list");
        look(&mut queue, true);
        assert_eq!(look(&mut queue, true), (true, false));
        drop(queue);
        assert!(!busy.waits(), "nobody watches any more");
    }
}
