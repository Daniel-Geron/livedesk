//! Working in windows: the live view, the steps, and staying out of the user's way.
use crate::capture::{self, visible_rect, Live};
use crate::picture::{Frame, Grid};
use crate::page::{self, Page};
use crate::uia::{self, short, Control, Uia};
use crate::user::{self, User};
use crate::{input, pointer, start, taskbar, win};
use serde_json::Value;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};
use windows::core::HSTRING;
use windows::Win32::Foundation::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Set when the call that's running is cancelled.
pub static STOP: AtomicBool = AtomicBool::new(false);

/// After this long without a call, a window is let go and put back the way it was.
const IDLE: Duration = Duration::from_secs(60);

/// Pictures are at most this big: large enough to read, small enough to be quick.
const LONG_SIDE: f64 = 1400.0;
const PIXELS: f64 = 1_100_000.0;

/// At most so many characters of text and pictures in one reply.
const MOST_TEXT: usize = 30_000;
const MOST_PICTURES: usize = 10;

/// Pictures with a line about each, and texts.
type Parts = Vec<(String, Option<Vec<u8>>)>;

pub struct Reply {
    pub text: String,
    pub parts: Parts,
    pub failed: bool,
}

/// How long to wait for a window, in ms: to react at all, to be quiet again, and at most, also while the next
/// page is loading.
struct Pace {
    react: u64,
    quiet: u64,
    most: u64,
    load: u64,
}
static BETWEEN_STEPS: Pace = Pace { react: 150, quiet: 80, most: 1000, load: 8000 };
static AT_THE_END: Pace = Pace { react: 500, quiet: 220, most: 3000, load: 10_000 };
/// When what was waited for is there already.
static AFTER_WAITING: Pace = Pace { react: 100, quiet: 100, most: 1500, load: 1500 };
/// After turning the wheel where there's probably nothing further to scroll to.
static LONG_SHOT: Pace = Pace { react: 200, quiet: 100, most: 1500, load: 1500 };

/// Whether a page is loading, and whether the old one is still on show meanwhile.
#[derive(Clone, Copy, PartialEq)]
enum Loading {
    No,
    Old,
    New,
}

/// How waiting for a window went: how many ms after the start it last changed, and whether it was quiet in
/// the end.
struct Calm {
    change: Option<u64>,
    quiet: bool,
    loading: Loading,
}

/// What the steps of one call have brought so far.
struct Run {
    /// The window before the last thing Claude did. Once it has been waited for, the window as it is now.
    last: Look,
    /// How to wait for it before looking at it, unless that's done already.
    due: Option<&'static Pace>,
    parts: Parts,
    notes: Vec<String>,
    /// The last picture made in this call. Until the call is over, positions mean the one from before.
    made: Option<View>,
}

/// A text that's being waited for.
struct Search {
    wanted: String,
    /// The page and the ones embedded in it.
    pages: Vec<Control>,
    loading: Loading,
    tries: u32,
}

impl Search {
    fn new(what: &str) -> Search {
        Search { wanted: uia::plain(what), pages: vec![], loading: Loading::No, tries: 0 }
    }
}

/// What a window looks like at one moment.
#[derive(Clone)]
struct Look {
    frame: Frame,
    grid: Grid,
    /// Where the window is, and where its picture starts.
    window: RECT,
    corner: POINT,
    popups: Vec<(HWND, RECT)>,
}

/// How the last picture maps to the window: its corner there, its scale and its size.
#[derive(Clone, Copy)]
struct View {
    x: f64,
    y: f64,
    scale: f64,
    size: (i32, i32),
    window: (i32, i32),
}

/// Something that happened in a window between two pictures.
struct Moment {
    at: Instant,
    jpeg: Vec<u8>,
}

/// What happened in a window since the last picture: how often it changed, and pictures from all
/// over that time.
#[derive(Default)]
struct Past {
    changes: usize,
    first: Option<Instant>,
    moments: Vec<Moment>,
    /// The least time between two moments. It grows when there are too many.
    apart: Duration,
}

impl Past {
    /// Whether a change now is worth a picture.
    fn wants(&mut self, now: Instant) -> bool {
        self.changes += 1;
        self.first.get_or_insert(now);
        self.moments.last().is_none_or(|m| now - m.at >= self.apart)
    }

    fn add(&mut self, at: Instant, jpeg: Vec<u8>) {
        self.moments.push(Moment { at, jpeg });
        if self.moments.len() > 40 {
            let mut n = 0;
            self.moments.retain(|_| (n += 1, n % 2 == 1).1);
            let whole = self.moments[self.moments.len() - 1].at - self.moments[0].at;
            self.apart = whole / (self.moments.len() - 1) as u32;
        }
    }

    /// At most so many of the pictures, evenly spread.
    fn some(self, most: usize) -> Vec<Moment> {
        let n = self.moments.len();
        let due = |k: usize| n <= most || k * most / n != (k + 1) * most / n;
        self.moments.into_iter().enumerate().filter(|(k, _)| due(*k)).map(|(_, m)| m).collect()
    }
}

/// A window Claude is working in.
struct Work {
    h: HWND,
    asked: String,
    claim: HANDLE,
    live: Option<Live>,
    view: Option<View>,
    pointer: Option<POINT>,
    /// The page as it was before Claude last did something, and when that was.
    page: Option<Page>,
    acted: Option<Instant>,
    /// The address that's on show, and since when.
    came: (String, Instant),
    used: Instant,
    /// Where the window was and where it was put, if it had to be moved to go on drawing.
    moved: Option<(RECT, RECT)>,
    was_minimized: bool,
    described: bool,
    shown: Option<Grid>,
    recorded: u64,
    past: Past,
}

fn size(r: &RECT) -> (i32, i32) {
    (r.right - r.left, r.bottom - r.top)
}

impl Look {
    /// The window with its open menus and dialogs as one picture, and where that starts on the screen.
    fn whole(&self) -> (Frame, POINT) {
        if self.popups.is_empty() {
            return (self.frame.clone(), self.corner);
        }
        let me = RECT { left: self.corner.x, top: self.corner.y, right: self.corner.x + self.frame.w, bottom: self.corner.y + self.frame.h };
        let area = |r: &RECT| size(r).0 as i64 * size(r).1 as i64;
        let mut all = me;
        for (_, r) in &self.popups {
            let bigger = RECT { left: all.left.min(r.left), top: all.top.min(r.top), right: all.right.max(r.right), bottom: all.bottom.max(r.bottom) };
            if area(&bigger) <= area(&me).max(500_000) * 5 / 2 {
                all = bigger;
            }
        }
        let mut canvas = self.frame.crop(all.left - me.left, all.top - me.top, size(&all).0, size(&all).1);
        for (h, r) in self.popups.iter().rev() {
            if let Some((f, x, y)) = capture::print(*h).map(|f| f.without_rim()) {
                canvas.paste(&f, r.left - all.left + x, r.top - all.top + y);
            }
        }
        (canvas, POINT { x: all.left, y: all.top })
    }
}

impl Work {
    fn open(h: HWND, asked: String) -> Result<Work, String> {
        let name = HSTRING::from(format!("Local\\livedesk-{}", win::id(h)));
        let claim = unsafe { CreateMutexW(None, false, &name) }.map_err(|e| e.message())?;
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            let _ = unsafe { CloseHandle(claim) };
            return Err("Another Claude session is working in this window right now.".into());
        }
        Ok(Work {
            h, asked, claim, live: None, view: None, pointer: None, page: None, acted: None,
            came: (String::new(), Instant::now()), used: Instant::now(), moved: None, was_minimized: false, described: false, shown: None, recorded: 0, past: Past::default(),
        })
    }

    /// Makes sure the window is drawing and being watched, without the user noticing.
    fn wake(&mut self) -> Result<(), String> {
        let h = self.h;
        if win::gone(h) {
            return Err("The window was closed.".into());
        }
        if win::minimized(h) {
            to_back(h);
            let _ = unsafe { ShowWindowAsync(h, SW_SHOWNOACTIVATE) };
            let start = Instant::now();
            while win::minimized(h) && start.elapsed() < Duration::from_secs(2) {
                sleep(Duration::from_millis(2));
            }
            win::onto_the_screen(h);
            to_back(h);
            self.was_minimized = true;
        }
        if self.live.is_none() {
            self.live = Live::start(h).ok();
        }
        // Browsers stop drawing when they think nobody can see them; other programs don't care.
        if self.is_browser() && win::asleep(h) {
            let now = win::outer_rect(h);
            let from = self.moved.filter(|m| m.1 == now).map_or(now, |m| m.0);
            if let Some(to) = win::hideout(h, &from) {
                if win::maximized(h) {
                    win::count_border(h, true);
                }
                let _ = unsafe { SetWindowPos(h, None, to.left, to.top, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) };
                self.moved = Some((from, to));
                // It takes the program a moment to notice and draw again.
                let (start, before) = (Instant::now(), self.count());
                while self.count() < before + 2 && start.elapsed() < Duration::from_millis(1500) {
                    sleep(Duration::from_millis(20));
                }
            }
        }
        Ok(())
    }

    fn is_browser(&self) -> bool {
        input::is_browser(self.h)
    }

    /// What to say about a browser window that can't be kept awake.
    fn sleeps(&self) -> &'static str {
        if self.is_browser() && win::asleep(self.h) { " Something covers the whole window, so the browser has stopped showing its page. Ask the user to uncover a corner of it." } else { "" }
    }

    fn count(&self) -> u64 {
        self.live.as_ref().map_or(0, |l| l.count())
    }

    fn snap(&mut self) -> Result<Look, String> {
        let h = self.h;
        if win::gone(h) {
            return Err("The window was closed.".into());
        }
        let live = self.live.as_mut().and_then(|l| l.read(Duration::from_millis(1200)).ok());
        let frame = live.or_else(|| capture::print(h)).ok_or("Windows gave no picture of this window.")?;
        let (window, outer) = (visible_rect(h), win::outer_rect(h));
        // A few windows are captured together with their invisible border.
        let from = if frame.w != size(&window).0 && frame.w == size(&outer).0 { &outer } else { &window };
        let popups = win::popups(h).into_iter().map(|p| (p, visible_rect(p))).collect();
        Ok(Look { grid: frame.grid(), corner: POINT { x: from.left, y: from.top }, frame, window, popups })
    }

    /// A picture of the window, or of a part of the last picture, as JPEG.
    fn picture(&mut self, look: &Look, area: Option<[f64; 4]>) -> Result<Vec<u8>, String> {
        let (mut frame, corner) = look.whole();
        let (mut x, mut y) = ((corner.x - look.window.left) as f64, (corner.y - look.window.top) as f64);
        let mut largest = 1.0;
        if let Some([x1, y1, x2, y2]) = area {
            let v = self.view.ok_or("There's no picture to take that area from yet. Look at the window first.")?;
            let (left, top) = ((v.x + x1.min(x2) / v.scale - x).round() as i32, (v.y + y1.min(y2) / v.scale - y).round() as i32);
            let (w, h) = (((x2 - x1).abs() / v.scale).round() as i32, ((y2 - y1).abs() / v.scale).round() as i32);
            if w < 8 || h < 8 || left >= frame.w || top >= frame.h || left + w <= 0 || top + h <= 0 {
                return Err(format!("That area isn't in the last picture, which is {}x{}.", v.size.0, v.size.1));
            }
            frame = frame.crop(left, top, w, h);
            (x, y, largest) = (x + left as f64, y + top as f64, 2.0);
        }
        let (w, h) = (frame.w as f64, frame.h as f64);
        let scale = (LONG_SIDE / w.max(h)).min((PIXELS / (w * h)).sqrt()).min(largest);
        frame = frame.resize((w * scale).round() as i32, (h * scale).round() as i32);
        self.view = Some(View { x, y, scale, size: (frame.w, frame.h), window: size(&look.window) });
        if let Some(p) = self.pointer.take() {
            frame.pointer(((p.x as f64 - x) * scale) as i32, ((p.y as f64 - y) * scale) as i32);
        }
        (self.shown, self.recorded, self.past) = (Some(look.grid.clone()), self.count(), Past::default());
        frame.jpeg().map_err(|e| e.message())
    }

    /// A position in the last picture, as a point on the screen.
    fn point(&self, x: f64, y: f64) -> Result<POINT, String> {
        let v = self.view.ok_or("There's no picture of this window yet. Look at it first, or use a name.")?;
        if x < 0.0 || y < 0.0 || x > v.size.0 as f64 || y > v.size.1 as f64 {
            return Err(format!("{x},{y} is outside the last picture, which is {}x{}.", v.size.0, v.size.1));
        }
        let r = visible_rect(self.h);
        if size(&r) != v.window {
            return Err("The window has changed size since the last picture, so positions in it no longer fit.".into());
        }
        Ok(POINT { x: r.left + (v.x + (x + 0.5) / v.scale).floor() as i32, y: r.top + (v.y + (y + 0.5) / v.scale).floor() as i32 })
    }

    /// The other way round: where something on the screen is in the last picture.
    fn in_picture(&self, p: POINT) -> (i32, i32) {
        let (r, Some(v)) = (visible_rect(self.h), self.view) else { return (0, 0) };
        ((((p.x - r.left) as f64 - v.x) * v.scale).round() as i32, (((p.y - r.top) as f64 - v.y) * v.scale).round() as i32)
    }

    /// Claude's pointer goes to a place on the screen: in the next picture, and for the user to see.
    fn mark(&mut self, p: POINT) {
        let r = visible_rect(self.h);
        self.pointer = Some(POINT { x: p.x - r.left, y: p.y - r.top });
        pointer::go(self.h, p);
    }

    /// The page that's on show, if the browser says so.
    fn ask(&mut self) -> Option<Page> {
        let page = page::ask(self.h);
        if let Some(p) = page.as_ref().filter(|p| p.address != self.came.0) {
            self.came = (p.address.clone(), Instant::now());
        }
        page
    }

    /// Gives a page that has only just come some time to finish loading. Until then things still move around in it, and
    /// there's no telling whether a click has led to the next one.
    fn let_it_load(&mut self) {
        while self.ask().is_some_and(|p| p.loading) && self.came.1.elapsed() < Duration::from_secs(3) && !STOP.load(Ordering::Relaxed) {
            wait(30);
        }
    }

    /// Whether the browser is loading a page because of what Claude did last. One that was loading before that
    /// doesn't count, because some never stop. `was` is the answer from a moment ago.
    fn loading(&mut self, was: Loading) -> Loading {
        match (self.ask(), &self.page) {
            (Some(now), Some(before)) if now.loading && now != *before => if now.address == before.address { Loading::Old } else { Loading::New },
            // Between two pages there's none for a moment.
            (None, _) if input::is_firefox(self.h) => was,
            _ => Loading::No,
        }
    }

    /// Whether a page is loading at all, no matter why.
    fn busy(&mut self) -> bool {
        input::is_firefox(self.h) && self.ask().is_none_or(|p| p.loading)
    }

    /// Waits until the window has reacted and is quiet again. `look` is what it looked like before, and in the
    /// end what it looks like now.
    fn settle(&mut self, look: &mut Look, pace: &Pace) -> Result<Calm, String> {
        let ms = |t: Instant| t.elapsed().as_millis() as u64;
        let (start, mut count) = (Instant::now(), u64::MAX);
        let (mut change, mut busy) = (None::<Instant>, vec![]);
        // Since when no page has been loading, and when that was last asked.
        let (mut loading, mut free, mut asked) = (Loading::No, start, None::<Instant>);
        loop {
            sleep(Duration::from_millis(15));
            if win::gone(self.h) {
                return Err("The window was closed.".into());
            }
            let same_popups = win::popups(self.h).iter().map(|p| (*p, visible_rect(*p))).eq(look.popups.iter().copied());
            if self.count() != count || !same_popups || self.live.is_none() {
                count = self.count();
                let now = self.snap()?;
                if now.grid.new_changes(&look.grid, &mut busy) > 4 || !same_popups {
                    change = Some(Instant::now());
                }
                *look = now;
            }
            if asked.is_none_or(|t| ms(t) >= 60) {
                let now = self.loading(loading);
                if loading != Loading::No && now == Loading::No {
                    (free, change) = (Instant::now(), Some(Instant::now())); // the last of it may still have to be drawn
                }
                (loading, asked) = (now, Some(Instant::now()));
            }
            let (react, quiet, most) = match loading {
                Loading::No => (pace.react, pace.quiet, pace.most),
                Loading::New => (pace.load, pace.quiet * 3, pace.load),
                Loading::Old => (pace.load, pace.load, pace.load),
            };
            let quiet = match change {
                None => ms(free) >= react,
                Some(c) => ms(c) >= quiet,
            };
            if quiet || ms(if loading == Loading::No { free } else { start }) >= most || STOP.load(Ordering::Relaxed) {
                return Ok(Calm { change: change.map(|c| (c - start).as_millis() as u64), quiet, loading });
            }
        }
    }

    /// Notes what the window looks like now if it has changed, so nothing gets lost between two calls.
    fn record(&mut self) {
        let count = self.count();
        if count == self.recorded || self.shown.is_none() {
            return;
        }
        self.recorded = count;
        let Ok(look) = self.snap() else { return };
        if self.shown.as_ref().is_some_and(|g| g.changes(&look.grid) < 6) {
            return;
        }
        let now = Instant::now();
        if self.past.wants(now) {
            let frame = look.whole().0;
            let scale = (900.0 / frame.w.max(frame.h) as f64).min(1.0);
            let small = frame.resize((frame.w as f64 * scale) as i32, (frame.h as f64 * scale) as i32);
            if let Ok(jpeg) = small.jpeg() {
                self.past.add(now, jpeg);
            }
        }
        self.shown = Some(look.grid);
    }

    /// Stops watching and puts the window back where the user had it.
    fn let_go(&mut self) {
        self.live = None;
        pointer::leave(self.h);
        input::leave(self.h);
        self.put_back();
        let front = win::is_part_of(unsafe { GetForegroundWindow() }, self.h);
        if self.was_minimized && !front {
            let _ = unsafe { ShowWindowAsync(self.h, SW_SHOWMINNOACTIVE) };
        }
        let _ = unsafe { CloseHandle(self.claim) };
    }

    fn put_back(&mut self) {
        if let Some((from, to)) = self.moved.take() {
            if win::maximized(self.h) {
                win::count_border(self.h, false);
            }
            if win::outer_rect(self.h) == to {
                let _ = unsafe { SetWindowPos(self.h, None, from.left, from.top, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS) };
            }
        }
    }
}

#[derive(Default)]
pub struct Desk {
    works: Vec<Work>,
    uia: Option<Uia>,
    user: User,
    /// Where the user's pointer was the last time livedesk looked.
    mouse: POINT,
    /// Things that fit a name equally well, and where they are on the screen.
    fitting: Vec<(String, POINT)>,
}

/// Behind all other windows.
fn to_back(h: HWND) {
    let _ = unsafe { SetWindowPos(h, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };
}

fn numbers<const N: usize>(v: &Value) -> Option<[f64; N]> {
    let list: Vec<f64> = v.as_array()?.iter().filter_map(|n| n.as_f64()).collect();
    list.try_into().ok()
}

fn wait(ms: u64) {
    let start = Instant::now();
    while start.elapsed().as_millis() < ms as u128 && !STOP.load(Ordering::Relaxed) {
        sleep(Duration::from_millis(10));
    }
}

impl Desk {
    /// How long to wait for the next call before looking after the windows again.
    pub fn pause(&self) -> Duration {
        Duration::from_millis(if self.works.is_empty() { 3_600_000 } else { 200 })
    }

    /// Where the user's pointer was the last time and where it is now, if that's somewhere else.
    fn notice_the_mouse(&mut self) -> Option<[POINT; 2]> {
        let places = [std::mem::replace(&mut self.mouse, user::mouse()), self.mouse];
        (places[0] != places[1]).then(|| {
            input::user_moved(places);
            places
        })
    }

    /// Lets go of windows that haven't been used for a while (or of all of them, when livedesk ends), and keeps an eye on
    /// the others.
    pub fn tidy(&mut self, all: bool) {
        let front = unsafe { GetForegroundWindow() };
        let moved = self.notice_the_mouse();
        let under = |p: POINT| win::root(unsafe { WindowFromPoint(p) });
        self.works.retain_mut(|w| {
            if all || win::gone(w.h) || w.used.elapsed() > IDLE {
                w.let_go();
                return false;
            }
            // Two pointers in one window would confuse the program, and the user's comes first.
            if moved.is_some_and(|places| places.map(under).contains(&w.h)) {
                input::leave(w.h);
            }
            // Once people can see it, it belongs where they had it.
            if w.moved.is_some_and(|(from, _)| win::root(front) == w.h || win::seen_at(w.h, &from) > 0) {
                w.put_back();
            }
            w.record();
            true
        });
        if self.works.is_empty() {
            self.uia = None;
        }
        if all {
            self.user.finish();
        }
    }

    /// The window a call is about.
    fn find(&mut self, a: &Value) -> Result<usize, String> {
        let asked = match &a["window"] {
            Value::String(s) => s.trim().to_lowercase(),
            Value::Number(n) => n.to_string(),
            _ => return Err(format!("Which window? Open now:\n{}", win::list())),
        };
        // The same words mean the same window, even when its title has changed since.
        let known = self.works.iter().position(|w| w.asked == asked && !win::gone(w.h));
        let i = match known {
            Some(i) => i,
            None => self.work_on(win::find(&asked)?, asked)?,
        };
        self.works[i].used = Instant::now();
        Ok(i)
    }

    fn work_on(&mut self, h: HWND, asked: String) -> Result<usize, String> {
        if let Some(i) = self.works.iter().position(|w| w.h == h) {
            return Ok(i);
        }
        self.works.push(Work::open(h, asked)?);
        Ok(self.works.len() - 1)
    }

    /// Does something and then lets the user's side rest. Also says what came to the front by itself.
    fn watching_the_user<T>(&mut self, what: impl FnOnce(&mut Desk) -> Result<T, String>) -> Result<(T, Vec<String>), String> {
        self.notice_the_mouse();
        let result = catch_unwind(AssertUnwindSafe(|| what(self)));
        let news = self.user.end();
        self.mouse = user::mouse();
        Ok((result.unwrap_or_else(|e| resume_unwind(e))?, news))
    }

    /// Does something in a window.
    fn in_window(&mut self, i: usize, what: impl FnOnce(&mut Desk) -> Result<Reply, String>) -> Result<Reply, String> {
        let h = self.works[i].h;
        self.user.begin(h);
        let (mut reply, news) = self.watching_the_user(|desk| {
            if win::minimized(h) {
                desk.user.hold_front_now(); // Explorer, for one, wants to come to the front at this
                input::note_press();
            }
            desk.works[i].wake()?;
            what(desk)
        })?;
        for note in news {
            reply.text = format!("{}\n{note}", reply.text).trim().into();
        }
        Ok(reply)
    }

    /// Opens a program, a file or a folder behind the user's windows, and shows what came up.
    pub fn open(&mut self, a: &Value) -> Result<Reply, String> {
        let asked = a["what"].as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or("Open what? A program's name, a path or an address.")?;
        let what = start::find(asked)?;
        let path = std::path::Path::new(asked);
        let words = path.file_name().filter(|_| path.is_absolute()).map_or(asked.into(), |f| f.to_string_lossy()).to_lowercase();
        let already = if path.is_dir() { String::new() } else { win::list_of(&words) };
        if !already.is_empty() && !a["another"].as_bool().unwrap_or(false) {
            return Err(format!("This looks open already:\n{already}\nUse the window's number, or \"another\": true to open one more."));
        }
        let program = std::path::Path::new(&what.0).file_stem().map_or(String::new(), |s| s.to_string_lossy().to_lowercase());
        // A browser puts a new window in front of its others. If the user is in one of those, a letter they type
        // at that moment would go to the new one.
        let theirs = unsafe { GetForegroundWindow() };
        if win::fits(theirs, &words) || win::app_of(theirs).to_lowercase() == program {
            user::wait_for_a_pause();
        }
        self.user.begin_opening(&words);
        let ((h, others), news) = self.watching_the_user(|desk| desk.new_window(&words, &program, what))?;
        let i = self.work_on(h, win::id(h).to_string())?;
        self.works[i].used = Instant::now();
        let steps = a["steps"].as_array().filter(|s| !s.is_empty());
        let mut reply = self.in_window(i, |desk| {
            let mut look = desk.works[i].snap()?;
            desk.works[i].page = Some(Page::default()); // so that the first one counts as new
            desk.works[i].settle(&mut look, &AT_THE_END)?;
            taskbar::stop_blinking(h);
            match steps {
                Some(steps) => desk.take_steps(i, steps, None),
                None => desk.show(i, None, a["controls"].as_bool().unwrap_or(false)),
            }
        })?;
        let others = others.iter().filter(|w| !win::gone(**w)).map(|w| format!("Also new: {}", win::describe(*w)));
        reply.text = news.into_iter().chain(others).chain([reply.text]).collect::<Vec<_>>().join("\n").trim().into();
        Ok(reply)
    }

    /// Starts something and waits for its window. What comes up goes behind the user's windows at once.
    /// Gives the window, and whatever else came up.
    fn new_window(&mut self, words: &str, program: &str, what: (String, String)) -> Result<(HWND, Vec<HWND>), String> {
        let (there, before) = (self.user.windows_before(), win::apps());
        let fitted: Vec<HWND> = before.iter().copied().filter(|w| win::fits(*w, words)).collect();
        let path = std::path::Path::new(&what.0);
        let is_file = path.is_file() && what.1.is_empty() && !what.0.to_lowercase().ends_with(".lnk");
        let is_folder = path.is_dir();
        self.user.hold_front_now();
        input::note_press();
        start::start(what)?;
        let begin = Instant::now();
        let (mut ours, mut theirs): (Vec<(HWND, Instant)>, Vec<HWND>) = (vec![], vec![]);
        while begin.elapsed() < Duration::from_secs(12) {
            if STOP.load(Ordering::Relaxed) {
                return Err("Stopped.".into());
            }
            self.user.go_on_holding();
            input::note_press();
            ours.retain(|w| !win::gone(w.0));
            for w in win::all() {
                if there.contains(&w) || !win::is_program(w) || theirs.contains(&w) || ours.iter().any(|o| o.0 == w) {
                    continue;
                }
                if self.user.is_in(w) {
                    theirs.push(w); // the user has opened something meanwhile
                } else {
                    to_back(w);
                    ours.push((w, Instant::now()));
                }
            }
            // A program that isn't let to the front makes its taskbar button blink instead.
            ours.iter().for_each(|w| taskbar::stop_blinking(w.0));
            // Some windows are blank at first, without a title.
            let mut all: Vec<HWND> = ours.iter().map(|w| w.0).filter(win::is_app).collect();
            if !all.is_empty() && ours.last().is_some_and(|w| w.1.elapsed() > Duration::from_millis(800)) {
                let alone = |w: &HWND| !all.iter().any(|top| win::belongs_to(*w, *top));
                let expected = |w: &HWND| win::fits(*w, words) || win::app_of(*w).to_lowercase() == program;
                let main = all.iter().rposition(|w| alone(w) && expected(w)).or(all.iter().rposition(alone)).unwrap_or(0);
                return Ok((all.remove(main), all));
            }
            // Some programs show a file in a window they have open already.
            if let Some(w) = before.iter().find(|w| is_file && ours.is_empty() && !fitted.contains(w) && win::fits(**w, words)) {
                return Ok((*w, vec![]));
            }
            // Explorer has one window for a folder. If it's open already, no other one comes.
            if is_folder && ours.is_empty() && begin.elapsed() > Duration::from_millis(2500) {
                let shows_it = |w: &&HWND| {
                    let title = win::title_of(**w).to_lowercase();
                    win::app_of(**w) == "explorer" && title.strip_prefix(words).is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
                };
                if let Some(w) = before.iter().find(shows_it) {
                    return Err(format!("This folder is open already: {}. Use the window's number.", win::describe(*w)));
                }
            }
            sleep(Duration::from_millis(5));
        }
        Err(format!("No new window within 12 s. Either it's still loading, or it opened in a window that was there already. Open now:\n{}", win::list()))
    }

    fn uia(&mut self) -> Result<&Uia, String> {
        if self.uia.is_none() {
            self.uia = Some(Uia::new().map_err(|e| e.message())?);
        }
        Ok(self.uia.as_ref().unwrap())
    }

    fn controls(&mut self, i: usize) -> Result<Vec<Control>, String> {
        self.uia()?;
        let (uia, w) = (self.uia.as_ref().unwrap(), &mut self.works[i]);
        let mut all = uia.controls(w.h);
        // Browsers only start describing their pages once somebody asks, and need a moment for it.
        let page = all.iter().find(|c| c.kind == "document");
        let described = page.is_some_and(|d| all.iter().filter(|c| !c.name.is_empty() && c.kind != "document" && d.holds(c.middle())).count() > 3);
        if !w.described && !described && w.is_browser() {
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(1500) {
                wait(150);
                let more = uia.controls(w.h);
                let done = more.len() == all.len() && start.elapsed() > Duration::from_millis(600);
                all = more;
                if done {
                    break;
                }
            }
        }
        w.described = true;
        Ok(all)
    }

    /// Finds a control by name, or the one at a position. When it can't be found, the text says why.
    fn control(&mut self, i: usize, what: &Value, field: bool) -> Result<Control, String> {
        if let Some(name) = what.as_str() {
            return self.called(i, name, field);
        }
        let mut all = self.controls(i)?;
        let [x, y] = numbers(what).ok_or("Give a name or a position like [120, 80].")?;
        let p = self.works[i].point(x, y)?;
        let there = if field { all.iter().filter(|c| c.holds(p) && uia::is_field(c.kind)).min_by_key(|c| (c.layer, c.area())) } else { uia::at(&all, p) };
        let there = there.ok_or(format!("There's nothing to {} at {x},{y}.", if field { "write in" } else { "press" }))? as *const Control;
        let at = all.iter().position(|c| std::ptr::eq(c, there)).unwrap();
        Ok(all.swap_remove(at))
    }

    /// Finds a control by name. Something that isn't there yet gets a second to show up, not counting the time in which
    /// a page is loading. If it's out of view, further up or down the page, it's scrolled into view.
    fn called(&mut self, i: usize, name: &str, field: bool) -> Result<Control, String> {
        let (start, h, mut loading) = (Instant::now(), self.works[i].h, Loading::No);
        let (mut free, ms) = (start, Duration::from_millis);
        // At first only what fits without doubt counts, also out of view. So "Lesson 3" further up the menu comes before
        // the heading with that name, and before a "Lesson 39" that's on show.
        let mut round = 0;
        loop {
            let all = self.controls(i)?;
            match uia::pick(all, name, field, round == 0) {
                Ok(c) => return Ok(c),
                Err(many) if !many.is_empty() => {
                    self.fitting = many.iter().take(8).map(|c| (format!("{} \"{}\"", c.kind, short(&c.name, 40)), c.middle())).collect();
                    return Err(format!("{} things fit \"{name}\". Use a position.", many.len()));
                }
                Err(_) => {}
            }
            loading = self.works[i].loading(loading);
            // What Claude has just done may still bring it up.
            let early = self.works[i].acted.is_some_and(|t| t.elapsed() < ms(400));
            if loading != Loading::Old && !early && round < 2 {
                round += 1;
                match uia::pick(self.uia()?.out_of_view(h, name), name, field, round == 1) {
                    Ok(c) if c.show() => round = 2,
                    Err(many) if !many.is_empty() => {
                        return Err(format!("{} things fit \"{name}\", all of them out of view. Scroll to the right one first.", many.len()));
                    }
                    _ => {}
                }
                continue;
            }
            let late = if self.works[i].busy() {
                free = Instant::now();
                start.elapsed() > ms(if loading == Loading::No { 3000 } else { 8000 })
            } else {
                free.elapsed() > ms(1000)
            };
            if late || STOP.load(Ordering::Relaxed) {
                return Err(format!("Nothing here is called \"{name}\".{}", self.works[i].sleeps()));
            }
            wait(100);
        }
    }

    /// Finds something by name, and a spot on it where a click gets to it. It's scrolled to first if it's out of view, or
    /// behind a bar that doesn't move.
    fn aim(&mut self, i: usize, name: &str, field: bool) -> Result<(Control, POINT), String> {
        let h = self.works[i].h;
        for first in [true, false] {
            let c = self.called(i, name, field)?;
            if c.frame {
                let p = c.middle();
                return Ok((c, p));
            }
            let Some(r) = self.uia()?.in_view(h, &c) else {
                if first && c.show() {
                    continue;
                }
                let p = c.middle();
                let (own, menus) = (visible_rect(h), win::popups(h).into_iter().map(visible_rect));
                if !std::iter::once(own).chain(menus).any(|w| win::holds(&w, p)) {
                    return Err(format!("\"{}\" is out of view and couldn't be scrolled to.", short(&c.name, 60)));
                }
                return Ok((c, p));
            };
            // Of many checkboxes only a picture in front of them can be seen, and that takes the click.
            let sure = c.popup || matches!(c.kind, "checkbox" | "radio");
            match if sure { None } else { page::free_spot(h, c.rect, r) } {
                None => return Ok((c, uia::middle(&r))),
                Some(Ok(p)) => return Ok((c, p)),
                Some(Err(front)) => {
                    let further = c.middle().y - uia::middle(&visible_rect(h)).y;
                    if !first || page::scroll(h, uia::middle(&r), POINT { x: 0, y: further }) != Some(true) {
                        self.fitting = vec![(format!("\"{}\"", short(&c.name, 40)), uia::middle(&r))];
                        let front = if front.trim().is_empty() { "something".into() } else { format!("\"{}\"", short(&front, 60)) };
                        return Err(format!("There's {front} in front of it, which would get the click."));
                    }
                }
            }
        }
        unreachable!("the second time always ends it")
    }

    fn click(&mut self, i: usize, what: &Value, button: &str, times: u32, hold: &[u16]) -> Result<(), String> {
        let h = self.works[i].h;
        let (named, p) = match (what.as_str(), numbers(what)) {
            (Some(name), _) => self.aim(i, name, false).map(|(c, p)| (Some(c), p))?,
            (_, Some([x, y])) => (None, self.works[i].point(x, y)?),
            _ => return Err("Click needs a name or a position like [120, 80].".into()),
        };
        self.works[i].page = self.works[i].ask(); // another one may have come while the name was being looked for
        self.works[i].mark(p);
        let there = input::deepest(h, p);
        if win::blocked(win::root(there)) {
            return Err("That part of the window is blocked until its open dialog is closed.".into());
        }
        let (firefox_menu, shared) = (input::is_firefox_menu(there), input::user_shares_focus(h));
        if firefox_menu || uia::ignores_the_mouse(there) || shared && !input::is_firefox(h) {
            let c = match named {
                Some(c) => c,
                None => self.control(i, what, false)?,
            };
            if firefox_menu && c.enabled && matches!(c.kind, "menu item" | "item") {
                return input::release(h, p);
            }
            pointer::arrive();
            pointer::press();
            return Uia::press(&c, button, times);
        }
        if shared && !hold.is_empty() {
            return Err("The user is in another window of the same program, so no key can be held here now. To open a link in a new tab, click it with the middle button.".into());
        }
        if shared { input::wait_for_the_mouse(h)? } else { input::focus_quietly(h)? }
        input::click(h, p, button, times, hold)
    }

    /// For when the user is in another window of the same browser and has the keyboard: what some shortcuts do can be
    /// done without it. False if this isn't one of them.
    fn without_keyboard(&mut self, i: usize, combo: &str, times: i32) -> Result<bool, String> {
        let (h, r) = (self.works[i].h, visible_rect(self.works[i].h));
        let page = ((r.bottom - r.top) / 125).max(1);
        let scroll = match combo {
            "pagedown" => page * times,
            "pageup" => -page * times,
            "end" | "ctrl+end" => 1000,
            "home" | "ctrl+home" => -1000,
            _ => 0,
        };
        if scroll != 0 {
            self.scroll(i, uia::middle(&r), scroll, false)?;
            return Ok(true);
        }
        let button = match combo {
            "f5" | "ctrl+r" => "reload-button",
            "alt+left" => "back-button",
            "alt+right" => "forward-button",
            _ => "",
        };
        let tabs: Vec<Control> = if combo.starts_with("ctrl+") { self.controls(i)?.into_iter().filter(|c| c.kind == "tab" && c.rect.top < r.top + 60).collect() } else { vec![] };
        let (n, now) = (tabs.len() as i32, tabs.iter().position(|c| c.state == "selected").unwrap_or(0) as i32);
        let tab = match combo {
            "ctrl+w" | "ctrl+f4" => now,
            "ctrl+tab" | "ctrl+pagedown" => (now + times).rem_euclid(n.max(1)),
            "ctrl+shift+tab" | "ctrl+pageup" => (now - times).rem_euclid(n.max(1)),
            "ctrl+9" => n - 1,
            _ => combo.strip_prefix("ctrl+").and_then(|k| k.parse().ok()).map_or(-1, |k: i32| k - 1),
        };
        let c = if button.is_empty() { tabs.into_iter().nth(tab.max(0) as usize).filter(|_| tab >= 0) } else { self.uia()?.with_id(h, button) };
        let Some(c) = c.filter(|_| input::is_firefox(h)) else { return Ok(false) };
        if !c.enabled {
            return Err(format!("\"{}\" is greyed out.", short(&c.name, 60)));
        }
        self.works[i].mark(c.middle());
        input::wait_for_the_mouse(h)?;
        input::click(h, c.middle(), if matches!(combo, "ctrl+w" | "ctrl+f4") { "middle" } else { "left" }, 1, &[])?;
        Ok(true)
    }

    /// Scrolls what's at a point by so many notches of the wheel. False if there's nothing further to scroll to, and
    /// nothing if that's likely but not certain.
    fn scroll(&mut self, i: usize, p: POINT, notches: i32, sideways: bool) -> Result<Option<bool>, String> {
        let h = self.works[i].h;
        self.works[i].mark(p);
        // Firefox can be told how far to scroll. That's quicker than the wheel, which it only takes while the user's
        // own pointer is over one of its windows. But a map, say, only goes by the wheel.
        let far = notches * uia::NOTCH;
        let told = page::scroll(h, p, if sideways { POINT { x: far, y: 0 } } else { POINT { x: 0, y: far } });
        if told == Some(true) || told == Some(false) && notches.abs() > 100 {
            return Ok(told); // more than 100 means all the way
        }
        if !uia::ignores_the_mouse(input::deepest(h, p)) && (!input::is_firefox(h) || input::wheel_reaches(h, p)) {
            input::wheel(h, p, notches.clamp(-100, 100), sideways)?;
            return Ok(if told.is_some() { None } else { Some(true) });
        }
        Ok(Some(self.uia()?.scroll(h, p, notches, sideways)))
    }

    fn step(&mut self, i: usize, step: usize, s: &Value, run: &mut Run) -> Result<(), String> {
        let (h, user) = (self.works[i].h, self.user.clone());
        let free = || user.free();
        free()?;
        let get = |k: &str| s.get(k).filter(|v| !v.is_null());
        let back = input::come_back(h);
        if ["click", "hover", "drag"].iter().any(|k| get(k).is_some()) && !back? {
            return Err(input::TAKEN.into());
        }
        if ["wait", "wait_for", "look", "read"].iter().all(|k| get(k).is_none()) {
            if get("scroll").is_none() {
                self.works[i].let_it_load();
            }
            user.hold_front();
            self.works[i].page = self.works[i].ask();
            run.due = Some(&AT_THE_END);
        }
        let times = s["times"].as_u64().unwrap_or(1).clamp(1, 100) as u32;
        let still_free = || {
            free()?;
            if input::user_shares_focus(h) { Err("The user went to another window of the same program, and the two share one keyboard focus.".into()) } else { Ok(()) }
        };
        if let Some(what) = get("click") {
            let hold = s["hold"].as_str().map(input::keys).transpose()?.unwrap_or_default();
            self.click(i, what, s["button"].as_str().unwrap_or("left"), times.min(3), &hold)?;
        } else if let Some(what) = get("set") {
            let text = s["text"].as_str().ok_or("Set needs the text as well.")?;
            let (c, p) = match what.as_str() {
                Some(name) => self.aim(i, name, true)?,
                None => self.control(i, what, true).map(|c| { let p = c.middle(); (c, p) })?,
            };
            self.works[i].mark(p);
            if let Err(why) = Uia::write(&c, text) {
                if input::user_shares_focus(h) || uia::ignores_the_mouse(input::deepest(h, p)) {
                    return Err(format!("The field refused the text: {why}."));
                }
                input::focus_quietly(h)?;
                input::click(h, p, "left", 1, &[])?;
                wait(80);
                input::key(h, "ctrl+a")?;
                wait(30);
                input::text(h, text, &still_free)?;
            }
        } else if let Some(text) = get("type") {
            let text = text.as_str().ok_or("Type needs text.")?;
            let menus: Vec<RECT> = win::popups(h).into_iter().map(visible_rect).collect();
            if !menus.is_empty() && self.controls(i)?.iter().any(|c| c.kind == "menu item" && menus.iter().any(|m| win::overlap(m, &c.rect).is_some())) {
                return Err("A menu is open, so the text would pick things in it. Choose something, or press escape first.".into());
            }
            if input::user_shares_focus(h) {
                return Err("The user is in another window of the same program, and its one keyboard focus is theirs. Use set with the field's name instead of type.".into());
            }
            input::focus_quietly(h)?;
            input::text(h, text, &still_free)?;
        } else if let Some(combo) = get("key") {
            let combo = combo.as_str().ok_or("Key needs something like \"enter\" or \"ctrl+l\".")?;
            if input::is_browser(h) && input::user_shares_focus(h) {
                let plain = combo.to_lowercase().replace(' ', "").replace("control", "ctrl").replace("page_", "page");
                if self.without_keyboard(i, &plain, times as i32)? {
                    return Ok(());
                }
                return Err("The user is in another window of the same browser, and its one keyboard focus is theirs. Without it, shortcuts still work for scrolling, reloading, back, forward and changing tabs. Instead of pressing enter, click the button; instead of typing an address, open it.".into());
            }
            input::focus_quietly(h)?;
            for n in 0..times {
                if n > 0 {
                    wait(25);
                }
                still_free()?;
                input::key(h, combo)?;
            }
        } else if let Some(n) = get("scroll") {
            let n = n.as_f64().ok_or("Scroll needs a number: positive is down.")?.round() as i32;
            let n = n.clamp(-100, 100);
            let sideways = s["sideways"].as_bool().unwrap_or(false);
            let p = match get("at") {
                Some(at) => {
                    let [x, y] = numbers(at).ok_or("At needs a position like [120, 80].")?;
                    self.works[i].point(x, y)?
                }
                None => {
                    let r = visible_rect(h);
                    POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 }
                }
            };
            let moved = match self.scroll(i, p, n, sideways)? {
                Some(moved) => moved,
                None => {
                    run.due = None;
                    self.works[i].settle(&mut run.last, &LONG_SHOT)?.change.is_some()
                }
            };
            if !moved {
                run.notes.push(format!("Step {}: there's nothing further to scroll to here.", step + 1));
                run.due = None;
            }
        } else if let Some(d) = get("drag") {
            let [x1, y1, x2, y2] = numbers(d).ok_or("Drag needs [from x, from y, to x, to y].")?;
            let (from, to) = (self.works[i].point(x1, y1)?, self.works[i].point(x2, y2)?);
            self.works[i].mark(to);
            if uia::ignores_the_mouse(input::deepest(h, from)) {
                return Err("This program only takes a drag from the real mouse. If it's a slider, set it to a number instead.".into());
            }
            input::focus_quietly(h)?;
            input::drag(h, from, to)?;
        } else if let Some(at) = get("hover") {
            let p = match at.as_str() {
                Some(name) => self.aim(i, name, false)?.1,
                None => {
                    let [x, y] = numbers(at).ok_or("Hover needs a name or a position like [120, 80].")?;
                    self.works[i].point(x, y)?
                }
            };
            self.works[i].mark(p);
            if uia::ignores_the_mouse(input::deepest(h, p)) {
                return Err("This program only notices the real mouse, so hovering does nothing here.".into());
            }
            if input::is_firefox(h) && input::user_shares_focus(h) {
                input::wait_for_the_mouse(h)?;
            }
            if !input::hover(h, p)? {
                run.notes.push("This window forgets a hover at once, because the user's own pointer isn't there. What came up under yours may be gone again.".into());
            }
        } else if let Some(ms) = get("wait") {
            let ms = ms.as_u64().ok_or("Wait needs milliseconds.")?.min(30_000);
            // Once the window has reacted and then been quiet for a good while, waiting on is of no use.
            self.works[i].settle(&mut run.last, &Pace { react: ms, quiet: (ms / 4).clamp(300, 1000).min(ms), most: ms, load: ms })?;
            run.due = None;
        } else if let Some(what) = get("wait_for") {
            let what = what.as_str().ok_or("Wait_for needs a text, or \"change\".")?;
            let seconds = s["seconds"].as_f64().unwrap_or(10.0).clamp(0.1, 60.0);
            let note = self.wait_for(i, what, seconds, &run.last.grid, &free)?;
            run.notes.push(note);
            run.due = Some(&AFTER_WAITING);
        } else if let Some(what) = get("look") {
            let area = if what.is_array() { Some(numbers(what).ok_or("Look needs true or an area: [left, top, right, bottom].")?) } else { None };
            if run.parts.iter().filter(|p| p.1.is_some()).count() >= MOST_PICTURES {
                return Err(format!("That's more than {MOST_PICTURES} pictures in one call."));
            }
            let seen = self.let_it_rest(i, run)?;
            let before = self.works[i].view;
            let jpeg = self.works[i].picture(&run.last, area)?;
            let names = if s["controls"].as_bool().unwrap_or(false) { self.list_controls(i) } else { Ok(String::new()) };
            let about = self.about(i);
            run.made = std::mem::replace(&mut self.works[i].view, before);
            run.parts.push((format!("{}{seen}: {about}{}", after(step), names?), Some(jpeg)));
        } else if get("read").is_some() {
            let seen = self.let_it_rest(i, run)?;
            let room = MOST_TEXT.saturating_sub(run.parts.iter().filter(|p| p.1.is_none()).map(|p| p.0.chars().count()).sum());
            if room < 200 {
                return Err(format!("That's more than {MOST_TEXT} characters in one call."));
            }
            let text = self.text_of(i, s, room)?;
            run.parts.push((format!("{}{seen}: {text}", after(step)), None));
        } else {
            return Err("This step has nothing to do. Use click, type, set, key, scroll, drag, hover, wait, wait_for, look or read.".into());
        }
        Ok(())
    }

    /// Whether a text is there now: in the window's title, anywhere in its page, or as the name of something in it.
    fn finds(&mut self, i: usize, s: &mut Search) -> Result<bool, String> {
        let h = self.works[i].h;
        s.loading = self.works[i].loading(s.loading);
        if s.loading == Loading::Old {
            return Ok(false); // the page Claude has just left may well have the same text
        }
        let has = |t: &str| uia::plain(t).contains(&s.wanted);
        if has(&win::title_of(h)) {
            return Ok(true);
        }
        // The names take much longer than the page's text, so they aren't asked for every time.
        let thorough = s.tries % 4 == 0;
        s.tries += 1;
        if thorough || s.pages.is_empty() {
            if self.controls(i)?.iter().any(|c| has(&c.name) || c.kind != "link" && has(&c.value)) {
                return Ok(true);
            }
            let uia = self.uia()?;
            s.pages = uia.page(h).into_iter().flat_map(|p| [uia.embedded(&p), vec![p]].into_iter().flatten()).collect();
        }
        let texts: Vec<Option<String>> = s.pages.iter().map(|p| p.text()).collect();
        if texts.iter().any(|t| t.is_none()) {
            s.pages.clear(); // one of them is gone
        }
        Ok(texts.iter().flatten().any(|t| has(t)))
    }

    /// Waits for a text to show up in the window or its title, or for the picture to change.
    fn wait_for(&mut self, i: usize, what: &str, seconds: f64, before: &Grid, free: &dyn Fn() -> Result<(), String>) -> Result<String, String> {
        let (start, mut search) = (Instant::now(), Search::new(what));
        loop {
            if if what == "change" { self.works[i].snap()?.grid.changes(before) > 6 } else { self.finds(i, &mut search)? } {
                return Ok(format!("\"{what}\" after {:.1} s.", start.elapsed().as_secs_f64()));
            }
            if start.elapsed().as_secs_f64() > seconds {
                return Err(format!("No \"{what}\" within {seconds} s."));
            }
            free()?;
            let _ = input::come_back(self.works[i].h);
            wait(50);
        }
    }

    /// The text of the page in a window, from one character on, or the names of everything on show if there's no
    /// page. At most so many characters.
    fn text_of(&mut self, i: usize, a: &Value, room: usize) -> Result<String, String> {
        let (h, from) = (self.works[i].h, a["from"].as_u64().unwrap_or(0) as usize);
        self.works[i].let_it_load();
        if self.works[i].is_browser() && !self.works[i].described {
            self.controls(i)?;
        }
        let uia = self.uia()?;
        let page = uia.page(h);
        let text = page.as_ref().and_then(|p| uia.lines(p, from + room + 1)).filter(|t| !t.is_empty());
        let whole = match text {
            Some(text) => text,
            None => {
                let mut names: Vec<String> = vec![];
                for c in self.controls(i)?.iter().filter(|c| !matches!(c.kind, "group" | "custom" | "scroll bar")) {
                    let name = if c.value.trim().is_empty() || c.kind == "link" { &c.name } else { &c.value };
                    let name = uia::trimmed(name);
                    if !name.is_empty() && names.last() != Some(&name) {
                        names.push(name);
                    }
                }
                names.join("\n")
            }
        };
        let length = whole.chars().count();
        if from > 0 && from >= length {
            return Err(format!("The text is only {length} characters long."));
        }
        if page.is_none() && !self.works[i].sleeps().is_empty() {
            return Err(self.works[i].sleeps().trim().into());
        }
        let mut text = format!("{}\n", name_of(h));
        if let Some(address) = page.as_ref().map(|p| p.value.trim()).filter(|v| v.contains("://") && !v.contains('\n')) {
            text += &format!("{}\n", short(address, 300));
        }
        text += &format!("\n{}", whole.chars().skip(from).take(room).collect::<String>());
        if length > from + room {
            text += &format!("\n\nThere's more: read on with \"from\": {}.", from + room);
        }
        if let Some(page) = page.filter(|_| a["links"].as_bool().unwrap_or(false)) {
            let links: Vec<String> = self.uia()?.links(&page).into_iter().take(150).map(|(name, address)| format!("{name}: {address}")).collect();
            text += &format!("\n\nLinks:\n{}", if links.is_empty() { "none".into() } else { links.join("\n") });
        }
        Ok(text)
    }

    pub fn read(&mut self, a: &Value) -> Result<Reply, String> {
        let i = self.find(a)?;
        self.in_window(i, |desk| {
            let mut look = desk.works[i].snap()?;
            desk.works[i].settle(&mut look, &AFTER_WAITING)?;
            Ok(Reply { text: desk.text_of(i, a, MOST_TEXT)?, parts: vec![], failed: false })
        })
    }

    /// Waits until the window is quiet after the last thing Claude did, if that hasn't been done yet. Says what's
    /// odd about how that went, if anything.
    fn let_it_rest(&mut self, i: usize, run: &mut Run) -> Result<&'static str, String> {
        let Some(pace) = run.due.take() else { return Ok("") };
        let calm = self.works[i].settle(&mut run.last, pace)?;
        Ok(match calm.loading {
            Loading::Old => ", with the next page still loading",
            Loading::No if calm.change.is_none() && std::ptr::eq(pace, &AT_THE_END) => ", at which nothing seemed to happen",
            _ => "",
        })
    }

    /// Gives the window time to react before the next step. Some steps see to that themselves.
    fn between(&mut self, i: usize, this: &Value, next: Option<&Value>, run: &mut Run) -> Result<(), String> {
        let has = |s: &Value, k: &str| s.get(k).is_some_and(|v| !v.is_null());
        let Some(next) = next else { return Ok(()) };
        // The arrow can be on its way there already.
        let place = ["click", "hover", "set", "at", "drag"].iter().find_map(|k| next[*k].as_array().and_then(|p| Some((p.first()?.as_f64()?, p.get(1)?.as_f64()?))));
        if let Some(p) = place.and_then(|(x, y)| self.works[i].point(x, y).ok()) {
            pointer::go(self.works[i].h, p);
        }
        if run.due.is_none() || has(this, "type") || ["look", "read", "wait"].iter().any(|k| has(next, k)) {
            return Ok(());
        }
        if has(next, "wait_for") {
            wait(150);
            return Ok(());
        }
        if self.works[i].settle(&mut run.last, &BETWEEN_STEPS)?.loading == Loading::Old {
            return Err("The next page is still loading, so the other steps would come too early.".into());
        }
        Ok(())
    }

    pub fn act(&mut self, a: &Value) -> Result<Reply, String> {
        let steps = a["steps"].as_array().filter(|s| !s.is_empty()).ok_or("Act needs a list of steps.")?;
        let area = area(a)?;
        let i = self.find(a)?;
        if user::busy_in(self.works[i].h) {
            return Err("The user is working in this window right now, so nothing was done.".into());
        }
        self.in_window(i, |desk| desk.take_steps(i, steps, area))
    }

    fn take_steps(&mut self, i: usize, steps: &[Value], area: Option<[f64; 4]>) -> Result<Reply, String> {
        let (h, start) = (self.works[i].h, Instant::now());
        let last = self.works[i].snap()?;
        let (first, popups) = (last.grid.clone(), last.popups.clone());
        let mut run = Run { last, due: None, parts: vec![], notes: vec![], made: None };
        self.fitting.clear();
        let (mut done, mut failed) = (0, false);
        for (n, s) in steps.iter().enumerate() {
            let mut result = self.step(i, n, s, &mut run);
            // The user's pointer may just have closed the menu that this is about. Nothing has been pressed then.
            let pointed = ["click", "hover"].iter().any(|k| s.get(k).is_some_and(|v| !v.is_null()));
            for more in (0..4).rev() {
                if !pointed || result.is_ok() || !input::is_lost(h) {
                    break;
                }
                result = if more > 0 { self.step(i, n, s, &mut run) } else { Err(input::TAKEN.into()) };
            }
            taskbar::stop_blinking(h);
            if run.due.is_some_and(|p| std::ptr::eq(p, &AT_THE_END)) {
                self.works[i].acted = Some(Instant::now());
            }
            if let Err(why) = result {
                run.notes.push(format!("Step {} of {} didn't work: {why}", n + 1, steps.len()));
                failed = true;
                break;
            }
            done += 1;
            if let Err(why) = self.between(i, s, steps.get(n + 1), &mut run) {
                run.notes.extend((!win::gone(h)).then_some(why));
                failed = !win::gone(h);
                break;
            }
        }
        let took = start.elapsed().as_millis();
        let what = match (done, steps.len()) {
            (1, 1) => "the step".into(),
            (a, b) if a == b => format!("all {a} steps"),
            (a, b) => format!("{a} of {b} steps"),
        };
        let mut text = if failed && done == 0 { String::new() } else { format!("Did {what} ({took} ms). ") };
        let _ = input::come_back(h);
        // What Claude has looked at or read in the last step doesn't need another picture.
        let seen = !failed && steps.last().is_some_and(|s| ["look", "read"].iter().any(|k| s.get(k).is_some_and(|v| !v.is_null())));
        let calm = match run.due.take() {
            Some(pace) => self.works[i].settle(&mut run.last, pace).map(Some),
            None if win::gone(h) => Err("The window was closed.".into()),
            None => Ok(None),
        };
        taskbar::stop_blinking(h);
        match calm {
            Err(why) => text += &why,
            Ok(_) if seen => self.works[i].view = run.made.or(self.works[i].view),
            Ok(calm) => {
                text += &match calm {
                    Some(c) if c.loading != Loading::No => "The page is still loading. ".into(),
                    _ if run.last.grid.changes(&first) == 0 && run.last.popups == popups => "Nothing in the window looks different. ".to_string(),
                    Some(Calm { change: Some(ms), quiet: true, .. }) => format!("Quiet again after {ms} ms. "),
                    Some(Calm { quiet: false, .. }) => "It's still changing. ".into(),
                    _ => String::new(),
                };
                let jpeg = self.works[i].picture(&run.last, area)?;
                run.parts.push((self.about(i), Some(jpeg)));
            }
        }
        if !self.fitting.is_empty() && self.works[i].view.is_some() {
            let places: Vec<String> = self.fitting.drain(..).map(|(what, p)| { let (x, y) = self.works[i].in_picture(p); format!("{what} at {x},{y}") }).collect();
            run.notes.push(format!("In the picture: {}.", places.join("; ")));
        }
        let before = self.user.windows_before();
        let new: Vec<String> = win::apps().iter().filter(|w| !before.contains(w) && !win::popups(h).contains(w)).map(|w| win::describe(*w)).collect();
        if !new.is_empty() {
            run.notes.push(format!("New window:\n{}", new.join("\n")));
        }
        let text = [text.trim().to_string(), run.notes.join("\n")].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n");
        self.works[i].used = Instant::now();
        Ok(Reply { text, parts: run.parts, failed })
    }

    /// One line about the picture that was just made.
    fn about(&self, i: usize) -> String {
        let w = &self.works[i];
        let v = w.view.unwrap();
        let state = if win::root(unsafe { GetForegroundWindow() }) == w.h {
            ", the user is in it"
        } else if w.is_browser() && win::asleep(w.h) {
            ", completely covered: it has stopped drawing, so this picture may be old"
        } else {
            ""
        };
        let scale = if v.scale < 0.95 { format!(", shrunk to {:.0}%", v.scale * 100.0) } else { String::new() };
        format!("{}{state}, {}x{}{scale}", name_of(w.h), v.size.0, v.size.1)
    }

    pub fn look(&mut self, a: &Value) -> Result<Reply, String> {
        if let Some(rest) = a["window"].as_str().and_then(|s| s.trim().to_lowercase().strip_prefix("screen").map(|s| s.trim().to_string())) {
            return self.look_at_screen(rest.parse().unwrap_or(1));
        }
        let area = area(a)?;
        let i = self.find(a)?;
        self.in_window(i, |desk| desk.show(i, area, a["controls"].as_bool().unwrap_or(false)))
    }

    fn show(&mut self, i: usize, area: Option<[f64; 4]>, controls: bool) -> Result<Reply, String> {
        let missed = (self.works[i].past.changes, self.works[i].past.first.map(|t| t.elapsed().as_secs_f64()));
        let look = self.works[i].snap()?;
        let jpeg = self.works[i].picture(&look, area)?;
        let mut text = String::new();
        if let (n @ 1.., Some(ago)) = missed {
            text = format!("Since the last picture the window changed {}, starting {ago:.1} s ago.", if n == 1 { "once".into() } else { format!("{n} times") });
        }
        if controls {
            text += &self.list_controls(i)?;
        }
        Ok(Reply { text, parts: vec![(self.about(i), Some(jpeg))], failed: false })
    }

    /// Everything that can be pressed or read, with its position in the last picture.
    fn list_controls(&mut self, i: usize) -> Result<String, String> {
        let all = self.controls(i)?;
        let (w, v) = (&self.works[i], self.works[i].view.unwrap());
        let mut lines: Vec<(i32, i32, String)> = vec![];
        for c in all.iter().filter(|c| c.area() > 0 && !(short(&c.name, 9).is_empty() && short(&c.value, 9).is_empty())) {
            let (x, y) = w.in_picture(c.middle());
            if x < 0 || y < 0 || x > v.size.0 || y > v.size.1 || matches!(c.kind, "" | "group" | "custom" | "scroll bar") {
                continue;
            }
            if c.layer > 0 && all.iter().any(|d| d.layer < c.layer && d.holds(c.middle())) {
                continue; // a menu or a dialog is in front of it
            }
            // The columns of a file list go with their file.
            let in_row = |row: &Control, f: &Control| row.kind == "item" && f.kind == "field" && row.layer == f.layer && row.holds(f.middle());
            if c.kind == "field" && all.iter().any(|row| in_row(row, c)) {
                continue;
            }
            let fields = all.iter().filter(|f| c.kind == "item" && in_row(c, f) && !f.value.trim().is_empty() && f.value != c.name);
            let columns: Vec<String> = fields.map(|f| short(&f.value, 60)).collect();
            let line = if columns.is_empty() { c.describe(70) } else { format!("{} \"{}\" = \"{}\"{}", c.kind, short(&c.name, 70), columns.join(" | "), c.states()) };
            // Some menus are described twice, and a label inside its own button says nothing new.
            let label = |l: &(i32, i32, String)| c.passive() && l.2.ends_with(&format!("\"{}\"", short(&c.name, 70))) && (l.0 - y).abs() < 12 && (l.1 - x).abs() < 60;
            if !lines.iter().any(|l| (l.0, l.1) == (y, x) && l.2 == line || label(l)) {
                lines.push((y, x, line));
            }
        }
        lines.sort_by_key(|l| (l.0 / 12, l.1));
        let more = lines.len().saturating_sub(150);
        let mut text: Vec<String> = lines.into_iter().take(150).map(|(y, x, l)| format!("{x},{y} {l}")).collect();
        if more > 0 {
            text.push(format!("and {more} more; use area to see a part"));
        }
        Ok(format!("\nControls:\n{}", if text.is_empty() { "none that say their name".into() } else { text.join("\n") }))
    }

    fn look_at_screen(&mut self, n: usize) -> Result<Reply, String> {
        let all = win::monitors();
        let m = all.get(n.max(1) - 1).ok_or(format!("There are {} screens.", all.len()))?.rcMonitor;
        let frame = capture::screen(m).ok_or("Windows gave no picture of the screen.")?;
        let scale = (LONG_SIDE / frame.w.max(frame.h) as f64).min((PIXELS / (frame.w as f64 * frame.h as f64)).sqrt()).min(1.0);
        let small = frame.resize((frame.w as f64 * scale) as i32, (frame.h as f64 * scale) as i32);
        let here: Vec<String> = win::apps().into_iter().filter(|h| !win::minimized(*h) && win::overlap(&visible_rect(*h), &m).is_some()).map(win::describe).collect();
        let about = format!("Screen {n} of {}, only to look at: to do something, use one of its windows", all.len());
        Ok(Reply { text: format!("Windows on it, front to back:\n{}", here.join("\n")), parts: vec![(about, Some(small.jpeg().map_err(|e| e.message())?))], failed: false })
    }

    /// Several pictures over time: what happened since the last one, and what happens from now on.
    pub fn watch(&mut self, a: &Value) -> Result<Reply, String> {
        let i = self.find(a)?;
        self.in_window(i, |desk| desk.film(i, a))
    }

    fn film(&mut self, i: usize, a: &Value) -> Result<Reply, String> {
        let seconds = a["seconds"].as_f64().unwrap_or(3.0).clamp(0.0, 60.0);
        let most = a["pictures"].as_u64().unwrap_or(5).clamp(1, 10) as usize;
        let until = a["until"].as_str().unwrap_or("").to_lowercase();
        if self.works[i].shown.is_none() {
            let look = self.works[i].snap()?;
            self.works[i].shown = Some(look.grid);
        }
        let (start, before) = (Instant::now(), self.works[i].past.changes);
        let (mut met, mut last, mut search) = (String::new(), (before, Instant::now()), Search::new(&until));
        while start.elapsed().as_secs_f64() < seconds && !STOP.load(Ordering::Relaxed) {
            self.works[i].record();
            let changes = self.works[i].past.changes;
            if changes != last.0 {
                last = (changes, Instant::now());
            }
            let ok = match until.as_str() {
                "" => false,
                "change" => changes > before,
                "quiet" => last.1.elapsed() > Duration::from_millis(1000),
                _ => self.finds(i, &mut search)?,
            };
            if ok {
                met = format!(" It ended with \"{until}\".");
                break;
            }
            wait(60);
        }
        let past = std::mem::take(&mut self.works[i].past);
        let look = self.works[i].snap()?;
        let jpeg = self.works[i].picture(&look, None)?;
        let n = past.changes;
        // The last picture is the present one.
        let mut parts: Parts = past.some(most - 1).into_iter().map(|m| (format!("{:.1} s ago", m.at.elapsed().as_secs_f64()), Some(m.jpeg))).collect();
        parts.push((format!("Now: {}", self.about(i)), Some(jpeg)));
        self.works[i].used = Instant::now();
        let changed = match n { 0 => "nothing changed".into(), 1 => "the window changed once".into(), _ => format!("the window changed {n} times") };
        let text = format!("Watched for {:.1} s; {changed}.{met} Positions refer to the last picture.", start.elapsed().as_secs_f64());
        Ok(Reply { text, parts, failed: false })
    }
}

/// A window's program, title and number.
fn name_of(h: HWND) -> String {
    format!("{} \"{}\" ({})", win::app_of(h), short(&win::title_of(h), 120), win::id(h))
}

/// Says when a picture or a text is from.
fn after(n: usize) -> String {
    if n == 0 { "At the start".into() } else { format!("After step {n}") }
}

fn area(a: &Value) -> Result<Option<[f64; 4]>, String> {
    match a.get("area").filter(|v| !v.is_null()) {
        None => Ok(None),
        Some(v) => numbers(v).map(Some).ok_or("Area needs [left, top, right, bottom].".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_from_a_long_watch_are_spread_evenly() {
        let (start, ms) = (Instant::now(), Duration::from_millis);
        for (changes, every) in [(5, 300), (30, 100), (300, 66), (2000, 90)] {
            let mut past = Past::default();
            for n in 0..changes {
                let now = start + ms(n * every);
                if past.wants(now) {
                    past.add(now, vec![]);
                }
            }
            assert_eq!((past.changes as u64, past.first), (changes, Some(start)));
            let shown: Vec<Duration> = past.some(4).iter().map(|m| m.at - start).collect();
            assert_eq!(shown.len(), 4);
            let whole = ms(changes * every);
            for (k, t) in shown.iter().enumerate() {
                let ideal = whole * (k as u32 + 1) / 4;
                assert!(ideal.abs_diff(*t) < whole / 5 + ms(every), "{changes} changes: {shown:?}");
            }
        }
        assert!(Past::default().some(4).is_empty());
    }
}
