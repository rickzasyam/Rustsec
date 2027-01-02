//! Windows lets no program use the windows of one with more rights: clicks and keys for those vanish
//! without an error. The Task Manager and many installers run as administrator, Rustsec usually does not.

use anyhow::Result;
use std::process::{Child, Command};
use std::time::{Duration, Instant};
use windows::core::{w, Owned, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HANDLE, HWND, POINT};
use windows::Win32::Security::*;
use windows::Win32::System::SystemServices::SECURITY_MANDATORY_HIGH_RID;
use windows::Win32::System::Threading::{OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NO_CONSOLE, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetForegroundWindow, GetShellWindow, GetWindowThreadProcessId, SetForegroundWindow, WindowFromPoint, GA_ROOT, SW_SHOWNORMAL,
};

/// Whether the window at this pixel belongs to a program with more rights than this one. Windows
/// ignores clicks on it. While such a window is in front (no pixel), it ignores every click and
/// every key that this program plays, wherever it is meant to go.
pub fn outranked(place: Option<(i32, i32)>) -> bool {
    let mut process = 0;
    unsafe { GetWindowThreadProcessId(place.map_or_else(|| GetForegroundWindow(), window), Some(&mut process)) };
    outranks(process)
}

/// Puts the window at this pixel in front, or the desktop.
pub fn raise(place: Option<(i32, i32)>) {
    let window = place.map_or_else(|| unsafe { GetShellWindow() }, window);
    let _ = unsafe { SetForegroundWindow(window) };
    // Windows refuses if somebody in front of this PC used the mouse last. A program that has just
    // been started may still do it.
    if outranked(None) && raise_anew(window).is_ok() {
        let begun = Instant::now();
        while outranked(None) && begun.elapsed() < Duration::from_secs(1) {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

fn raise_anew(window: HWND) -> Result<Child> {
    Ok(Command::new(std::env::current_exe()?).args([RAISE, &(window.0 as isize).to_string()]).spawn()?)
}

const RAISE: &str = "raise";

/// Whether this program was only started to put a window in front. Then it has done so.
pub fn only_raises(args: &[String]) -> bool {
    let yes = args.len() == 2 && args[0] == RAISE;
    if yes {
        let _ = unsafe { SetForegroundWindow(HWND(args[1].parse::<isize>().unwrap_or(0) as _)) };
    }
    yes
}

fn window((x, y): (i32, i32)) -> HWND {
    unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) }
}

/// Not if Windows does not tell: a wrong alarm would be worse.
fn outranks(process: u32) -> bool {
    rank(process) > rank(std::process::id())
}

/// Windows calls it the integrity level.
fn rank(process: u32) -> Option<u32> {
    let found = token(process, TokenIntegrityLevel)?;
    unsafe { Some(*GetSidSubAuthority((*found.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid, 0)) }
}

/// Whether that program belongs to the user of this one.
pub fn mine(process: u32) -> bool {
    let user = |process| token(process, TokenUser);
    let (Some(theirs), Some(ours)) = (user(process), user(std::process::id())) else { return false };
    let id = |found: &[u64; 16]| unsafe { (*found.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    unsafe { EqualSid(id(&theirs), id(&ours)) }.is_ok()
}

/// What Windows has noted about the rights of a program. In a box, because it may point into itself.
fn token(process: u32, what: TOKEN_INFORMATION_CLASS) -> Option<Box<[u64; 16]>> {
    let (mut token, mut found, mut size) = (HANDLE::default(), Box::new([0; 16]), 0);
    unsafe {
        let process = Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process).ok()?);
        OpenProcessToken(*process, TOKEN_QUERY, &mut token).ok()?;
        let token = Owned::new(token);
        GetTokenInformation(*token, what, Some(found.as_mut_ptr().cast()), size_of_val(&*found) as u32, &mut size).ok()?;
    }
    Some(found)
}

/// Whether this program runs as administrator. `None` if its user may not do that at all.
pub fn admin() -> Option<bool> {
    let me = std::process::id();
    if rank(me)? >= SECURITY_MANDATORY_HIGH_RID as u32 {
        return Some(true);
    }
    // Windows keeps the other half of an administrator's rights back until the user asks for it.
    (token(me, TokenElevationType)?[0] as i32 == TokenElevationTypeLimited.0).then_some(false)
}

/// Starts this program once more, as administrator. An error if the user says no.
pub fn start_as_admin(args: &str) -> Result<()> {
    start(w!("runas"), args)
}

fn start(verb: PCWSTR, args: &str) -> Result<()> {
    let (exe, args) = (HSTRING::from(std::env::current_exe()?.as_path()), HSTRING::from(args));
    let mut start = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        // This one may end right after it, and nobody may be here to close a window that tells of an error.
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI | SEE_MASK_NO_CONSOLE,
        lpVerb: verb,
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    Ok(unsafe { ShellExecuteExW(&mut start)? })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without more rights: nobody is here to allow them.
    #[test]
    fn a_program_starts_itself_again() {
        let file = std::env::temp_dir().join("rustsec-started-again");
        if std::env::args().any(|a| a == "again") {
            return std::fs::write(file, "here").unwrap();
        }
        let _ = std::fs::remove_file(&file);
        assert!(start(w!("nonsense"), "").is_err(), "the first one would end, and nothing would run");
        start(w!("open"), "--exact rights::tests::a_program_starts_itself_again --skip again").unwrap();
        let begun = Instant::now();
        while !file.exists() {
            assert!(begun.elapsed() < Duration::from_secs(10), "it never came");
            std::thread::sleep(Duration::from_millis(20));
        }
        std::fs::remove_file(file).unwrap();
    }

    /// Runs twice: the second time it is started for a window, here for one that does not exist.
    #[test]
    fn a_program_started_to_raise_a_window_does_nothing_else() {
        let args: Vec<_> = std::env::args().skip(1).collect();
        if args.len() == 2 && args[0] == RAISE {
            return assert!(only_raises(&args), "a second Rustsec would start");
        }
        assert!(raise_anew(HWND(1 as _)).unwrap().wait().unwrap().success());
        assert!(!only_raises(&[]) && !only_raises(&["--minimized".into()]), "Rustsec would never start");
    }

    /// Runs twice: the second time as a program with fewer rights, which the first one starts.
    #[test]
    fn a_program_knows_who_has_more_rights() {
        let me = std::process::id();
        if let Ok(other) = std::env::var("RUSTSEC_TEST_OTHER") {
            assert!(outranks(other.parse().unwrap()), "clicks for it vanish, and nobody is told");
            assert!(!outranks(me));
            return;
        }
        let low = std::env::temp_dir().join(format!("rustsec-rights-{me}.exe"));
        std::fs::copy(std::env::current_exe().unwrap(), &low).unwrap();
        let marked = Command::new("icacls").arg(&low).args(["/setintegritylevel", "low"]).output().unwrap();
        let again = Command::new(&low).args(["--exact", "rights::tests::a_program_knows_who_has_more_rights"]).env("RUSTSEC_TEST_OTHER", me.to_string()).output();
        std::fs::remove_file(&low).unwrap();
        let (marked, again) = (marked.status.success(), again.unwrap());
        assert!(marked && again.status.success(), "{}", String::from_utf8_lossy(&again.stdout));
        assert!(!outranks(me) && !outranks(0));
    }
}
