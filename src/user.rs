//! Staying out of the user's way: noticing when they come into Claude's window, and giving them the
//! front back when a program takes it because of something Claude did.
use crate::desk::STOP;
use crate::taskbar::{self, Buttons};
use crate::uia::short;
use crate::{input, win};
use std::cell::RefCell;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::sleep;
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Input::*;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Default, Clone)]
pub struct User(Arc<Mutex<Turn>>);

/// The user's side of things while Claude does something, and for a while after that.
#[derive(Default)]
struct Turn {
    /// The window Claude works in, its program, and whether a call is running.
    h: HWND,
    process: u32,
    /// The programs Claude has worked in since this began. A dialog can be from another one than its window.
    programs: Vec<u32>,
    /// What has begun to blink in the taskbar, and when, as long as it's not clear why.
    blinking: Vec<(HWND, Instant)>,
    running: bool,
    /// While Claude is opening something: words that its window is likely to have in its title.
    opening: Option<String>,
    /// Whether the thread that looks after all this is there, and whether it has to stop because livedesk ends.
    watched: bool,
    over: bool,
    /// The window the user is in, whether that's the one Claude works in, and whether they came in just now.
    front: HWND,
    inside: bool,
    came: bool,
    /// Where their pointer is.
    mouse: POINT,
    /// When they last did anything, when they last went to another window (and to which one, if they clicked
    /// on it), and when they pressed something that can open one (so not when they were only typing).
    input: u32,
    switched: Option<(Instant, Option<HWND>)>,
    presses: Vec<Instant>,
    /// The windows that were there at first, and the one right above Claude's.
    windows: Vec<HWND>,
    above: Option<HWND>,
    /// What came to the front because of Claude and was sent back, whether that was right after Claude
    /// pressed something, and what hasn't been told yet.
    sent_back: Vec<(HWND, Instant, bool)>,
    news: Vec<HWND>,
    /// Since when no program may come to the front by itself.
    held: Option<Instant>,
}

unsafe impl Send for Turn {} // window handles are only numbers

/// When the user last pressed a key or moved the mouse. What Claude does isn't counted as input.
pub fn last_input() -> u32 {
    let mut i = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    let _ = unsafe { GetLastInputInfo(&mut i) };
    i.dwTime
}

/// Whether any program may come to the front right now. Windows only allows that a long time after the
/// user's last input, but some programs switch that rule off.
fn front_is_open() -> bool {
    let mut after = 0u32;
    let known = unsafe { SystemParametersInfoW(SPI_GETFOREGROUNDLOCKTIMEOUT, 0, Some(&mut after as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) };
    known.is_ok() && unsafe { GetTickCount() }.wrapping_sub(last_input()) >= after
}

/// Windows only lets the program with the latest input decide who's in front, so this sends an event
/// that does nothing: no move, no button.
fn have_a_say() {
    unsafe { SendInput(&[INPUT { r#type: INPUT_MOUSE, ..Default::default() }], size_of::<INPUT>() as i32) };
}

/// Whether the user is in a window and did something there in the last few seconds.
pub fn busy_in(h: HWND) -> bool {
    let now = unsafe { GetTickCount() };
    win::is_part_of(unsafe { GetForegroundWindow() }, h) && now.wrapping_sub(last_input()) < 4000
}

/// Where the user's own pointer is.
pub fn mouse() -> POINT {
    let mut p = POINT::default();
    let _ = unsafe { GetCursorPos(&mut p) };
    p
}

/// Waits for a moment in which the user isn't typing, though not forever. This only looks at when they last
/// pressed something, not at what.
pub fn wait_for_a_pause() {
    let (start, mut typed, mut before) = (Instant::now(), last_input(), mouse());
    while unsafe { GetTickCount() }.wrapping_sub(typed) < 1000 && start.elapsed() < Duration::from_secs(6) && !STOP.load(Ordering::Relaxed) {
        sleep(Duration::from_millis(10));
        let (now, latest) = (mouse(), last_input());
        if now == before {
            typed = latest; // it wasn't the mouse
        }
        before = now;
    }
}

impl User {
    fn turn(&self) -> MutexGuard<'_, Turn> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// From now on Claude opens something. Explorer does the opening.
    pub fn begin_opening(&self, words: &str) {
        self.begin(HWND::default());
        let mut t = self.turn();
        (t.process, t.opening) = (win::process_of(unsafe { GetShellWindow() }), Some(words.into()));
    }

    /// From now on Claude does something in this window.
    pub fn begin(&self, h: HWND) {
        let mut t = self.turn();
        if !t.watched {
            (t.switched, t.presses, t.sent_back) = (None, vec![], vec![]);
            (t.programs, t.blinking, t.mouse) = (vec![], vec![], mouse());
            // While nobody was watching, Windows went on collecting what was pressed. Asking for it here keeps an old
            // click from passing for a new one, as if the user had just come into a window themselves.
            let ago = unsafe { GetTickCount() }.wrapping_sub(last_input()) as u64;
            if pressed(&BUTTONS) | pressed(&SWITCHING) | pressed(&OPENING) && ago < JUST_NOW {
                t.presses.extend(Instant::now().checked_sub(Duration::from_millis(ago)));
            }
        }
        if !t.watched || t.came {
            t.front = unsafe { GetForegroundWindow() };
        }
        (t.h, t.process, t.running, t.opening) = (h, win::process_of(h), true, None);
        for program in [h, win::first_owner(h)].map(win::process_of) {
            if program != 0 && !t.programs.contains(&program) {
                t.programs.push(program);
            }
        }
        (t.inside, t.came) = (win::is_part_of(t.front, h), false);
        (t.input, t.windows) = (last_input(), win::all());
        t.above = win::above(h);
        if !std::mem::replace(&mut t.watched, true) {
            let user = self.clone();
            std::thread::spawn(move || user.look_after());
        }
    }

    /// Fails when the user has come into the window, or the call was cancelled.
    pub fn free(&self) -> Result<(), String> {
        let t = self.turn();
        if STOP.load(Ordering::Relaxed) {
            return Err("Stopped.".into());
        }
        if t.came || t.inside && last_input() != t.input { Err("The user came into this window, so it's theirs now.".into()) } else { Ok(()) }
    }

    /// Claude is about to press something. If any program may come to the front right now, this keeps
    /// them from it for a moment, so that the user doesn't lose a key while typing or a menu they have
    /// open.
    pub fn hold_front(&self) {
        if self.turn().held.is_some() || front_is_open() {
            self.hold_front_now();
        }
    }

    /// The same, also when Windows seems to keep everyone from it already. What the user has just pressed
    /// comes first, because that may bring a window to the front.
    pub fn hold_front_now(&self) {
        let start = Instant::now();
        while !self.turn().inside && self.turn().just_pressed() && start.elapsed() < Duration::from_millis(1500) {
            sleep(Duration::from_millis(5));
        }
        self.turn().hold_front();
    }

    /// For waiting until something has opened: goes on holding the front, but never waits for the user.
    pub fn go_on_holding(&self) {
        let mut t = self.turn();
        if !t.just_pressed() {
            t.hold_front();
        }
    }

    /// Whether a window is the one the user is in, going by what they did themselves.
    pub fn is_in(&self, h: HWND) -> bool {
        self.turn().front == h
    }

    pub fn windows_before(&self) -> Vec<HWND> {
        self.turn().windows.clone()
    }

    /// Claude is done for now. Says what came to the front by itself since the last time.
    pub fn end(&self) -> Vec<String> {
        let mut t = self.turn();
        t.running = false;
        let mut news = std::mem::take(&mut t.news);
        let program = t.process;
        drop(t);
        news.sort_by_key(|w| win::id(*w));
        news.dedup();
        let who = |w: HWND| if win::process_of(w) == program { "The program".into() } else { format!("{} \"{}\" ({})", win::app_of(w), short(&win::title_of(w), 90), win::id(w)) };
        let mut notes: Vec<String> = news.into_iter().map(|w| format!("{} came to the front by itself; the user got their own window back.", who(w))).collect();
        notes.dedup();
        notes
    }

    /// livedesk ends. Waits until everything is back that's kept away from the user.
    pub fn finish(&self) {
        self.turn().over = true;
        let start = Instant::now();
        while self.turn().watched && start.elapsed() < Duration::from_secs(1) {
            sleep(Duration::from_millis(2));
        }
    }

    /// Runs beside the calls until half a minute after Claude's last press, since programs can start slowly.
    fn look_after(&self) {
        let (ears, mut buttons) = (Ears::listen(), Buttons::new());
        loop {
            let mut t = self.turn();
            if t.over || !t.running && input::presses().last().is_none_or(|p| p.elapsed() > Duration::from_secs(30)) {
                drop(buttons); // first, because livedesk may be gone right after this
                t.let_front_go();
                t.watched = false;
                return;
            }
            t.watch(&ears, &mut buttons);
            let pause = if t.running { 2 } else { 10 };
            drop(t);
            // News about windows can't wait that long.
            unsafe { MsgWaitForMultipleObjectsEx(None, pause, QS_POSTMESSAGE | QS_SENDMESSAGE, MWMO_INPUTAVAILABLE) };
        }
    }
}

/// What has happened since the last time.
#[derive(Default)]
struct Heard {
    /// Whether a mouse button was pressed.
    click: bool,
    /// The windows that have begun to blink in the taskbar.
    blinking: Vec<HWND>,
    /// The windows that a program has made, and whether that was a while ago and it's showing them now.
    windows: Vec<(HWND, bool)>,
}

/// Hears every press of a mouse button, however short, every taskbar button that starts to blink, and every new window,
/// without delaying anything.
struct Ears {
    h: HWND,
    /// The number of the message with which Windows tells about the taskbar.
    shell: u32,
    hook: HWINEVENTHOOK,
}

thread_local!(static WINDOWS: RefCell<Vec<(HWND, bool)>> = const { RefCell::new(vec![]) });

extern "system" fn window_news(_: HWINEVENTHOOK, event: u32, h: HWND, object: i32, child: i32, _: u32, _: u32) {
    if event != EVENT_OBJECT_DESTROY && object == OBJID_WINDOW.0 && child == 0 && win::is_framed(h) {
        WINDOWS.with_borrow_mut(|all| all.push((h, event == EVENT_OBJECT_SHOW)));
    }
}

impl Ears {
    fn listen() -> Ears {
        extern "system" fn plain(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            unsafe { DefWindowProcW(h, m, w, l) }
        }
        unsafe {
            let class = WNDCLASSW { lpfnWndProc: Some(plain), lpszClassName: w!("livedesk"), ..Default::default() };
            RegisterClassW(&class);
            // A real window, though never shown: the other kind, for messages only, isn't told about the taskbar.
            let h = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, class.lpszClassName, w!(""), WS_POPUP, 0, 0, 0, 0, None, None, None, None).unwrap_or_default();
            let _ = Self::register(RIDEV_INPUTSINK, h);
            let _ = RegisterShellHookWindow(h);
            let hook = SetWinEventHook(EVENT_OBJECT_CREATE, EVENT_OBJECT_SHOW, None, Some(window_news), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
            Ears { h, shell: RegisterWindowMessageW(w!("SHELLHOOK")), hook }
        }
    }

    fn register(how: RAWINPUTDEVICE_FLAGS, h: HWND) -> windows::core::Result<()> {
        let mouse = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 2, dwFlags: how, hwndTarget: h };
        unsafe { RegisterRawInputDevices(&[mouse], size_of::<RAWINPUTDEVICE>() as u32) }
    }

    fn hear(&self) -> Heard {
        let (mut heard, mut m) = (Heard::default(), MSG::default());
        unsafe {
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                if m.message == WM_INPUT {
                    let (mut data, mut size) = (RAWINPUT::default(), size_of::<RAWINPUT>() as u32);
                    GetRawInputData(HRAWINPUT(m.lParam.0 as *mut _), RID_INPUT, Some(&mut data as *mut _ as *mut _), &mut size, size_of::<RAWINPUTHEADER>() as u32);
                    let presses = (RI_MOUSE_LEFT_BUTTON_DOWN | RI_MOUSE_RIGHT_BUTTON_DOWN | RI_MOUSE_MIDDLE_BUTTON_DOWN | RI_MOUSE_BUTTON_4_DOWN | RI_MOUSE_BUTTON_5_DOWN) as u16;
                    heard.click |= data.header.dwType == RIM_TYPEMOUSE.0 && data.data.mouse.Anonymous.Anonymous.usButtonFlags & presses != 0;
                } else if m.message == self.shell && m.wParam.0 as u32 == HSHELL_REDRAW | HSHELL_HIGHBIT {
                    heard.blinking.push(HWND(m.lParam.0 as *mut _));
                }
                DispatchMessageW(&m);
            }
        }
        // The same again in the plain way, for clicks that come from other programs or touch.
        heard.click |= pressed(&BUTTONS);
        heard.windows = WINDOWS.take();
        heard
    }
}

impl Drop for Ears {
    fn drop(&mut self) {
        let _ = Self::register(RIDEV_REMOVE, HWND::default());
        unsafe {
            let _ = UnhookWinEvent(self.hook);
            let _ = DeregisterShellHookWindow(self.h);
            let _ = DestroyWindow(self.h);
        }
    }
}

const BUTTONS: [VIRTUAL_KEY; 3] = [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON];
/// The keys that switch windows, and others that can open one.
const SWITCHING: [VIRTUAL_KEY; 3] = [VK_MENU, VK_LWIN, VK_RWIN];
const OPENING: [VIRTUAL_KEY; 3] = [VK_RETURN, VK_CONTROL, VK_SNAPSHOT];

/// Whether one of these is down, or was since the last time.
fn pressed(keys: &[VIRTUAL_KEY]) -> bool {
    keys.iter().filter(|k| unsafe { GetAsyncKeyState(k.0 as i32) } != 0).count() > 0
}

/// Whether a window came to the front because of Claude, going by how long ago Claude and the user
/// pressed something (in ms). `started` is for another program that only just started: how long ago,
/// and whether that was on behalf of Claude's. `open` means that Windows lets every program come to the
/// front, and `insists` that this window has been sent back a few times already. When in doubt, it was
/// the user.
fn because_of_claude(claude: &[u64], user: &[u64], same_program: bool, started: Option<(u64, bool)>, open: bool, insists: bool) -> bool {
    let cause = started.map_or(0, |s| s.0);
    let before = |all: &[u64]| all.iter().filter_map(|t| t.checked_sub(cause)).min().unwrap_or(u64::MAX);
    let (claude, user) = (before(claude), before(user));
    let (just_now, idle) = (claude < JUST_NOW, user > 3000);
    match started {
        Some((_, false)) => false,
        Some(_) => claude <= 3000 && (idle || claude < user) && !insists,
        None => just_now && (idle || same_program && open) || idle && (same_program || claude <= 3000) && !insists,
    }
}

/// How long ago each of these was, in ms.
fn ago(all: &[Instant]) -> Vec<u64> {
    all.iter().map(|t| t.elapsed().as_millis() as u64).collect()
}

/// So long after a press (in ms), what a program does is a reaction to it.
const JUST_NOW: u64 = 1000;

impl Turn {
    fn just_pressed(&self) -> bool {
        self.presses.last().is_some_and(|p| p.elapsed() < Duration::from_millis(600))
    }

    fn hold_front(&mut self) {
        if self.inside {
            return;
        }
        if self.held.is_none() {
            have_a_say();
            if unsafe { LockSetForegroundWindow(LSFW_LOCK) }.is_err() {
                return;
            }
        }
        self.held = Some(Instant::now());
    }

    fn let_front_go(&mut self) {
        if self.held.take().is_some() {
            let _ = unsafe { LockSetForegroundWindow(LSFW_UNLOCK) };
        }
    }

    /// Has to be called all the time. When a window comes to the front because of something Claude did,
    /// the user gets theirs back at once.
    fn watch(&mut self, ears: &Ears, buttons: &mut Buttons) {
        unsafe {
            let front = GetForegroundWindow(); // first, so that the click or key that brought it here isn't missed
            let (heard, switching) = (ears.hear(), pressed(&SWITCHING));
            let click = heard.click;
            self.calm_the_taskbar(buttons, heard);
            buttons.look_after(front);
            let before = std::mem::replace(&mut self.mouse, mouse());
            if self.mouse != before {
                input::user_moved([before, self.mouse]);
            }
            if pressed(&OPENING) | switching | click {
                self.presses.retain(|t| (50..60_000).contains(&t.elapsed().as_millis()));
                self.presses.push(Instant::now());
                self.let_front_go();
            }
            let since = self.held.map(|held| input::presses().last().map_or(held, |p| held.max(*p)));
            if since.is_some_and(|t| t.elapsed().as_millis() > JUST_NOW as u128) {
                self.let_front_go();
            }
            if switching {
                self.switched = Some((Instant::now(), None));
            }
            if click {
                let there = win::root(WindowFromPoint(mouse()));
                if there != self.front {
                    self.switched = Some((Instant::now(), Some(there).filter(|w| win::is_program(*w))));
                    // A busy window only comes to the front a while after the click, but it's theirs from now on.
                    self.came |= win::is_part_of(there, self.h);
                }
            }
            if self.came || front.is_invalid() {
                return;
            }
            if front == self.front {
                let above = win::above(self.h);
                if GetForegroundWindow() == front {
                    self.above = above;
                }
                return;
            }
            let switched = self.switched.filter(|s| s.0.elapsed() < Duration::from_millis(1000));
            let clicked = switched.and_then(|s| s.1);
            let by_user = switched.is_some() && clicked.is_none_or(|w| win::process_of(w) == win::process_of(front)) && !self.is_opened(front);
            let theirs = clicked.unwrap_or(self.front);
            let still_there = IsWindowVisible(theirs).as_bool() && !win::minimized(theirs);
            if by_user || !still_there || !self.is_claudes(front) {
                (self.front, self.inside) = (front, win::is_part_of(front, self.h));
                self.came = self.running && self.inside;
                return;
            }
            self.let_front_go();
            have_a_say();
            let _ = SetForegroundWindow(theirs);
            let place = if front == self.h { self.above } else { Some(self.h) }.filter(|w| IsWindow(Some(*w)).as_bool());
            let _ = SetWindowPos(front, Some(place.unwrap_or(theirs)), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
            let just_now = input::presses().last().is_some_and(|p| p.elapsed().as_millis() < JUST_NOW as u128);
            self.sent_back.push((front, Instant::now(), just_now));
            self.news.push(front);
        }
    }

    /// A program that wants to come to the front because of Claude and isn't let blinks in the taskbar instead, until the
    /// user clicks on it. This sees to it that they don't notice any of that.
    fn calm_the_taskbar(&mut self, buttons: &mut Buttons, heard: Heard) {
        for (w, shown) in heard.windows {
            let programs = [w, win::first_owner(w)].map(win::process_of);
            if !programs.iter().any(|p| self.programs.contains(p)) && !self.is_opened(w) {
                if !shown || !self.has_led_to(programs[0]) {
                    continue;
                }
                self.programs.push(programs[0]);
            }
            // The program the user is in may come to the front, so it doesn't blink. And this window may well be theirs.
            if !programs.contains(&win::process_of(self.front)) {
                buttons.expect(w, shown);
            }
        }
        let gave_back = self.sent_back.last().is_some_and(|s| s.1.elapsed() < Duration::from_secs(2));
        let mut all = std::mem::take(&mut self.blinking);
        all.extend(heard.blinking.into_iter().map(|h| (h, Instant::now())));
        all.retain(|(h, since)| {
            let claudes = self.programs.contains(&win::process_of(*h)) || self.is_opened(*h) || gave_back && *h == self.front;
            if claudes {
                taskbar::stop_blinking(*h);
                buttons.blinked(*h);
            }
            // When Claude opens something, its program isn't known at first.
            !claudes && since.elapsed() < Duration::from_secs(3)
        });
        self.blinking = all;
    }

    /// Whether a program has only just been started by the one Claude works in, and because of Claude.
    fn has_led_to(&self, program: u32) -> bool {
        let started = win::just_started(program, self.process).map(|(age, ours)| (age.as_millis() as u64, ours));
        started.is_some() && because_of_claude(&ago(&input::presses()), &ago(&self.presses), false, started, false, false)
    }

    /// Whether a window is new while Claude is opening something. Most likely it's what Claude opened then.
    fn is_opened(&self, h: HWND) -> bool {
        self.opening.is_some() && !self.windows.contains(&h)
    }

    /// Whether a window that's in front now is there because of Claude.
    fn is_claudes(&mut self, front: HWND) -> bool {
        let program = win::process_of(front);
        let same = program == self.process || win::root(front) == self.h; // a Store app's content is another program's window
        if win::out_of_reach(self.front) || !same && (program == win::process_of(self.front) && self.opening.is_none() || !win::is_program(front)) {
            return false;
        }
        self.sent_back.retain(|s| s.1.elapsed() < Duration::from_secs(10));
        let (presses, before) = (input::presses(), self.sent_back.iter().filter(|s| s.0 == front));
        // A program that takes the front again each time it loses it would go on doing so forever.
        if before.clone().filter(|s| presses.last().is_none_or(|p| s.1 > *p)).count() >= 8 {
            return false;
        }
        if self.is_opened(front) {
            return !self.just_pressed() || self.opening.as_ref().is_some_and(|words| win::fits(front, words));
        }
        // Coming back several times in a row is one attempt.
        let late: Vec<Instant> = before.filter(|s| !s.2).map(|s| s.1).collect();
        let attempts = (0..late.len()).filter(|n| *n == 0 || late[*n] - late[n - 1] > Duration::from_millis(500)).count();
        let started = win::just_started(program, self.process).filter(|_| !same).map(|(age, ours)| (age.as_millis() as u64, ours));
        because_of_claude(&ago(&presses), &ago(&self.presses), same, started, front_is_open(), attempts >= 2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_front_goes_back_only_when_claude_took_it() {
        let because = because_of_claude;
        let (closed, open) = (false, true);
        // The program Claude works in jumps forward at Claude's click, or a little later.
        assert!(because(&[20], &[], true, None, closed, false));
        assert!(because(&[400], &[], true, None, closed, true)); // and does so every time
        // The user had clicked something just before that. Normally only that click can have done it, like
        // one on a link that opens in the program Claude works in.
        assert!(!because(&[20], &[400], true, None, closed, false));
        assert!(because(&[20], &[400], true, None, open, true));
        assert!(!because(&[1500], &[250], true, None, open, false));
        // It comes forward by itself after loading for a while; the user is only reading or typing.
        assert!(because(&[8000], &[], true, None, closed, false));
        assert!(!because(&[8000], &[], true, None, closed, true)); // or the user has a way of switching that livedesk can't see
        // Claude opened a file; a program that was already running shows it.
        assert!(because(&[600], &[20_000], false, None, closed, false));
        assert!(!because(&[600], &[1500], false, None, closed, false)); // or did the user do that?
        assert!(!because(&[600], &[1500], false, None, open, false));
        assert!(!because(&[5000], &[20_000], false, None, closed, false));
        // Claude opened a file; the program for it was started 100 ms later and took 9 s.
        assert!(because(&[9100, 40], &[12_500, 700], false, Some((9000, true)), closed, false));
        // The user started it: their click came just before.
        assert!(!because(&[9900, 40], &[9200], false, Some((9000, true)), closed, false));
        // A game that the user's launcher started while Claude was busy.
        assert!(!because(&[9100, 40], &[15_000], false, Some((9000, false)), closed, false));
        assert!(!because(&[], &[], false, Some((9000, true)), closed, false));
    }
}
