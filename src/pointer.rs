//! Claude's pointer as the user sees it: an arrow that glides over the window Claude works in, with a ring at
//! every click. It's only a picture. Clicks go through it, it never gets the focus, and whatever covers the
//! window covers the arrow as well.
use crate::capture::visible_rect;
use crate::{user, win};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Set by --no-pointer.
pub static OFF: AtomicBool = AtomicBool::new(false);

/// The class of the arrow's windows, by which others can tell them from real ones.
pub const CLASS: &str = "livedesk pointer";

/// How long it takes to show up, to fade away, and to show a click, all in ms.
const COME: f32 = 150.0;
const LEAVE: f32 = 200.0;
const RING: f32 = 420.0;
/// After this long without anything new, it fades away.
const STAY: Duration = Duration::from_secs(20);

type Spot = (f32, f32);

fn since(t: Instant, now: Instant) -> f32 {
    now.saturating_duration_since(t).as_secs_f32() * 1000.0
}

/// Fast at first, slow at the end.
fn ease(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

/// What the arrow is doing. Positions are pixels from the window's corner, so it moves along with the window.
struct Hand {
    h: isize,
    from: Spot,
    to: Spot,
    /// When it set off, and how many ms it takes.
    off: Instant,
    takes: f32,
    came: Instant,
    leaves: Option<Instant>,
    press: Option<(Instant, Spot)>,
    /// When Claude last did something with it, and the user's last input at that time.
    used: Instant,
    input: u32,
}

static HAND: Mutex<Option<Hand>> = Mutex::new(None);

fn hand() -> MutexGuard<'static, Option<Hand>> {
    HAND.lock().unwrap_or_else(|e| e.into_inner())
}

impl Hand {
    fn at(&self, now: Instant) -> Spot {
        let k = ease(since(self.off, now) / self.takes);
        (self.from.0 + (self.to.0 - self.from.0) * k, self.from.1 + (self.to.1 - self.from.1) * k)
    }

    /// How clearly it can be seen, from 0 to 1.
    fn strength(&self, now: Instant) -> f32 {
        let left = self.leaves.map_or(1.0, |t| 1.0 - since(t, now) / LEAVE);
        (since(self.came, now) / COME).min(left).clamp(0.0, 1.0)
    }

    fn gone(&self, now: Instant) -> bool {
        self.leaves.is_some_and(|t| since(t, now) >= LEAVE)
    }

    fn moving(&self, now: Instant) -> bool {
        self.leaves.is_some() || since(self.off, now) < self.takes || since(self.came, now) < COME || self.press.is_some_and(|p| since(p.0, now) < RING)
    }

    /// On its way to another place, from wherever it is now.
    fn go(&mut self, to: Spot, size: f32, now: Instant) {
        if self.leaves.is_some() {
            self.came = now - Duration::from_secs_f32(self.strength(now) * COME / 1000.0);
            self.leaves = None;
        }
        self.used = now;
        if (to.0 - self.to.0).abs().max((to.1 - self.to.1).abs()) < 1.0 {
            return; // it's there, or on its way there already
        }
        self.from = self.at(now);
        let far = (to.0 - self.from.0).hypot(to.1 - self.from.1) / size;
        (self.to, self.off, self.takes) = (to, now, (60.0 + 3.0 * far.sqrt()).min(180.0));
    }
}

/// How much larger things are on the monitor at a point than on an ordinary one.
fn size_at(p: POINT) -> f32 {
    let (mut x, mut y) = (96, 96);
    let _ = unsafe { GetDpiForMonitor(MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST), MDT_EFFECTIVE_DPI, &mut x, &mut y) };
    x as f32 / 96.0
}

/// Whether the user can see a window at a point, or whether something else is in front of it there.
fn seen(h: HWND, popups: &[HWND], p: POINT) -> bool {
    let there = win::root(unsafe { WindowFromPoint(p) });
    !win::minimized(h) && (there == h || popups.contains(&there))
}

/// Sends the arrow to a point on the screen, without waiting for it.
pub fn go(h: HWND, p: POINT) {
    if OFF.load(Ordering::Relaxed) {
        return;
    }
    let (r, now, size) = (visible_rect(h), Instant::now(), size_at(p));
    let to = ((p.x - r.left) as f32, (p.y - r.top) as f32);
    let mut hand = hand();
    if hand.as_ref().is_none_or(|x| x.h != win::id(h) || x.gone(now)) {
        let from = (to.0 + 60.0 * size, to.1 + 60.0 * size);
        *hand = Some(Hand { h: win::id(h), from, to: from, off: now, takes: 1.0, came: now, leaves: None, press: None, used: now, input: 0 });
    }
    if let Some(x) = hand.as_mut() {
        x.go(to, size, now);
        x.input = user::last_input();
    }
    drop(hand);
    wake();
}

/// Waits until the arrow is nearly where it's going, if the user can see that place.
pub fn arrive() {
    let Some((h, to, left)) = hand().as_ref().map(|x| (HWND(x.h as *mut _), x.to, x.takes * 0.6 - since(x.off, Instant::now()))) else { return };
    let r = visible_rect(h);
    if left > 0.0 && seen(h, &win::popups(h), POINT { x: r.left + to.0 as i32, y: r.top + to.1 as i32 }) {
        std::thread::sleep(Duration::from_secs_f32(left / 1000.0));
    }
}

/// Shows a press of the button where the arrow is going.
pub fn press() {
    if let Some(x) = hand().as_mut() {
        (x.press, x.used) = (Some((Instant::now(), x.to)), Instant::now());
    }
    wake();
}

/// Claude is done with a window, so the arrow in it fades away.
pub fn leave(h: HWND) {
    if let Some(x) = hand().as_mut().filter(|x| x.h == win::id(h)) {
        x.leaves.get_or_insert(Instant::now());
        wake();
    }
}

/// Tells the thread that draws the arrow that there's something new. The first time, it starts it.
fn wake() {
    static THREAD: OnceLock<u32> = OnceLock::new();
    let thread = *THREAD.get_or_init(|| {
        let (tell, told) = channel();
        std::thread::spawn(move || {
            unsafe {
                let _ = PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE); // gives it a message queue
                let _ = tell.send(GetCurrentThreadId());
            }
            show();
        });
        told.recv().unwrap_or(0)
    });
    let _ = unsafe { PostThreadMessageW(thread, WM_NULL, WPARAM(0), LPARAM(0)) };
}

enum Next {
    Frame,
    Glance,
    Sleep,
}

/// Draws the arrow as long as this process lives.
fn show() {
    let (Some(mut arrow), Some(mut ring)) = (Sheet::new(), Sheet::new()) else { return };
    let mut visitor = None;
    loop {
        let next = draw(&mut arrow, &mut ring, &mut visitor);
        unsafe {
            match next {
                Next::Frame if DwmFlush().is_ok() => {}
                Next::Frame => std::thread::sleep(Duration::from_millis(10)),
                Next::Glance => drop(MsgWaitForMultipleObjects(None, false, 40, QS_ALLINPUT)),
                Next::Sleep => drop(WaitMessage()),
            }
            let mut m = MSG::default();
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&m);
            }
        }
    }
}

/// One picture of the arrow and the ring. `visitor` is since when the user has been in the window.
fn draw(arrow: &mut Sheet, ring: &mut Sheet, visitor: &mut Option<Instant>) -> Next {
    let now = Instant::now();
    let Some((h, at, to, strength, press, moving, used, input)) = ({
        let mut hand = hand();
        if hand.as_ref().is_some_and(|x| x.gone(now) || win::gone(HWND(x.h as *mut _))) {
            *hand = None;
        }
        hand.as_ref().map(|x| (HWND(x.h as *mut _), x.at(now), x.to, x.strength(now), x.press, x.moving(now), x.used, x.input))
    }) else {
        arrow.hide();
        ring.hide();
        return Next::Sleep;
    };
    let (popups, front) = (win::popups(h), win::root(unsafe { GetForegroundWindow() }));
    // When a program jumps to the front, the user has their own window back sooner than this.
    let here = (front == h || popups.contains(&front)) && user::last_input() != input;
    *visitor = if here { visitor.or(Some(now)) } else { None };
    if now - used > STAY || visitor.is_some_and(|t| since(t, now) > 60.0) {
        leave(h);
    }
    let r = visible_rect(h);
    let place = |s: Spot| POINT { x: r.left + s.0.round() as i32, y: r.top + s.1.round() as i32 };
    // Where it's going counts, so that it doesn't blink on its way past something else.
    if !seen(h, &popups, place(to)) {
        arrow.hide();
        ring.hide();
        return Next::Glance;
    }
    stay_above(popups.first().copied().unwrap_or(h), [ring.h, arrow.h]);
    let size = size_at(place(to));
    let pressed = press.map(|p| (since(p.0, now), p.1));
    // It gives a little under a press.
    let give = pressed.map_or(0.0, |(t, _)| if t < 180.0 { (t / 180.0 * std::f32::consts::PI).sin() } else { 0.0 });
    let shape = size * (1.0 - 0.14 * give);
    arrow.lay(place(at), -MARGIN * size, REACH * size, strength, (shape * 1000.0) as u32, |p| shade_arrow(p, shape));
    match pressed {
        Some((t, spot)) if t < RING => ring.lay(place(spot), -26.0 * size, 26.0 * size, strength, t.to_bits(), |p| shade_ring(p, size, t / RING)),
        _ => ring.hide(),
    }
    if moving { Next::Frame } else { Next::Glance }
}

/// Keeps the sheets right in front of a window, the last one first, so that whatever covers it covers them too.
fn stay_above(window: HWND, sheets: [HWND; 2]) {
    let before = |w: HWND| unsafe { GetWindow(w, GW_HWNDPREV) }.unwrap_or_default();
    let on_top = win::on_top(window);
    if before(window) == sheets[0] && before(sheets[0]) == sheets[1] && win::on_top(sheets[1]) == on_top {
        return;
    }
    let put = |sheet, after| unsafe { SetWindowPos(sheet, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER) };
    for sheet in sheets {
        if win::on_top(sheet) != on_top {
            let _ = put(sheet, if on_top { HWND_TOPMOST } else { HWND_NOTOPMOST });
        }
        let above = win::above(window).filter(|w| win::on_top(*w) == on_top);
        let _ = put(sheet, above.unwrap_or(if on_top { HWND_TOPMOST } else { HWND_TOP }));
    }
}

/// Room around the tip of the arrow for its shadow, and how far the arrow with its shadow reaches from there.
const MARGIN: f32 = 9.0;
const REACH: f32 = 36.0;

/// Claude's orange: red, green, blue.
const ORANGE: [f32; 3] = [0.851, 0.467, 0.341];

/// How far a point is from the edge of the arrow whose tip is at 0,0. Negative means inside.
fn from_arrow(p: Spot) -> f32 {
    const CORNERS: [Spot; 4] = [(2.7, 2.7), (20.4, 9.1), (11.6, 11.6), (9.1, 20.4)];
    let (mut nearest, mut inside) = (f32::MAX, false);
    for (n, a) in CORNERS.iter().enumerate() {
        let b = CORNERS[(n + 1) % CORNERS.len()];
        let (side, me) = ((b.0 - a.0, b.1 - a.1), (p.0 - a.0, p.1 - a.1));
        let k = ((me.0 * side.0 + me.1 * side.1) / (side.0 * side.0 + side.1 * side.1)).clamp(0.0, 1.0);
        nearest = nearest.min((me.0 - side.0 * k).hypot(me.1 - side.1 * k));
        inside ^= (a.1 > p.1) != (b.1 > p.1) && p.0 < side.0 * (p.1 - a.1) / side.1 + a.0;
    }
    if inside { -nearest } else { nearest }
}

/// Orange inside, white around it. `inner` and `outer` say how much of a pixel is within the orange and within
/// the white edge, and `dark` is the shadow below both. Red, green, blue and alpha, already multiplied.
fn blend(inner: f32, outer: f32, dark: f32) -> [f32; 4] {
    let colour = |c: usize| ORANGE[c] * inner + (outer - inner).max(0.0);
    let alpha = outer.max(inner);
    [colour(0), colour(1), colour(2), alpha + dark * (1.0 - alpha)]
}

/// The colour of the arrow at so many pixels from its tip.
fn shade_arrow(p: Spot, size: f32) -> [f32; 4] {
    let (x, y) = (p.0 / size, p.1 / size);
    let d = from_arrow((x, y));
    let within = |edge: f32| ((edge - d) * size + 0.5).clamp(0.0, 1.0);
    let shadow = (1.0 - (from_arrow((x, y - 1.8)) - 1.5) / 7.0).clamp(0.0, 1.0);
    blend(within(1.8), within(3.6), 0.34 * shadow * shadow)
}

/// The colour of the ring at so many pixels from its middle, `t` of the way from the click to its end.
fn shade_ring(p: Spot, size: f32, t: f32) -> [f32; 4] {
    let far = p.0.hypot(p.1) / size;
    let (radius, line) = (5.0 + 16.0 * ease(t), 3.0 - 1.6 * t);
    let within = |edge: f32| ((edge - (far - radius).abs()) * size + 0.5).clamp(0.0, 1.0);
    let faint = (1.0 - t).powf(0.8);
    let disc = 0.22 * ((radius - far) * size + 0.5).clamp(0.0, 1.0);
    let edge = blend(within(line / 2.0), within(line / 2.0 + 0.8), 0.0);
    std::array::from_fn(|c| (edge[c] + if c < 3 { ORANGE[c] } else { 1.0 } * disc * (1.0 - edge[3])) * faint)
}

/// A square picture, `to - from` pixels wide, in the order Windows wants it: blue, green, red, alpha.
fn paint(from: f32, to: f32, shade: impl Fn(Spot) -> [f32; 4]) -> (i32, Vec<u8>) {
    let side = (to - from).ceil() as i32;
    let mut all = Vec::with_capacity((side * side * 4) as usize);
    for y in 0..side {
        for x in 0..side {
            let c = shade((from.floor() + x as f32 + 0.5, from.floor() + y as f32 + 0.5));
            let byte = |v: f32| (v * 255.0 + 0.5) as u8;
            all.extend([byte(c[2]), byte(c[1]), byte(c[0]), byte(c[3])]);
        }
    }
    (side, all)
}

/// A small see-through window that shows one picture.
struct Sheet {
    h: HWND,
    /// What it shows: where, how strongly, and which picture.
    shown: Option<(POINT, u8, u32)>,
}

impl Sheet {
    fn new() -> Option<Sheet> {
        extern "system" fn plain(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            match m {
                WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
                _ => unsafe { DefWindowProcW(h, m, w, l) },
            }
        }
        unsafe {
            let class = WNDCLASSW { lpfnWndProc: Some(plain), lpszClassName: w!("livedesk pointer"), ..Default::default() };
            RegisterClassW(&class);
            let look = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            let h = CreateWindowExW(look, class.lpszClassName, w!(""), WS_POPUP, 0, 0, 1, 1, None, None, None, None).ok()?;
            Some(Sheet { h, shown: None })
        }
    }

    fn hide(&mut self) {
        if self.shown.take().is_some() {
            let _ = unsafe { ShowWindow(self.h, SW_HIDE) };
        }
    }

    /// Shows a picture that reaches `from..to` pixels from a point in both directions. `which` tells it from other
    /// pictures, so the same one isn't painted twice.
    fn lay(&mut self, p: POINT, from: f32, to: f32, strength: f32, which: u32, shade: impl Fn(Spot) -> [f32; 4]) {
        let now = (p, (strength * 255.0) as u8, which);
        if self.shown == Some(now) {
            return;
        }
        let (side, picture) = paint(from, to, shade);
        let corner = POINT { x: p.x + from.floor() as i32, y: p.y + from.floor() as i32 };
        unsafe {
            let dc = CreateCompatibleDC(None);
            let header = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: side, biHeight: -side, biPlanes: 1, biBitCount: 32, ..Default::default() };
            let mut bits = std::ptr::null_mut();
            if let Ok(bitmap) = CreateDIBSection(None, &BITMAPINFO { bmiHeader: header, ..Default::default() }, DIB_RGB_COLORS, &mut bits, None, 0) {
                std::ptr::copy_nonoverlapping(picture.as_ptr(), bits as *mut u8, picture.len());
                let old = SelectObject(dc, bitmap.into());
                let mix = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: now.1, AlphaFormat: AC_SRC_ALPHA as u8 };
                let _ = UpdateLayeredWindow(self.h, None, Some(&corner), Some(&SIZE { cx: side, cy: side }), Some(dc), Some(&POINT::default()), COLORREF(0), Some(&mix), ULW_ALPHA);
                SelectObject(dc, old);
                let _ = DeleteObject(bitmap.into());
            }
            let _ = DeleteDC(dc);
            if self.shown.is_none() {
                let _ = SetWindowPos(self.h, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW);
            }
        }
        self.shown = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at_rest(now: Instant, at: Spot) -> Hand {
        Hand { h: 1, from: at, to: at, off: now, takes: 1.0, came: now, leaves: None, press: None, used: now, input: 0 }
    }

    #[test]
    fn it_glides_and_never_takes_long() {
        let start = Instant::now();
        let after = |ms: u64| start + Duration::from_millis(ms);
        let mut x = at_rest(start, (100.0, 100.0));
        x.go((1100.0, 100.0), 1.0, start);
        assert_eq!((x.at(start), x.at(after(300))), ((100.0, 100.0), (1100.0, 100.0)));
        assert!(x.takes > 120.0 && x.takes <= 180.0);
        // When a click may come, it's as good as there.
        assert!(x.at(after((x.takes * 0.6) as u64)).0 > 1030.0);
        // Sent somewhere else on the way, it goes on from where it is.
        let (there, now) = (x.at(after(50)), after(50));
        x.go((100.0, 600.0), 1.0, now);
        assert_eq!(x.at(now), there);
        assert_eq!(x.at(after(400)), (100.0, 600.0));
        // Sent where it's going already, it doesn't start again.
        let off = x.off;
        x.go((100.4, 600.0), 1.0, after(60));
        assert_eq!(x.off, off);
    }

    #[test]
    fn it_fades_in_and_out_without_a_jump() {
        let start = Instant::now();
        let after = |ms: u64| start + Duration::from_millis(ms);
        let mut x = at_rest(start, (0.0, 0.0));
        assert_eq!((x.strength(start), x.strength(after(200))), (0.0, 1.0));
        x.leaves = Some(after(1000));
        assert!(!x.gone(after(1100)) && x.gone(after(1200)));
        let half = x.strength(after(1100));
        assert!((half - 0.5).abs() < 0.01);
        x.go((50.0, 0.0), 1.0, after(1100));
        assert!((x.strength(after(1100)) - half).abs() < 0.02);
        assert_eq!(x.strength(after(1300)), 1.0);
    }

    /// Windows expects colours that are already multiplied with their alpha, so none may be brighter than it.
    #[test]
    fn the_pictures_are_right_for_windows() {
        for size in [1.0, 1.25, 2.0] {
            let (side, arrow) = paint(-MARGIN * size, REACH * size, |p| shade_arrow(p, size));
            let pixel = |all: &[u8], side: i32, x: f32, y: f32, margin: f32| {
                let at = |v: f32| ((v + margin) * size) as i32;
                let i = ((at(y) * side + at(x)) * 4) as usize;
                [all[i], all[i + 1], all[i + 2], all[i + 3]]
            };
            assert_eq!(pixel(&arrow, side, 8.0, 8.0, MARGIN), [87, 119, 217, 255]); // orange
            assert!(pixel(&arrow, side, 1.0, 1.0, MARGIN)[3] > 200); // the tip is where the click is
            let (wide, ring) = paint(-26.0 * size, 26.0 * size, |p| shade_ring(p, size, 0.4));
            for (side, all) in [(side, &arrow), (wide, &ring)] {
                assert!(all.chunks_exact(4).all(|p| p[0].max(p[1]).max(p[2]) <= p[3]));
                // Nothing is cut off at the edge.
                let edge = |n: i32| (0..side).map(move |k| [n * side + k, k * side + n]).flatten();
                assert!([0, side - 1].into_iter().flat_map(edge).all(|i| all[i as usize * 4 + 3] < 6));
            }
        }
    }
}
