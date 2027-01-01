//! Keeping the taskbar calm. Many programs want to come to the front with everything they open. While the user is somewhere
//! else Windows doesn't let them, and makes their button blink red instead. That goes on for three seconds even when it's
//! stopped at once. So a button that's about to blink because of Claude is away at that moment.
use crate::{start, win};
use std::path::Path;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// Otherwise a button stays red until the user clicks on it.
pub fn stop_blinking(h: HWND) {
    let f = FLASHWINFO { cbSize: size_of::<FLASHWINFO>() as u32, hwnd: h, dwFlags: FLASHW_STOP, uCount: 0, dwTimeout: 0 };
    let _ = unsafe { FlashWindowEx(&f) };
}

/// Whether nobody can see that a window's button is away, because the taskbar has one icon for all windows of a program, and
/// that stays. Otherwise all the icons would move aside and back, which is worse than one that blinks.
fn is_not_missed(h: HWND) -> bool {
    let advanced = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced";
    // The same for the other monitors, which can also show only what's open on them.
    if ["TaskbarGlomLevel", "MMTaskbarGlomLevel", "MMTaskbarMode"].iter().any(|name| start::setting(advanced, name).unwrap_or(0) != 0) {
        return false;
    }
    let program = win::path_of(h);
    !program.is_empty() && (is_pinned(&program) || win::all().into_iter().any(|w| w != h && win::has_button(w) && win::path_of(w) == program))
}

/// Whether a program is pinned to the taskbar: then one of the shortcuts there leads to it.
fn is_pinned(program: &str) -> bool {
    let Some(data) = std::env::var_os("APPDATA") else { return false };
    let shortcuts = std::fs::read_dir(Path::new(&data).join("Microsoft\\Internet Explorer\\Quick Launch\\User Pinned\\TaskBar"));
    shortcuts.into_iter().flatten().flatten().any(|f| std::fs::read(f.path()).is_ok_and(|f| leads_to(&f, program)))
}

/// Whether the name of a program's file is in a shortcut, in one of the two ways in which Windows writes texts there.
fn leads_to(shortcut: &[u8], program: &str) -> bool {
    let Some(name) = Path::new(program).file_name() else { return false };
    let (name, shortcut) = (format!("\\{}", name.to_string_lossy()).to_lowercase(), shortcut.to_ascii_lowercase());
    let wide: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
    [name.as_bytes(), &wide].iter().any(|n| shortcut.windows(n.len()).any(|part| part == *n))
}

/// The button of a window that's away, and for how long.
struct Away {
    h: HWND,
    until: Instant,
}

/// The taskbar's buttons. Those that are away come back when this is dropped.
pub struct Buttons {
    list: Option<ITaskbarList>,
    away: Vec<Away>,
    /// When they were sent away the last time.
    sent: Instant,
}

impl Buttons {
    pub fn new() -> Buttons {
        let list: Option<ITaskbarList> = unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER) }.ok();
        Buttons { list: list.filter(|l| unsafe { l.HrInit() }.is_ok()), away: vec![], sent: Instant::now() }
    }

    fn show(&self, h: HWND, on: bool) {
        if let Some(list) = self.list.as_ref().filter(|_| !on || !win::gone(h)) {
            let _ = unsafe { if on { list.AddTab(h) } else { list.DeleteTab(h) } };
        }
    }

    /// A program has made a window or, a little later, shown it. Next it'll want to come to the front with it.
    pub fn expect(&mut self, w: HWND, shown: bool) {
        // With a dialog, it's the button of the window it belongs to that blinks. Other windows get one of their own once
        // they're shown, and some only blink when they have loaded.
        let h = win::first_owner(w);
        let new = h == w;
        let known = self.away.iter().position(|a| a.h == h);
        if new && !shown || !new && known.is_none() && !(win::has_button(h) && is_not_missed(h)) {
            return;
        }
        let until = Instant::now() + ms(if new { 2000 } else if shown { 400 } else { 1500 });
        self.show(h, false);
        match known {
            Some(n) => self.away[n].until = until,
            None => self.away.push(Away { h, until }),
        }
    }

    /// A button blinked while it was away. With that over, it can come back.
    pub fn blinked(&mut self, h: HWND) {
        if let Some(a) = self.away.iter_mut().find(|a| a.h == h) {
            a.until = Instant::now() + ms(150);
        }
    }

    /// Has to be called all the time. Brings back what has been away long enough, and the button of the window in front.
    pub fn look_after(&mut self, front: HWND) {
        let now = Instant::now();
        // The taskbar brings a button back itself as soon as the window gets another title.
        let again = now - self.sent > ms(15);
        if again {
            self.sent = now;
        }
        for a in std::mem::take(&mut self.away) {
            if now >= a.until || a.h == front {
                self.show(a.h, true);
                continue;
            }
            if again {
                self.show(a.h, false);
            }
            self.away.push(a);
        }
    }
}

impl Drop for Buttons {
    fn drop(&mut self) {
        self.away.iter().for_each(|a| self.show(a.h, true));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shortcut_leads_to_its_program() {
        let plain = b"L\0\0\0...C:\\Program Files\\Mozilla Firefox\\firefox.exe\0\0".as_slice();
        let wide: Vec<u8> = "..\\..\\Mozilla Firefox\\Firefox.exe".encode_utf16().flat_map(u16::to_le_bytes).collect();
        for shortcut in [plain, &wide] {
            assert!(leads_to(shortcut, "C:\\Program Files\\Mozilla Firefox\\firefox.exe"));
            assert!(!leads_to(shortcut, "C:\\Windows\\notepad.exe"));
            assert!(!leads_to(shortcut, "C:\\Somewhere\\fox.exe"));
        }
        assert!(!leads_to(plain, ""));
    }

    #[test]
    #[ignore = "depends on what's pinned here"]
    fn what_is_pinned_here() {
        for program in std::env::var("PROGRAMS").unwrap_or_default().split(';') {
            println!("{program}: {}", is_pinned(program));
        }
    }
}
