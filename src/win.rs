//! Finding windows, and knowing what state they're in.
use crate::capture::visible_rect;
use std::time::Duration;
use windows::core::{BOOL, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::WindowsAndMessaging::*;

pub fn id(h: HWND) -> isize {
    h.0 as isize
}

pub fn thread_of(h: HWND) -> u32 {
    unsafe { GetWindowThreadProcessId(h, None) }
}

pub fn process_of(h: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid
}

pub fn root(h: HWND) -> HWND {
    unsafe { GetAncestor(h, GA_ROOT) }
}

pub fn class_of(h: HWND) -> String {
    let mut b = [0u16; 256];
    let n = unsafe { GetClassNameW(h, &mut b) };
    String::from_utf16_lossy(&b[..n.max(0) as usize])
}

/// Marks for the writing direction and such, which browsers put around some names.
pub fn is_invisible(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

pub fn title_of(h: HWND) -> String {
    let mut b = [0u16; 512];
    let n = unsafe { GetWindowTextW(h, &mut b) };
    String::from_utf16_lossy(&b[..n.max(0) as usize]).chars().filter(|c| !is_invisible(*c)).collect()
}

/// The whole path of a window's program, or nothing if Windows won't say.
pub fn path_of(h: HWND) -> String {
    unsafe {
        let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_of(h)) else { return String::new() };
        let (mut b, mut n) = ([0u16; 1024], 1024);
        let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(b.as_mut_ptr()), &mut n).is_ok();
        let _ = CloseHandle(p);
        String::from_utf16_lossy(&b[..if ok { n as usize } else { 0 }])
    }
}

/// The program's name, like "firefox".
pub fn app_of(h: HWND) -> String {
    std::path::Path::new(&path_of(h)).file_stem().map_or("?".into(), |s| s.to_string_lossy().into_owned())
}

/// Whether a program runs as administrator while Claude doesn't. Then nobody can tell what the user
/// presses in it.
pub fn out_of_reach(h: HWND) -> bool {
    match unsafe { OpenProcess(PROCESS_QUERY_INFORMATION, false, process_of(h)) } {
        Ok(p) => unsafe { CloseHandle(p) }.is_err(),
        Err(_) => true,
    }
}

/// How long ago a program started, if that's less than half a minute.
fn young(pid: u32) -> Option<Duration> {
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let (mut born, mut no) = (FILETIME::default(), [FILETIME::default(); 3]);
        let [a, b, c] = &mut no;
        let known = GetProcessTimes(p, &mut born, a, b, c);
        let _ = CloseHandle(p);
        known.ok()?;
        let ticks = |t: FILETIME| (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64; // 100 ns each
        let age = Duration::from_micros(ticks(GetSystemTimeAsFileTime()).saturating_sub(ticks(born)) / 10);
        Some(age).filter(|a| *a < Duration::from_secs(30))
    }
}

/// For a program that started less than half a minute ago: how long ago, and whether it was started by
/// this process or by Windows itself, which does that for Store apps. Some come with a launcher that
/// has only just started, too.
pub fn just_started(pid: u32, by: u32) -> Option<(Duration, bool)> {
    let age = young(pid)?;
    let (mut parents, mut windows) = (vec![], vec![]);
    unsafe {
        let all = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(all, &mut e).is_ok();
        while more {
            let name = String::from_utf16_lossy(&e.szExeFile).to_lowercase();
            if ["svchost.exe", "sihost.exe", "runtimebroker.exe"].contains(&name.trim_end_matches('\0')) {
                windows.push(e.th32ProcessID);
            }
            parents.push((e.th32ProcessID, e.th32ParentProcessID));
            more = Process32NextW(all, &mut e).is_ok();
        }
        let _ = CloseHandle(all);
    }
    let parent = |pid: &u32| parents.iter().find(|p| p.0 == *pid).map(|p| p.1);
    let first = std::iter::successors(Some(pid), |p| parent(p).filter(|p| *p != by && young(*p).is_some())).take(10).last();
    let origin = first.and_then(|p| parent(&p)).unwrap_or(0);
    Some((age, origin == by || windows.contains(&origin)))
}

fn style(h: HWND) -> WINDOW_STYLE {
    WINDOW_STYLE(unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32)
}

fn ex_style(h: HWND) -> WINDOW_EX_STYLE {
    WINDOW_EX_STYLE(unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) } as u32)
}

/// Whether a window stays in front of the ordinary ones.
pub fn on_top(h: HWND) -> bool {
    ex_style(h).contains(WS_EX_TOPMOST)
}

/// The window right in front of another one, not counting the arrow that shows Claude's pointer.
pub fn above(h: HWND) -> Option<HWND> {
    std::iter::successors(Some(h), |w| unsafe { GetWindow(*w, GW_HWNDPREV) }.ok()).skip(1).find(|w| class_of(*w) != crate::pointer::CLASS)
}

/// Whether a window takes no input because it has a dialog open.
pub fn blocked(h: HWND) -> bool {
    !unsafe { IsWindowEnabled(h) }.as_bool()
}

pub fn has_title_bar(h: HWND) -> bool {
    style(h).contains(WS_CAPTION)
}

/// Windows keeps some windows around that are "visible" but never shown.
fn cloaked(h: HWND) -> bool {
    let mut v = 0u32;
    unsafe { DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut v as *mut _ as *mut _, 4) }.is_ok() && v != 0
}

/// Every window that's really there, the front one first.
pub fn all() -> Vec<HWND> {
    extern "system" fn each(w: HWND, list: LPARAM) -> BOOL {
        if unsafe { IsWindowVisible(w) }.as_bool() && !cloaked(w) {
            unsafe { &mut *(list.0 as *mut Vec<HWND>) }.push(w);
        }
        true.into()
    }
    let mut list: Vec<HWND> = vec![];
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut list as *mut _ as isize)) };
    list
}

/// Closed, or hidden, which many programs do first (and some leave it at that).
pub fn gone(h: HWND) -> bool {
    !unsafe { IsWindow(Some(h)) }.as_bool() || !unsafe { IsWindowVisible(h) }.as_bool()
}

pub fn minimized(h: HWND) -> bool {
    unsafe { IsIconic(h) }.as_bool()
}

/// Whether this is a window of its own with a title bar, as programs and dialogs have.
pub fn is_framed(h: HWND) -> bool {
    has_title_bar(h) && !ex_style(h).contains(WS_EX_TOOLWINDOW) && unsafe { GetAncestor(h, GA_PARENT) == GetDesktopWindow() }
}

/// Whether the taskbar has a button for a window.
pub fn has_button(h: HWND) -> bool {
    unsafe { IsWindowVisible(h) }.as_bool() && is_framed(h) && !cloaked(h) && first_owner(h) == h
}

/// The windows a person would name when asked what's open.
pub fn is_app(h: &HWND) -> bool {
    let r = visible_rect(*h);
    !title_of(*h).is_empty()
        && !ex_style(*h).contains(WS_EX_TOOLWINDOW)
        && !matches!(class_of(*h).as_str(), "Progman" | "WorkerW")
        && (minimized(*h) || (r.right - r.left) * (r.bottom - r.top) > 4000)
}

/// Whether this is a program's window, and not the lock screen, the Start menu and so on.
pub fn is_program(h: HWND) -> bool {
    let system = ["lockapp", "logonui", "consent", "searchhost", "startmenuexperiencehost", "shellexperiencehost", "shellhost"];
    (is_app(&h) || has_title_bar(h)) && !system.contains(&app_of(h).to_lowercase().as_str())
}

pub fn apps() -> Vec<HWND> {
    all().into_iter().filter(is_app).collect()
}

pub fn describe(h: HWND) -> String {
    let r = visible_rect(h);
    let state = if root(unsafe { GetForegroundWindow() }) == h {
        ", the user is in it"
    } else if minimized(h) {
        ", minimized"
    } else if covered(h) {
        ", covered"
    } else {
        ""
    };
    let owner = apps().into_iter().find(|top| belongs_to(h, *top)).map(|top| format!(", dialog of {}", id(top))).unwrap_or_default();
    format!("{}  {}  \"{}\"  {}x{}{owner}{state}", id(h), app_of(h), title_of(h), r.right - r.left, r.bottom - r.top)
}

fn describe_all(list: &[HWND]) -> String {
    list.iter().map(|h| describe(*h)).collect::<Vec<_>>().join("\n")
}

pub fn list() -> String {
    describe_all(&apps())
}

/// Whether the program's name and the title have all these words in them, which are in lower case.
pub fn fits(h: HWND, wanted: &str) -> bool {
    let text = format!("{} {}", app_of(h), title_of(h)).to_lowercase();
    !wanted.is_empty() && wanted.split_whitespace().all(|w| text.contains(w))
}

/// The windows that these words fit, as a list to show. Empty if there are none.
pub fn list_of(words: &str) -> String {
    describe_all(&apps().into_iter().filter(|h| fits(*h, words)).collect::<Vec<_>>())
}

/// By number, or by words from the program's name and the title.
pub fn find(wanted: &str) -> Result<HWND, String> {
    let wanted = wanted.trim().to_lowercase();
    if let Ok(n) = wanted.parse::<isize>() {
        let h = HWND(n as *mut _);
        return if gone(h) { Err(format!("Window {n} is closed. Open now:\n{}", list())) } else { Ok(root(h)) };
    }
    let mut found: Vec<HWND> = apps().into_iter().filter(|h| fits(*h, &wanted)).collect();
    if found.is_empty() {
        found = all().into_iter().filter(|h| !title_of(*h).is_empty() && fits(*h, &wanted)).collect();
    }
    // The program itself wins over windows that only mention it.
    let own: Vec<HWND> = found.iter().copied().filter(|h| app_of(*h).to_lowercase() == wanted).collect();
    if !own.is_empty() {
        found = own;
    }
    // A dialog comes with the window it belongs to, whose picture shows it anyway.
    let all = found.clone();
    found.retain(|h| !all.iter().any(|top| belongs_to(*h, *top)));
    match found[..] {
        [one] => Ok(one),
        [] => Err(format!("No window matches \"{wanted}\". Open now:\n{}", list())),
        _ => Err(format!("Several windows match \"{wanted}\"; use the number:\n{}", describe_all(&found))),
    }
}

pub fn monitors() -> Vec<MONITORINFO> {
    extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> BOOL {
        let mut i = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if unsafe { GetMonitorInfoW(m, &mut i) }.as_bool() {
            unsafe { &mut *(list.0 as *mut Vec<MONITORINFO>) }.push(i);
        }
        true.into()
    }
    let mut list: Vec<MONITORINFO> = vec![];
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut list as *mut _ as isize)) };
    list.sort_by_key(|m| (m.dwFlags & 1 == 0, m.rcMonitor.left)); // the main one first
    list
}

pub fn overlap(a: &RECT, b: &RECT) -> Option<RECT> {
    let r = RECT { left: a.left.max(b.left), top: a.top.max(b.top), right: a.right.min(b.right), bottom: a.bottom.min(b.bottom) };
    (r.left < r.right && r.top < r.bottom).then_some(r)
}

pub fn holds(r: &RECT, p: POINT) -> bool {
    p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

/// A button in a window's title bar: HTMINBUTTON, HTMAXBUTTON or HTCLOSE.
pub struct FrameButton {
    pub which: u32,
    pub place: RECT,
    pub greyed: bool,
}

/// The buttons in the title bar of a window, as far as the window tells.
pub fn frame_buttons(h: HWND) -> Vec<FrameButton> {
    const GREYED: u32 = 1; // STATE_SYSTEM_UNAVAILABLE
    let mut all = TITLEBARINFOEX { cbSize: size_of::<TITLEBARINFOEX>() as u32, ..Default::default() };
    let told = unsafe { SendMessageTimeoutW(h, WM_GETTITLEBARINFOEX, WPARAM(0), LPARAM(&mut all as *mut _ as isize), SMTO_ABORTIFHUNG, 200, None) };
    let button = |(n, which): (usize, u32)| FrameButton { which, place: all.rgrect[n], greyed: all.rgstate[n] & GREYED != 0 };
    let buttons = [(2, HTMINBUTTON), (3, HTMAXBUTTON), (5, HTCLOSE)].into_iter().map(button);
    buttons.filter(|b| told.0 != 0 && b.place.right > b.place.left).collect()
}

/// What's left of some rectangles when one is cut out of them.
fn cut(from: Vec<RECT>, by: &RECT) -> Vec<RECT> {
    let mut left = vec![];
    for r in from {
        let Some(o) = overlap(&r, by) else {
            left.push(r);
            continue;
        };
        left.extend([
            RECT { bottom: o.top, ..r },
            RECT { top: o.bottom, ..r },
            RECT { right: o.left, top: o.top, bottom: o.bottom, ..r },
            RECT { left: o.right, top: o.top, bottom: o.bottom, ..r },
        ].into_iter().filter(|r| r.left < r.right && r.top < r.bottom));
    }
    left
}

fn area(list: &[RECT]) -> i64 {
    list.iter().map(|r| (r.right - r.left) as i64 * (r.bottom - r.top) as i64).sum()
}

/// With its invisible border, which is what programs go by when they compare windows.
pub fn outer_rect(h: HWND) -> RECT {
    let mut r = RECT::default();
    let _ = unsafe { GetWindowRect(h, &mut r) };
    r
}

/// A window that was opened minimized may not have a place on the screen yet, so nobody would see it when
/// it's opened. This gives it one.
pub fn onto_the_screen(h: HWND) {
    let (r, work) = (outer_rect(h), monitor_of(h).rcWork);
    if monitors().iter().any(|m| overlap(&m.rcMonitor, &r).is_some()) {
        return;
    }
    let (w, t) = (work.right - work.left, work.bottom - work.top);
    let (w, t) = if r.right - r.left < 300 || r.bottom - r.top < 200 { (w * 2 / 3, t * 2 / 3) } else { ((r.right - r.left).min(w), (r.bottom - r.top).min(t)) };
    let (x, y) = ((work.left + work.right - w) / 2, (work.top + work.bottom - t) / 2);
    let _ = unsafe { SetWindowPos(h, None, x, y, w, t, SWP_NOZORDER | SWP_NOACTIVATE) };
}

fn monitor_of(h: HWND) -> MONITORINFO {
    let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let _ = unsafe { GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut m) };
    m
}

pub fn maximized(h: HWND) -> bool {
    unsafe { IsZoomed(h) }.as_bool()
}

fn see_through(h: HWND) -> bool {
    let x = ex_style(h);
    let (mut alpha, mut flags) = (0u8, LAYERED_WINDOW_ATTRIBUTES_FLAGS(0));
    x.contains(WS_EX_TRANSPARENT)
        || x.contains(WS_EX_LAYERED)
            && (unsafe { GetLayeredWindowAttributes(h, None, Some(&mut alpha), Some(&mut flags)) }.is_err()
                || flags.contains(LWA_COLORKEY)
                || flags.contains(LWA_ALPHA) && alpha < 255)
}

fn shift(r: &RECT, x: i32, y: i32) -> RECT {
    RECT { left: r.left + x, top: r.top + y, right: r.right + x, bottom: r.bottom + y }
}

/// The area that Chromium and Firefox think is hidden behind a window, going by their source code.
fn hides_from_browsers(h: HWND) -> Option<RECT> {
    let bare = ex_style(h).contains(WS_EX_TOOLWINDOW) || style(h).contains(WS_POPUP);
    if bare && class_of(h) != "Shell_TrayWnd" {
        return None;
    }
    let r = outer_rect(h);
    if maximized(h) { overlap(&r, &monitor_of(h).rcWork) } else { Some(r) }
}

/// The screens, and what's in front of a window.
struct Room {
    monitors: Vec<RECT>,
    /// What's in front the way people see it, and the way browsers count it.
    front: Vec<RECT>,
    counted: Vec<RECT>,
}

impl Room {
    fn before(h: HWND) -> Room {
        let front: Vec<HWND> = all().into_iter().take_while(|w| *w != h).filter(|w| !minimized(*w) && !see_through(*w)).collect();
        Room {
            monitors: monitors().iter().map(|m| m.rcMonitor).collect(),
            front: front.iter().map(|w| visible_rect(*w)).collect(),
            counted: front.iter().filter_map(|w| hides_from_browsers(*w)).collect(),
        }
    }

    /// How much people would see of something at a place.
    fn seen(&self, r: &RECT) -> i64 {
        let on_monitors = self.monitors.iter().filter_map(|m| overlap(m, r)).collect();
        area(&self.front.iter().fold(on_monitors, cut))
    }

    /// How much browsers think can be seen of it. They go by one rectangle around all monitors, so also
    /// by the corners of it where there is no monitor.
    fn counts(&self, r: &RECT) -> i64 {
        let around = |a: RECT, b: &RECT| RECT { left: a.left.min(b.left), top: a.top.min(b.top), right: a.right.max(b.right), bottom: a.bottom.max(b.bottom) };
        let screen = self.monitors.iter().skip(1).fold(self.monitors[0], around);
        area(&self.counted.iter().fold(overlap(&screen, r).into_iter().collect(), cut))
    }

    /// Where to put a browser window so that it goes on drawing, while people see as little of it as
    /// possible: nothing at all when there's a place next to its monitor without another monitor, or a
    /// taskbar that doesn't count.
    fn hideout(&self, outer: &RECT, visible: &RECT, home: &RECT, maximized: bool) -> Option<RECT> {
        // Browsers only look again when something moves, so a maximized window has to move a little too.
        let mut moves = vec![(0, maximized as i32)];
        for e in self.counted.iter().chain([home]) {
            moves.extend([(e.right + 1 - outer.right, 0), (e.left - 1 - outer.left, 0), (0, e.bottom + 1 - outer.bottom), (0, e.top - 1 - outer.top)]);
        }
        let at_home = |r: &RECT| {
            let (x, y) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
            x >= home.left && x < home.right && y >= home.top && y < home.bottom
        };
        let good = moves.into_iter().filter(|(x, y)| at_home(&shift(outer, *x, *y)) && self.counts(&shift(outer, *x, *y)) >= 40);
        let best = good.min_by_key(|(x, y)| (self.seen(&shift(visible, *x, *y)), x.abs() + y.abs()));
        best.map(|(x, y)| shift(outer, x, y))
    }
}

/// How much people see of a window, or would see if it were at another place.
pub fn seen_at(h: HWND, place: &RECT) -> i64 {
    let now = outer_rect(h);
    Room::before(h).seen(&shift(&visible_rect(h), place.left - now.left, place.top - now.top))
}

pub fn covered(h: HWND) -> bool {
    seen_at(h, &outer_rect(h)) == 0
}

/// Whether a browser has stopped drawing this window because it thinks nobody can see it.
pub fn asleep(h: HWND) -> bool {
    let me = outer_rect(h);
    let me = if maximized(h) && !see_through(h) { overlap(&me, &monitor_of(h).rcWork) } else { Some(me) };
    me.is_none_or(|me| Room::before(h).counts(&me) == 0)
}

/// Where to put a browser window that's behind others so that it goes on drawing.
pub fn hideout(h: HWND, place: &RECT) -> Option<RECT> {
    let now = outer_rect(h);
    let visible = shift(&visible_rect(h), place.left - now.left, place.top - now.top);
    Room::before(h).hideout(place, &visible, &monitor_of(h).rcMonitor, maximized(h))
}

/// Browsers count a maximized window as if it had no border, so moving it wouldn't wake it up. This
/// style makes them count the real thing. It changes nothing for people.
pub fn count_border(h: HWND, on: bool) {
    let x = ex_style(h);
    let x = if on { x | WS_EX_TRANSPARENT } else { x & !WS_EX_TRANSPARENT };
    unsafe { SetWindowLongPtrW(h, GWL_EXSTYLE, x.0 as isize) };
}

/// Whether a window was opened by another one, directly or by one of its dialogs.
pub fn belongs_to(h: HWND, top: HWND) -> bool {
    std::iter::successors(Some(h), |h| unsafe { GetWindow(*h, GW_OWNER) }.ok()).skip(1).take(20).any(|o| o == top)
}

/// The window that a dialog belongs to in the end, or the window itself.
pub fn first_owner(h: HWND) -> HWND {
    unsafe { GetAncestor(h, GA_ROOTOWNER) }
}

/// Menus, drop-downs and dialogs that belong to a window, the front one first.
pub fn popups(top: HWND) -> Vec<HWND> {
    let (thread, process, me) = (thread_of(top), process_of(top), visible_rect(top));
    let near = RECT { left: me.left - 60, top: me.top - 60, right: me.right + 60, bottom: me.bottom + 60 };
    let belongs = |w: &HWND| {
        let r = visible_rect(*w);
        if *w == top || r.right - r.left < 4 || r.bottom - r.top < 4 {
            return false;
        }
        if belongs_to(*w, top) {
            return true;
        }
        if class_of(*w) == "#32768" {
            return process_of(*w) == process;
        }
        let alone = unsafe { GetWindow(*w, GW_OWNER) }.is_err();
        alone && thread_of(*w) == thread && style(*w).contains(WS_POPUP) && !has_title_bar(*w) && !is_app(w) && overlap(&r, &near).is_some()
    };
    all().into_iter().filter(belongs).collect()
}

/// Whether a window is this one or one of its menus and dialogs.
pub fn is_part_of(h: HWND, top: HWND) -> bool {
    let h = root(h);
    h == top || popups(top).contains(&h)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT { left, top, right, bottom }
    }

    #[test]
    fn cutting_leaves_what_can_be_seen() {
        let all = vec![r(0, 0, 100, 100)];
        assert_eq!(area(&cut(all.clone(), &r(25, 25, 75, 75))), 7500);
        assert_eq!(area(&cut(all.clone(), &r(50, -10, 200, 40))), 8000);
        assert_eq!(cut(all.clone(), &r(200, 0, 300, 100)), all);
        assert!(cut(cut(all, &r(0, 0, 60, 100)), &r(55, -5, 105, 105)).is_empty());
    }

    fn inner(o: &RECT) -> RECT {
        r(o.left + 7, o.top, o.right - 7, o.bottom - 7)
    }

    /// A tall monitor on the left and two wide ones, all filled by maximized windows. That leaves
    /// places without a monitor, above the tall one and below the others.
    #[test]
    fn behind_maximized_windows_nobody_sees_the_edge() {
        let (tall, main, right) = (r(-1080, 81, 0, 2001), r(0, 0, 2560, 1440), r(2560, 0, 5120, 1440));
        let work = |m: &RECT| RECT { bottom: m.bottom - 48, ..*m };
        let bar = |m: &RECT| RECT { top: m.bottom - 48, ..*m };
        let windows = [work(&main), work(&tall), work(&right)];
        // Browsers only count the taskbar of the main monitor.
        let room = Room {
            monitors: vec![main, tall, right],
            front: windows.into_iter().chain([bar(&main), bar(&tall), bar(&right)]).collect(),
            counted: windows.into_iter().chain([bar(&main)]).collect(),
        };
        let check = |me: RECT, home: &RECT, expected: RECT| {
            assert_eq!((room.counts(&me), room.seen(&inner(&me))), (0, 0));
            let to = room.hideout(&me, &inner(&me), home, false).unwrap();
            assert_eq!(to, expected);
            assert_eq!((room.seen(&inner(&to)), room.counts(&to) >= 40), (0, true));
        };
        check(r(300, 200, 1500, 1100), &main, r(300, 541, 1500, 1441)); // a pixel below the monitor
        check(r(2700, 500, 3900, 1200), &right, r(2700, 693, 3900, 1393)); // under a taskbar that doesn't count
        check(r(-1000, 100, -100, 900), &tall, r(-1000, 80, -100, 880)); // a pixel above the monitor
        // A maximized browser hardly has to move: its border already reaches such a place, on the main
        // monitor the one above the tall monitor, on the right one the taskbar.
        for m in [&main, &right] {
            let me = r(m.left - 8, m.top - 8, m.right + 8, m.bottom - 40);
            let to = room.hideout(&me, &work(m), m, true).unwrap();
            assert_eq!((to, room.counts(&to) >= 40, room.seen(&work(m))), (shift(&me, 0, 1), true, 0));
        }
    }

    #[test]
    fn on_a_single_full_monitor_there_is_no_hideout() {
        let taskbar = r(0, 1032, 1920, 1080);
        let room = Room { monitors: vec![r(0, 0, 1920, 1080)], front: vec![r(0, 0, 1920, 1032), taskbar], counted: vec![r(0, 0, 1920, 1032), taskbar] };
        let me = r(100, 100, 900, 700);
        assert_eq!(room.hideout(&me, &inner(&me), &room.monitors[0], false), None);
        // Behind a smaller window, one pixel at its edge has to do.
        let room = Room { front: vec![r(47, 20, 1873, 913)], counted: vec![r(40, 20, 1880, 920)], ..room };
        let to = room.hideout(&me, &inner(&me), &room.monitors[0], false).unwrap();
        assert_eq!((to, room.seen(&inner(&to))), (r(39, 100, 839, 700), 593));
    }
}
