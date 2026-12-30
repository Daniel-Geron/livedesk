//! Claude's own mouse and keyboard. Everything goes to one window; the user's pointer and the window
//! they're typing in are never touched.
//!
//! Every program thread has its own active window, keyboard focus and key state. So a window in the
//! background can have the focus inside its own thread while the user's window keeps the real one.
use crate::pointer;
use crate::win::*;
use std::sync::Mutex;
use std::thread::sleep;
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// When Claude did something to a window in the last minute. What happens right after that is probably
/// Claude's doing.
static PRESSES: Mutex<Vec<Instant>> = Mutex::new(vec![]);

pub fn note_press() {
    let mut all = PRESSES.lock().unwrap_or_else(|e| e.into_inner());
    all.retain(|t| t.elapsed() < Duration::from_secs(60));
    all.push(Instant::now());
}

pub fn presses() -> Vec<Instant> {
    PRESSES.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn thread_state(tid: u32) -> GUITHREADINFO {
    let mut g = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    let _ = unsafe { GetGUIThreadInfo(tid, &mut g) };
    g
}

/// The user is in another window of the same program thread. It has one focus, and it's theirs.
pub fn user_shares_focus(top: HWND) -> bool {
    let front = unsafe { GetForegroundWindow() };
    !front.is_invalid() && thread_of(front) == thread_of(top) && !is_part_of(front, top)
}

/// The window that should get keys: an open dialog if there is one, else the window itself.
fn keyed(top: HWND) -> HWND {
    let active = thread_state(thread_of(top)).hwndActive;
    if active != top && !active.is_invalid() && is_part_of(active, top) {
        return active;
    }
    if !blocked(top) {
        return top;
    }
    popups(top).into_iter().find(|p| has_title_bar(*p) && !blocked(*p)).unwrap_or(top)
}

/// The inner window of a Store app like Settings. Windows doesn't let others share its focus, but it
/// takes single keys that are sent straight to it.
fn store_app(top: HWND) -> Option<HWND> {
    if class_of(top) != "ApplicationFrameWindow" {
        return None;
    }
    unsafe { FindWindowExW(Some(top), None, w!("Windows.UI.Core.CoreWindow"), None) }.ok()
}

/// Gives the window the keyboard focus inside its own thread only.
pub fn focus_quietly(top: HWND) -> Result<(), String> {
    let h = keyed(top);
    if store_app(h).is_some() {
        return Ok(());
    }
    if user_shares_focus(h) && user_shares_focus(top) {
        return Err("The user is in another window of the same program, and the two share one keyboard focus.".into());
    }
    if unsafe { IsHungAppWindow(h) }.as_bool() {
        return Err("The window isn't responding.".into());
    }
    let tid = thread_of(h);
    let has_focus = |s: GUITHREADINFO| s.hwndActive == h && !s.hwndFocus.is_invalid();
    if root(unsafe { GetForegroundWindow() }) == h || has_focus(thread_state(tid)) {
        return Ok(());
    }
    unsafe {
        let me = GetCurrentThreadId();
        if !AttachThreadInput(me, tid, true).as_bool() {
            return Err(refused());
        }
        note_press(); // some programs want to come to the front already at this
        // A program that was started by the one the user is in may put a window in front once. Windows would do that
        // now, except while the front is locked. If it can't be locked, there's no such right left.
        let locked = LockSetForegroundWindow(LSFW_LOCK).is_ok();
        let _ = SetActiveWindow(h);
        // Most programs now put the focus in the right place themselves.
        if !has_focus(thread_state(tid)) {
            let _ = SetFocus(Some(h));
        }
        if locked {
            let _ = LockSetForegroundWindow(LSFW_UNLOCK);
        }
        let _ = AttachThreadInput(me, tid, false);
    }
    Ok(())
}

/// Chromium, for one, wants to come to the front at every click. Windows doesn't let it, but makes its
/// taskbar button blink red instead. Stopped within a second, that leaves no trace.
pub fn stop_blinking(top: HWND) {
    let f = FLASHWINFO { cbSize: size_of::<FLASHWINFO>() as u32, hwnd: top, dwFlags: FLASHW_STOP, uCount: 0, dwTimeout: 0 };
    let _ = unsafe { FlashWindowEx(&f) };
}

fn refused() -> String {
    match unsafe { GetLastError() } {
        ERROR_ACCESS_DENIED => "Windows refused: this program runs as administrator, and Claude doesn't.".into(),
        e => format!("Windows refused ({}).", e.0),
    }
}

/// Keys and buttons that are down for one program thread and nobody else, until this is dropped.
struct Held {
    thread: u32,
    before: [u8; 256],
}

impl Held {
    fn new(h: HWND, keys: &[u16]) -> Result<Option<Held>, String> {
        let thread = thread_of(h);
        unsafe {
            if keys.is_empty() {
                return Ok(None);
            }
            if !AttachThreadInput(GetCurrentThreadId(), thread, true).as_bool() {
                return Err(refused());
            }
            let mut before = [0u8; 256];
            let _ = GetKeyboardState(&mut before);
            let mut now = before;
            for k in keys {
                now[*k as usize] = 0x80;
                match *k {
                    0x10 => now[0xA0] = 0x80, // the left Shift, Ctrl and Alt
                    0x11 => now[0xA2] = 0x80,
                    0x12 => now[0xA4] = 0x80,
                    _ => {}
                }
            }
            let _ = SetKeyboardState(&now);
            Ok(Some(Held { thread, before }))
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        unsafe {
            let _ = SetKeyboardState(&self.before);
            let _ = AttachThreadInput(GetCurrentThreadId(), self.thread, false);
        }
    }
}

fn at(x: i32, y: i32) -> LPARAM {
    LPARAM((((y as u16 as u32) << 16) | x as u16 as u32) as i32 as isize)
}

/// What a window says is at a point: its content, its title bar, a border, a button...
fn part(h: HWND, p: POINT) -> u32 {
    let mut r = 0usize;
    let ok = unsafe { SendMessageTimeoutW(h, WM_NCHITTEST, WPARAM(0), at(p.x, p.y), SMTO_ABORTIFHUNG, 200, Some(&mut r)) };
    if ok.0 == 0 { HTCLIENT } else { r as u32 }
}

/// The innermost window under a point, no matter what covers it on the user's screen.
pub fn deepest(top: HWND, p: POINT) -> HWND {
    let inside = |w: HWND| {
        let mut r = RECT::default();
        let _ = unsafe { GetWindowRect(w, &mut r) };
        unsafe { PtInRect(&r, p) }.as_bool()
    };
    let mut h = popups(top).into_iter().find(|w| inside(*w) && part(*w, p) as i32 != HTTRANSPARENT).unwrap_or(top);
    unsafe {
        'down: loop {
            let mut c = GetWindow(h, GW_CHILD).unwrap_or_default();
            while !c.is_invalid() {
                if inside(c) && IsWindowVisible(c).as_bool() && IsWindowEnabled(c).as_bool() && part(c, p) as i32 != HTTRANSPARENT {
                    h = c;
                    continue 'down;
                }
                c = GetWindow(c, GW_HWNDNEXT).unwrap_or_default();
            }
            return h;
        }
    }
}

/// The point inside the window, in the window's own units (old programs count pixels differently).
fn inside(h: HWND, p: POINT) -> (i32, i32) {
    unsafe {
        let (mut c, mut real, mut own) = (p, RECT::default(), RECT::default());
        let _ = ScreenToClient(h, &mut c);
        let _ = GetClientRect(h, &mut real);
        let before = SetThreadDpiAwarenessContext(GetWindowDpiAwarenessContext(h));
        let _ = GetClientRect(h, &mut own);
        SetThreadDpiAwarenessContext(before);
        if real.right > 0 && real.bottom > 0 && own.right > 0 && real.right != own.right {
            (c.x * own.right / real.right, c.y * own.bottom / real.bottom)
        } else {
            (c.x, c.y)
        }
    }
}

fn post(h: HWND, message: u32, w: usize, l: LPARAM) -> Result<(), String> {
    if !matches!(message, WM_MOUSEMOVE | WM_MOUSEWHEEL | WM_MOUSEHWHEEL) {
        note_press();
    }
    unsafe { PostMessageW(Some(h), message, WPARAM(w), l) }.map_err(|_| refused())
}

/// A menu or a window that closed at the press doesn't need the release.
fn closed(h: HWND) -> bool {
    !unsafe { IsWindow(Some(h)) }.as_bool()
}

/// Waits until the program has taken what was posted to it, and says whether it has.
///
/// An answer alone doesn't show that: a program that waits for something in the middle of a click answers
/// what is sent to it, but leaves what was posted lying, and typed text would overtake the click. So
/// the last thing posted takes a mark off the window. Windows keeps that mark, and no program looks at it.
fn caught_up(h: HWND) -> bool {
    let start = Instant::now();
    let ask = |message: u32, w: u32| {
        let mut answer = 0usize;
        let ok = unsafe { SendMessageTimeoutW(h, message, WPARAM(w as usize), LPARAM(0), SMTO_ABORTIFHUNG, 1000, Some(&mut answer)) };
        (ok.0 != 0).then_some(answer as u32)
    };
    let wait_for = |done: &dyn Fn() -> bool| {
        while !done() && !closed(h) {
            if start.elapsed() > ms(5000) {
                return false;
            }
            sleep(ms(2));
        }
        true
    };
    let marked = || ask(WM_QUERYUISTATE, 0).map(|state| state & UISF_ACTIVE != 0);
    if !wait_for(&|| ask(WM_UPDATEUISTATE, UISF_ACTIVE << 16 | UIS_SET).is_some()) {
        return false;
    }
    if marked() == Some(false) {
        // This window keeps no mark. A few answers in a row usually mean that it has got that far.
        return (0..5).all(|_| ask(WM_NULL, 0).is_some() || closed(h));
    }
    let _ = unsafe { PostMessageW(Some(h), WM_UPDATEUISTATE, WPARAM((UISF_ACTIVE << 16 | UIS_CLEAR) as usize), LPARAM(0)) };
    wait_for(&|| marked() == Some(false))
}

fn let_it_catch_up(h: HWND) {
    sleep(ms(8));
    caught_up(h);
}

fn mouse_flags(hold: &[u16]) -> usize {
    hold.iter().map(|k| match k { 0x10 => 4, 0x11 => 8, _ => 0 }).sum()
}

/// Moves Claude's pointer to a place. Windows then tells the program at once that the real pointer is
/// somewhere else. Chromium ignores that while it has the mouse capture, so it gets that for a moment,
/// and whatever opened under Claude's pointer stays open.
fn move_to(h: HWND, p: POINT, keys: usize) -> Result<(), String> {
    let (me, thread, class) = (unsafe { GetCurrentThreadId() }, thread_of(h), class_of(h));
    let owner = if class == "Chrome_RenderWidgetHostHWND" { unsafe { GetParent(h) }.unwrap_or(h) } else { h };
    // Never while the user is in the same program: then it would catch their real mouse.
    let apart = thread_of(unsafe { GetForegroundWindow() }) != thread && thread_state(thread).hwndCapture.is_invalid();
    let capture = |on: bool| unsafe {
        if class.starts_with("Chrome_") && apart && AttachThreadInput(me, thread, true).as_bool() {
            if on {
                SetCapture(owner);
            } else if GetCapture() == owner {
                let _ = ReleaseCapture();
            }
            let _ = AttachThreadInput(me, thread, false);
        }
    };
    let (x, y) = inside(h, p);
    capture(true);
    let sent = post(h, WM_MOUSEMOVE, keys, at(x, y));
    let_it_catch_up(h);
    capture(false);
    sent
}

pub fn hover(top: HWND, p: POINT) -> Result<(), String> {
    move_to(deepest(top, p), p, 0)
}

pub fn click(top: HWND, p: POINT, button: &str, times: u32, hold: &[u16]) -> Result<(), String> {
    let h = deepest(top, p);
    // Windows draws and handles these itself, so they get the command instead of the click. In Explorer they belong to
    // a see-through window that lies on top of its title bar.
    let framed = h == root(h) || unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32 & WS_SYSMENU.0 != 0;
    let w = if framed { h } else { root(h) };
    let place = match part(h, p) {
        // Many windows answer by the size these buttons had long ago. Then it can be the one next to it.
        said @ (HTCAPTION | HTMINBUTTON | HTMAXBUTTON | HTCLOSE) => match frame_buttons(w).iter().find(|b| holds(&b.place, p)) {
            Some(b) if b.greyed => return Err("That button is greyed out.".into()),
            Some(b) => b.which,
            None => said,
        },
        said => said,
    };
    let command = match place {
        HTCLOSE => SC_CLOSE,
        HTMINBUTTON => SC_MINIMIZE,
        HTMAXBUTTON if unsafe { IsZoomed(w) }.as_bool() => SC_RESTORE,
        HTMAXBUTTON => SC_MAXIMIZE,
        HTCAPTION | HTSYSMENU | HTLEFT..=HTBOTTOMRIGHT if framed => return Err("That's the window's title bar or edge; there's nothing to click there.".into()),
        _ => 0,
    };
    if command != 0 && button != "left" {
        return Err("The buttons in a title bar only take the left button.".into());
    }
    if command != 0 {
        pointer::arrive();
        pointer::press();
        return post(w, WM_SYSCOMMAND, command as usize, at(p.x, p.y));
    }
    let (down, up, again, flag) = match button {
        "left" => (WM_LBUTTONDOWN, WM_LBUTTONUP, WM_LBUTTONDBLCLK, 1usize),
        "right" => (WM_RBUTTONDOWN, WM_RBUTTONUP, WM_RBUTTONDBLCLK, 2),
        "middle" => (WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MBUTTONDBLCLK, 16),
        other => return Err(format!("There's no \"{other}\" button; use left, right or middle.")),
    };
    let (x, y) = inside(h, p);
    let keys = mouse_flags(hold);
    // Firefox tells a page that the mouse has left as soon as it notices that the real one is somewhere else, and many
    // buttons then forget that they were pressed. What's posted in one go still gets there before that. It also
    // skips a move to where the mouse has just been.
    let at_once = is_firefox(h);
    pointer::arrive();
    if at_once {
        post(h, WM_MOUSEMOVE, keys, at(x + 1, y))?;
        let_it_catch_up(h);
    } else {
        move_to(h, p, keys)?;
    }
    pointer::press();
    let _held = Held::new(h, hold)?;
    if at_once {
        post(h, WM_MOUSEMOVE, keys, at(x, y))?;
    }
    let knows_double = unsafe { GetClassLongPtrW(h, GCL_STYLE) } & CS_DBLCLKS.0 as usize != 0;
    let pause = |n| if !at_once { sleep(ms(n)) };
    for n in 0..times {
        if n > 0 {
            pause(40);
        }
        post(h, if n % 2 == 1 && knows_double { again } else { down }, flag | keys, at(x, y))?;
        pause(25);
        if closed(h) {
            return Ok(());
        }
        post(h, up, keys, at(x, y))?;
    }
    let_it_catch_up(h); // the held keys have to stay down until the program has seen the click
    Ok(())
}

/// The user is in another window of the same Firefox. A click in this one does no harm there, except while they hold
/// a mouse button or have a menu open: windows of one thread share the mouse then, too. So this waits for a
/// better moment.
pub fn wait_for_the_mouse(top: HWND) -> Result<(), String> {
    let start = Instant::now();
    loop {
        let front = root(unsafe { GetForegroundWindow() });
        let tall = |w: &HWND| outer_rect(*w).bottom - outer_rect(*w).top > 60; // or else it's only a tooltip
        let menu = popups(front).iter().any(|w| is_firefox_menu(*w) && tall(w));
        if thread_state(thread_of(top)).hwndCapture.is_invalid() && !menu {
            return Ok(());
        }
        if start.elapsed() > ms(5000) {
            return Err("The user has a menu open or is holding a mouse button in another window of the same program, and a click would interrupt that.".into());
        }
        sleep(ms(15));
    }
}

/// Firefox closes its menus at the press of a button when the user's own pointer isn't over them. But
/// letting go of the button is enough to choose something.
pub fn is_firefox_menu(h: HWND) -> bool {
    class_of(h) == "MozillaDropShadowWindowClass"
}

pub fn release(top: HWND, p: POINT) -> Result<(), String> {
    let h = deepest(top, p);
    let (x, y) = inside(h, p);
    pointer::arrive();
    post(h, WM_MOUSEMOVE, 0, at(x, y))?;
    sleep(ms(30));
    pointer::press();
    post(h, WM_LBUTTONUP, 0, at(x, y))?;
    let_it_catch_up(top);
    Ok(())
}

pub fn drag(top: HWND, from: POINT, to: POINT) -> Result<(), String> {
    let h = deepest(top, from);
    if h == root(h) && part(h, from) != HTCLIENT {
        return Err("That's the window's title bar or edge; moving windows isn't supported.".into());
    }
    let thread = thread_of(h);
    pointer::arrive();
    move_to(h, from, 0)?;
    pointer::press();
    let _held = Held::new(h, &[VK_LBUTTON.0])?;
    let point = |i: i32| {
        let p = POINT { x: from.x + (to.x - from.x) * i / 16, y: from.y + (to.y - from.y) * i / 16 };
        let (x, y) = inside(h, p);
        at(x, y)
    };
    post(h, WM_LBUTTONDOWN, 1, point(0))?;
    sleep(ms(40));
    pointer::go(top, to);
    for i in 1..=16 {
        post(h, WM_MOUSEMOVE, 1, point(i))?;
        sleep(ms(14));
        // Dragging a file or a link would follow the user's own pointer and drop it wherever that is.
        let catcher = thread_state(thread).hwndCapture;
        if !catcher.is_invalid() && class_of(catcher) == "CLIPBRDWNDCLASS" {
            // It has taken over the mouse, so the program expects no release of the button any more.
            let _ = post(catcher, WM_KEYDOWN, VK_ESCAPE.0 as usize, LPARAM(0x0001_0001));
            return Err("That started a drag-and-drop, which only works with the real mouse, so it was cancelled.".into());
        }
    }
    sleep(ms(30));
    post(h, WM_LBUTTONUP, 0, point(16))?;
    let_it_catch_up(h);
    Ok(())
}

/// Firefox, and everything built on Chromium: Chrome, Edge, Discord, Steam and so on.
pub fn is_browser(h: HWND) -> bool {
    let class = class_of(h);
    class == "MozillaWindowClass" || class == "SDL_app" || class.starts_with("Chrome_WidgetWin")
}

pub fn is_firefox(h: HWND) -> bool {
    class_of(h) == "MozillaWindowClass"
}

/// Whether the wheel gets through. Browsers drop it when another program's window is on top at that
/// spot, or in Firefox, under the user's own pointer.
pub fn wheel_reaches(top: HWND, p: POINT) -> bool {
    let mut spot = p;
    if is_firefox(top) {
        let _ = unsafe { GetCursorPos(&mut spot) };
    }
    !is_browser(top) || process_of(unsafe { WindowFromPoint(spot) }) == process_of(top)
}

/// Chromium makes an exception for the little windows that old touchpad drivers put under the pointer.
/// So for a moment, one see-through pixel poses as such a window.
struct Pixel(HWND);

impl Pixel {
    fn new(p: POINT) -> Option<Pixel> {
        extern "system" fn plain(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            unsafe { DefWindowProcW(h, m, w, l) }
        }
        unsafe {
            let class = WNDCLASSW { lpfnWndProc: Some(plain), lpszClassName: w!("SynTrackCursorWindowClass"), ..Default::default() };
            RegisterClassW(&class);
            let look = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED;
            let h = CreateWindowExW(look, class.lpszClassName, w!(""), WS_POPUP, p.x, p.y, 1, 1, None, None, None, None).ok()?;
            let _ = SetLayeredWindowAttributes(h, COLORREF(0), 1, LWA_ALPHA);
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            Some(Pixel(h))
        }
    }
}

impl Drop for Pixel {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

/// Waits a moment while answering messages, which a thread with a window has to.
fn rest(n: u64) {
    let start = Instant::now();
    while start.elapsed() < ms(n) {
        let mut m = MSG::default();
        while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
            unsafe { DispatchMessageW(&m) };
        }
        sleep(ms(1));
    }
}

pub fn wheel(top: HWND, p: POINT, notches: i32, sideways: bool) -> Result<(), String> {
    let h = deepest(top, p);
    let _pixel = if wheel_reaches(top, p) { None } else { Pixel::new(p) };
    let message = if sideways { WM_MOUSEHWHEEL } else { WM_MOUSEWHEEL };
    let step = if (notches > 0) == sideways { 120i32 } else { -120 };
    for _ in 0..notches.abs() {
        post(h, message, ((step as u16 as u32) << 16) as usize, at(p.x, p.y))?;
        rest(15);
    }
    let_it_catch_up(h);
    rest(20);
    Ok(())
}

/// The control that has the focus inside the window's own thread.
fn target(top: HWND) -> HWND {
    let h = keyed(top);
    if let Some(inner) = store_app(h) {
        return inner;
    }
    let focus = thread_state(thread_of(h)).hwndFocus;
    if !focus.is_invalid() && root(focus) == root(h) { focus } else { h }
}

fn still_busy() -> String {
    "The program is still busy with what came before, so this would have come too early.".into()
}

/// Types text. `free` is asked before every character and stops it when the user steps in.
pub fn text(top: HWND, text: &str, free: &dyn Fn() -> Result<(), String>) -> Result<(), String> {
    if store_app(keyed(top)).is_some() {
        return Err("This kind of app takes no typed text in the background. Use set to fill in a field.".into());
    }
    let done = |n: usize, why: String| format!("{why} {n} of {} characters were typed.", text.chars().count());
    if !caught_up(target(top)) {
        return Err(done(0, still_busy()));
    }
    for (n, c) in text.chars().enumerate() {
        free().map_err(|e| done(n, e))?;
        match c {
            '\r' => {}
            '\n' | '\t' => {
                key(top, if c == '\n' { "enter" } else { "tab" }).map_err(|e| done(n, e))?;
            }
            _ => {
                let h = target(top);
                let send = |message: u32, w: usize, l: u32| unsafe {
                    SendMessageTimeoutW(h, message, WPARAM(w), LPARAM(l as i32 as isize), SMTO_ABORTIFHUNG, 3000, None)
                };
                for unit in c.encode_utf16(&mut [0; 2]) {
                    if send(WM_CHAR, *unit as usize, 1).0 == 0 {
                        return Err(done(n, refused()));
                    }
                }
                // Windows' newer kind of window takes the second of two equal letters for a key that's held down and
                // adds a third, unless the key goes up in between. "hello" became "helllo" in Terminal.
                if class_of(h).contains("InputSite") {
                    send(WM_KEYUP, VK_PACKET.0 as usize, 0xC000_0001);
                }
            }
        }
    }
    Ok(())
}

fn key_code(name: &str) -> Result<u16, String> {
    let n = name.trim().to_lowercase();
    if let [c] = n.as_bytes() {
        if c.is_ascii_alphanumeric() {
            return Ok(c.to_ascii_uppercase() as u16);
        }
    }
    if let Some(f) = n.strip_prefix('f').and_then(|x| x.parse::<u16>().ok()).filter(|f| (1..=24).contains(f)) {
        return Ok(0x6F + f);
    }
    Ok(match n.as_str() {
        "enter" | "return" => 0x0D,
        "tab" => 0x09,
        "esc" | "escape" => 0x1B,
        "space" => 0x20,
        "backspace" => 0x08,
        "delete" | "del" => 0x2E,
        "insert" => 0x2D,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "menu" => 0x5D,
        "shift" => 0x10,
        "ctrl" | "control" => 0x11,
        "alt" => 0x12,
        ";" => 0xBA,
        "=" | "plus" => 0xBB,
        "," => 0xBC,
        "-" | "minus" => 0xBD,
        "." => 0xBE,
        "/" => 0xBF,
        "`" => 0xC0,
        "[" => 0xDB,
        "\\" => 0xDC,
        "]" => 0xDD,
        "'" => 0xDE,
        "win" | "windows" | "super" => return Err("Windows-key shortcuts act on the whole PC, not on one window.".into()),
        _ => return Err(format!("There's no key called \"{name}\".")),
    })
}

/// "ctrl+shift+t" as key codes, the last one being the key itself.
pub fn keys(combo: &str) -> Result<Vec<u16>, String> {
    combo.split('+').map(key_code).collect()
}

pub fn key(top: HWND, combo: &str) -> Result<(), String> {
    let all = keys(combo)?;
    let (last, held) = all.split_last().ok_or("No key given.")?;
    if !caught_up(target(top)) {
        return Err(still_busy());
    }
    let h = target(top);
    if !held.is_empty() && class_of(h) == "Windows.UI.Core.CoreWindow" {
        return Err("This kind of app takes no shortcuts in the background, only single keys.".into());
    }
    let alt = held.contains(&0x12) || *last == 0x12;
    let send = |k: u16, up: bool| {
        let code = unsafe { MapVirtualKeyW(k as u32, MAPVK_VK_TO_VSC) };
        let far = matches!(k, 0x21..=0x28 | 0x2D | 0x2E | 0x5D); // the keys right of the main block
        let l = 1 | code << 16 | (far as u32) << 24 | (alt as u32) << 29 | if up { 0xC000_0000 } else { 0 };
        let message = match (alt, up) {
            (true, false) => WM_SYSKEYDOWN,
            (true, true) => WM_SYSKEYUP,
            (false, false) => WM_KEYDOWN,
            (false, true) => WM_KEYUP,
        };
        post(h, message, k as usize, LPARAM(l as i32 as isize))
    };
    let _state = Held::new(h, held)?;
    held.iter().try_for_each(|k| send(*k, false))?;
    send(*last, false)?;
    let_it_catch_up(h); // a key that's up again too soon can count twice
    if closed(h) {
        return Ok(());
    }
    send(*last, true)?;
    held.iter().rev().try_for_each(|k| send(*k, true))?;
    let_it_catch_up(h);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combos_are_understood() {
        assert_eq!(keys("ctrl+shift+T"), Ok(vec![0x11, 0x10, 0x54]));
        assert_eq!(keys("F5"), Ok(vec![0x74]));
        assert_eq!(keys("f"), Ok(vec![0x46]));
        assert_eq!(keys("alt+f4"), Ok(vec![0x12, 0x73]));
        assert_eq!(keys("ctrl+-"), Ok(vec![0x11, 0xBD]));
        assert!(keys("win+d").is_err());
        assert!(keys("hyper").is_err());
    }

    /// A program that waits for something in the middle of a click. Meanwhile it answers what is sent to it,
    /// but what was posted has to wait, so typed text could overtake the click.
    #[test]
    fn typing_waits_until_a_slow_program_has_taken_the_click() {
        static SEEN: Mutex<String> = Mutex::new(String::new());
        extern "system" fn slow(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            let seen = |c: char| SEEN.lock().unwrap().push(c);
            match m {
                WM_LBUTTONDOWN => {
                    let start = Instant::now();
                    while start.elapsed() < ms(300) {
                        unsafe {
                            MsgWaitForMultipleObjects(None, false, 20, QS_SENDMESSAGE);
                            let _ = PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE | PM_QS_SENDMESSAGE);
                        }
                    }
                    seen('(');
                }
                WM_LBUTTONUP => seen(')'),
                WM_KEYDOWN => seen('k'),
                WM_CHAR => seen(w.0 as u8 as char),
                WM_NCHITTEST => return LRESULT(HTCLIENT as isize),
                _ => return unsafe { DefWindowProcW(h, m, w, l) },
            }
            LRESULT(0)
        }
        let (tell, told) = std::sync::mpsc::channel();
        std::thread::spawn(move || unsafe {
            let class = WNDCLASSW { lpfnWndProc: Some(slow), lpszClassName: w!("livedesk test"), ..Default::default() };
            RegisterClassW(&class);
            let h = CreateWindowExW(WS_EX_NOACTIVATE, class.lpszClassName, w!(""), WS_POPUP, 0, 0, 50, 50, None, None, None, None).unwrap();
            tell.send(h.0 as isize).unwrap(); // it's never shown
            let mut m = MSG::default();
            while GetMessageW(&mut m, None, 0, 0).as_bool() {
                DispatchMessageW(&m);
            }
        });
        let h = HWND(told.recv().unwrap() as *mut _);
        click(h, POINT { x: 9, y: 9 }, "left", 1, &[]).unwrap();
        text(h, "ab", &|| Ok(())).unwrap();
        key(h, "end").unwrap();
        text(h, "c", &|| Ok(())).unwrap();
        let seen = SEEN.lock().unwrap().clone();
        assert_eq!(seen, "()abkc");
    }

    #[test]
    fn points_left_of_the_main_monitor_survive_packing() {
        let l = at(-1080, 81).0 as u32;
        assert_eq!((l as u16 as i16, (l >> 16) as u16 as i16), (-1080, 81));
    }
}
