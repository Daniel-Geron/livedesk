//! What only Firefox can be asked, in the way of older screen readers: which page it shows, whether that's still
//! loading, what is at a point of it, and to scroll it. All of that also works behind other windows.
use crate::{input, win};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::OnceLock;
use std::time::Duration;
use windows::core::{IUnknown, Interface, Result as Win, GUID, HRESULT};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::{IDispatch, IServiceProvider};
use windows::Win32::System::Variant::*;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::OBJID_CLIENT;

#[derive(Clone, Default, PartialEq, Debug)]
pub struct Page {
    pub address: String,
    pub loading: bool,
}

/// Asks Firefox something on a thread of its own. A browser that hangs would hang whoever asks it, and that
/// shouldn't be livedesk. No answer if it takes longer than so many ms.
fn ask_aside<T: Send + 'static>(h: HWND, most: u64, question: impl FnOnce(HWND) -> Win<T> + Send + 'static) -> Option<T> {
    type Job = Box<dyn FnOnce() + Send>;
    static JOBS: OnceLock<Sender<Job>> = OnceLock::new();
    static OPEN: AtomicU32 = AtomicU32::new(0);
    if !input::is_firefox(h) || OPEN.load(Ordering::Acquire) > 0 {
        return None; // it isn't Firefox, or it still owes an answer
    }
    let jobs = JOBS.get_or_init(|| {
        let (send, jobs) = channel::<Job>();
        std::thread::spawn(move || {
            let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
            jobs.into_iter().for_each(|job| job());
        });
        send
    });
    let ((tell, answer), h) = (channel(), win::id(h));
    OPEN.fetch_add(1, Ordering::AcqRel);
    let job = move || {
        let answer = question(HWND(h as *mut _)).ok();
        OPEN.fetch_sub(1, Ordering::AcqRel);
        let _ = tell.send(answer);
    };
    jobs.send(Box::new(job)).ok()?;
    answer.recv_timeout(Duration::from_millis(most)).ok()?
}

/// The page in a window. Nothing if there is none, which can happen for a moment between two pages.
pub fn ask(h: HWND) -> Option<Page> {
    ask_aside(h, 250, |h| unsafe {
        const EMBEDS: i32 = 0x1009; // from the window to the page of the tab that's on show
        const BUSY: i32 = 0x800;
        let page = thing(window(h)?.accNavigate(EMBEDS, &number(0))?)?;
        Ok(Page { address: page.get_accValue(&number(0)).unwrap_or_default().to_string(), loading: state(&page) & BUSY != 0 })
    })
}

/// A spot where a click would get to something, given where it is and which part of it is in view. If there's something
/// else in front of it everywhere, that one's name.
pub fn free_spot(h: HWND, whole: RECT, seen: RECT) -> Option<Result<POINT, String>> {
    ask_aside(h, 400, move |h| unsafe {
        let window = window(h)?;
        let near = |a: i32, b: i32| (a - b).abs() <= 2;
        let is_it = |r: RECT| near(r.left, whole.left) && near(r.top, whole.top) && near(r.right, whole.right) && near(r.bottom, whole.bottom);
        let (mut others, mut name) = (vec![], None::<String>);
        for (y, x) in [50, 20, 80].into_iter().flat_map(|y| [50, 25, 75, 8, 92].map(|x| (y, x))) {
            let p = POINT { x: seen.left + (seen.right - seen.left) * x / 100, y: seen.top + (seen.bottom - seen.top) * y / 100 };
            let Ok(there) = window.accHitTest(p.x, p.y).and_then(thing) else { continue };
            let r = place(&there, 0);
            if others.contains(&r) {
                continue;
            }
            others.push(r);
            // A click gets to it if it's what is at this spot, or around that.
            let mut called = String::new();
            for t in outwards(there) {
                if is_it(place(&t, 0)) {
                    return Ok(Ok(p));
                }
                if role(&t) == DOCUMENT {
                    break;
                }
                if called.is_empty() {
                    called = t.get_accName(&number(0)).unwrap_or_default().to_string();
                }
            }
            name = name.filter(|n| !n.is_empty()).or(Some(called));
        }
        name.map(Err).ok_or(E_FAIL.into())
    })
}

/// Scrolls what's at a point on the screen by so many pixels, or what's around that once it has reached its end,
/// the way the wheel does. False if nothing moved.
pub fn scroll(h: HWND, p: POINT, by: POINT) -> Option<bool> {
    ask_aside(h, 2000, move |h| unsafe {
        const FOCUSABLE: i32 = 0x10_0000; // which Firefox says of everything that scrolls
        let height = |r: RECT| r.bottom - r.top;
        // A page that has only just opened says at first that there's nothing anywhere.
        let mut found = window(h)?.accHitTest(p.x, p.y)?;
        for _ in 0..20 {
            if found.Anonymous.Anonymous.vt != VT_EMPTY {
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
            found = window(h)?.accHitTest(p.x, p.y)?;
        }
        let all: Vec<IAccessible> = outwards(thing(found)?).collect();
        let Some(page) = all.iter().rposition(|t| role(t) == DOCUMENT) else { return Ok(false) };
        for (n, around) in all[..=page].iter().enumerate() {
            // Links, buttons, fields and the like are focusable, too.
            if state(around) & FOCUSABLE == 0 || matches!(role(around), 30 | 34 | 37 | 41 | 43..=47) {
                continue;
            }
            // Its tallest part goes along when it scrolls. A smaller one might be fixed to its place.
            let parts = around.accChildCount().unwrap_or(0);
            let tallest = (1..=parts.min(10)).chain((parts > 10).then_some(parts)).max_by_key(|k| height(place(around, *k)));
            let tallest = tallest.and_then(|k| around.get_accChild(&number(k)).ok()?.cast::<IAccessible>().ok());
            let Some(part) = all[..n].last().cloned().into_iter().chain(tallest).max_by_key(|t| height(place(t, 0))) else { continue };
            let (outside, before) = (place(around, 0), place(&part, 0));
            put(&part, before.left - by.x, before.top - by.y)?;
            for _ in 0..25 {
                std::thread::sleep(Duration::from_millis(4));
                let now = place(&part, 0);
                if now == before {
                    continue;
                }
                // What this one had no room for went on to the ones around it. The wheel wouldn't do that.
                let moved = place(around, 0);
                if (moved.left, moved.top) != (outside.left, outside.top) && (now.left - moved.left, now.top - moved.top) != (before.left - outside.left, before.top - outside.top) {
                    put(around, outside.left, outside.top)?;
                }
                return Ok(true);
            }
        }
        Ok(false)
    })
}

/// Scrolls so that this has its corner at a point on the screen, or as close to it as it goes.
unsafe fn put(t: &IAccessible, x: i32, y: i32) -> Win<()> {
    // IAccessible2 is what screen readers use with Firefox. Windows knows how to pass its calls on, but there's no
    // description of it to build on. scrollToPoint is number 33 in its list, and 0 stands for a point on the screen.
    const IACCESSIBLE2: GUID = GUID::from_u128(0xE89F726E_C4F4_4C19_BB19_B647D7FA8478);
    let (provider, mut found) = (t.cast::<IServiceProvider>()?, std::ptr::null_mut());
    (provider.vtable().QueryService)(provider.as_raw(), &IAccessible::IID, &IACCESSIBLE2, &mut found).ok()?;
    if found.is_null() {
        return Err(E_NOINTERFACE.into());
    }
    let two = IUnknown::from_raw(found);
    let calls = *(two.as_raw() as *const *const unsafe extern "system" fn(*mut std::ffi::c_void, i32, i32, i32) -> HRESULT);
    (*calls.add(33))(two.as_raw(), 0, x, y).ok()
}

/// Where something is on the screen, or a part of it by its number.
unsafe fn place(t: &IAccessible, part: i32) -> RECT {
    let (mut x, mut y, mut w, mut h) = (0, 0, 0, 0);
    let _ = t.accLocation(&mut x, &mut y, &mut w, &mut h, &number(part));
    RECT { left: x, top: y, right: x + w, bottom: y + h }
}

/// Something and everything around it, from the inside out.
fn outwards(t: IAccessible) -> impl Iterator<Item = IAccessible> {
    std::iter::successors(Some(t), |t| unsafe { t.accParent() }.ok()?.cast().ok()).take(100)
}

/// The kind of thing that a page is.
const DOCUMENT: i32 = 15;

unsafe fn role(t: &IAccessible) -> i32 {
    t.get_accRole(&number(0)).map_or(0, |v| value(&v))
}

unsafe fn state(t: &IAccessible) -> i32 {
    t.get_accState(&number(0)).map_or(0, |v| value(&v))
}

fn value(v: &VARIANT) -> i32 {
    let v = unsafe { &v.Anonymous.Anonymous };
    if v.vt == VT_I4 { unsafe { v.Anonymous.lVal } } else { 0 }
}

fn number(v: i32) -> VARIANT {
    let mut x = VARIANT::default();
    unsafe {
        (*x.Anonymous.Anonymous).vt = VT_I4;
        (*x.Anonymous.Anonymous).Anonymous.lVal = v;
    }
    x
}

/// This goes the old way, since the newer one has to walk through the whole window to find the page.
fn window(h: HWND) -> Win<IAccessible> {
    let mut window = std::ptr::null_mut();
    unsafe {
        AccessibleObjectFromWindow(h, OBJID_CLIENT.0 as u32, &IAccessible::IID, &mut window)?;
        Ok(IAccessible::from_raw(window))
    }
}

fn thing(found: VARIANT) -> Win<IAccessible> {
    let thing: Option<IDispatch> = unsafe {
        let found = &found.Anonymous.Anonymous;
        if found.vt == VT_DISPATCH { (*found.Anonymous.pdispVal).clone() } else { None }
    };
    thing.ok_or(E_FAIL)?.cast()
}
