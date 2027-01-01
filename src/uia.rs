//! Buttons, fields and text by name, the way screen readers see them. Also the way to press things in
//! newer Windows programs, which ignore mouse messages in the background.
use crate::win::*;
use std::thread::sleep;
use std::time::Duration;
use windows::core::{Interface, Result as Win, BSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Variant::*;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::{HTCLOSE, HTMAXBUTTON, HTMINBUTTON};

pub struct Control {
    element: IUIAutomationElement,
    pub kind: &'static str,
    pub name: String,
    pub value: String,
    pub state: &'static str,
    pub rect: RECT,
    pub enabled: bool,
    /// Whether nothing happens at a click: it only shows something, and it's not in anything that reacts.
    pub idle: bool,
    /// Which window it's in, counted from the front: open menus and dialogs come before the window itself.
    pub layer: usize,
    /// Whether that's one of the menus and dialogs.
    pub popup: bool,
    /// Whether it's a button of the window's title bar that Windows tells of, not the program.
    pub frame: bool,
}

pub struct Uia {
    api: IUIAutomation,
    wanted: IUIAutomationCacheRequest,
    /// What to ask about the things around something.
    around: IUIAutomationCacheRequest,
    shown: IUIAutomationCondition,
    hidden: IUIAutomationCondition,
    scrolling: IUIAutomationCondition,
    /// Things on show that can give their whole text. Then pages, links and pictures, on show or not.
    readable: IUIAutomationCondition,
    pages: IUIAutomationCondition,
    links: IUIAutomationCondition,
    pictures: IUIAutomationCondition,
}

const KINDS: [(UIA_CONTROLTYPE_ID, &str); 22] = [
    (UIA_ButtonControlTypeId, "button"),
    (UIA_SplitButtonControlTypeId, "button"),
    (UIA_EditControlTypeId, "field"),
    (UIA_DocumentControlTypeId, "document"),
    (UIA_CheckBoxControlTypeId, "checkbox"),
    (UIA_RadioButtonControlTypeId, "radio"),
    (UIA_ComboBoxControlTypeId, "drop-down"),
    (UIA_HyperlinkControlTypeId, "link"),
    (UIA_MenuItemControlTypeId, "menu item"),
    (UIA_TabItemControlTypeId, "tab"),
    (UIA_ListItemControlTypeId, "item"),
    (UIA_TreeItemControlTypeId, "tree item"),
    (UIA_DataItemControlTypeId, "row"),
    (UIA_HeaderItemControlTypeId, "column"),
    (UIA_SliderControlTypeId, "slider"),
    (UIA_SpinnerControlTypeId, "number"),
    (UIA_TextControlTypeId, "text"),
    (UIA_ImageControlTypeId, "image"),
    (UIA_GroupControlTypeId, "group"),
    (UIA_CustomControlTypeId, "custom"),
    (UIA_ProgressBarControlTypeId, "progress"),
    (UIA_ScrollBarControlTypeId, "scroll bar"),
];

/// Things that hold a text or a number that can be replaced.
pub fn is_field(kind: &str) -> bool {
    matches!(kind, "field" | "document" | "drop-down" | "number" | "slider")
}

/// Things that only show something, as opposed to things that do something.
fn is_passive(kind: &str) -> bool {
    matches!(kind, "text" | "image" | "group" | "custom" | "progress" | "scroll bar" | "document" | "")
}

fn text(s: &str) -> VARIANT {
    let mut x = VARIANT::default();
    unsafe {
        (*x.Anonymous.Anonymous).vt = VT_BSTR;
        (*x.Anonymous.Anonymous).Anonymous.bstrVal = std::mem::ManuallyDrop::new(BSTR::from(s));
    }
    x
}

fn yes_no(v: bool) -> VARIANT {
    let mut x = VARIANT::default();
    unsafe {
        (*x.Anonymous.Anonymous).vt = VT_BOOL;
        (*x.Anonymous.Anonymous).Anonymous.boolVal = v.into();
    }
    x
}

fn number(v: &VARIANT) -> Option<i32> {
    unsafe {
        let v = &v.Anonymous.Anonymous;
        match v.vt {
            VT_I4 => Some(v.Anonymous.lVal),
            VT_BOOL => Some(v.Anonymous.boolVal.as_bool() as i32),
            _ => None,
        }
    }
}

fn words(v: &VARIANT) -> String {
    unsafe {
        let v = &v.Anonymous.Anonymous;
        if v.vt == VT_BSTR { v.Anonymous.bstrVal.to_string() } else { String::new() }
    }
}

/// One line, no doubled spaces, no invisible marks, not too long.
pub fn short(s: &str, most: usize) -> String {
    let s: String = s.chars().filter(|c| !is_invisible(*c)).collect();
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > most { s.chars().take(most).collect::<String>() + "…" } else { s }
}

/// Windows that take no mouse messages: Windows' own newer programs, WPF ones, and classic menus.
pub fn ignores_the_mouse(h: HWND) -> bool {
    let mut h = h;
    while !h.is_invalid() {
        let c = class_of(h);
        let known = matches!(
            c.as_str(),
            "Windows.UI.Core.CoreWindow" | "ApplicationFrameWindow" | "Microsoft.UI.Content.DesktopChildSiteBridge"
                | "Microsoft.UI.Content.PopupWindowSiteBridge" | "Windows.UI.Input.InputSite.WindowClass" | "Xaml_WindowedPopupClass"
                | "Windows.UI.Composition.DesktopWindowContentBridge" | "#32768"
        );
        if known || c.starts_with("HwndWrapper[") {
            return true;
        }
        h = unsafe { windows::Win32::UI::WindowsAndMessaging::GetAncestor(h, windows::Win32::UI::WindowsAndMessaging::GA_PARENT) };
    }
    false
}

impl Uia {
    pub fn new() -> Win<Uia> {
        unsafe {
            let api: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            let two: IUIAutomation2 = api.cast()?;
            two.SetAutoSetFocus(false)?; // pressing a button must not pull its window to the front
            two.SetConnectionTimeout(2000)?;
            two.SetTransactionTimeout(5000)?;
            let wanted = api.CreateCacheRequest()?;
            for p in [
                UIA_NamePropertyId, UIA_ControlTypePropertyId, UIA_BoundingRectanglePropertyId, UIA_IsEnabledPropertyId,
                UIA_ValueValuePropertyId, UIA_ToggleToggleStatePropertyId, UIA_SelectionItemIsSelectedPropertyId,
                UIA_ExpandCollapseExpandCollapseStatePropertyId, UIA_IsPasswordPropertyId, UIA_IsInvokePatternAvailablePropertyId,
                UIA_AriaRolePropertyId,
            ] {
                wanted.AddProperty(p)?;
            }
            let around = api.CreateCacheRequest()?;
            for p in [UIA_ControlTypePropertyId, UIA_BoundingRectanglePropertyId, UIA_IsScrollPatternAvailablePropertyId, UIA_NativeWindowHandlePropertyId] {
                around.AddProperty(p)?;
            }
            let control = api.CreatePropertyCondition(UIA_IsControlElementPropertyId, &yes_no(true))?;
            let offscreen = |v| api.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &yes_no(v)).and_then(|c| api.CreateAndCondition(&control, &c));
            let (shown, hidden) = (offscreen(false)?, offscreen(true)?);
            let scrolling = api.CreatePropertyCondition(UIA_IsScrollPatternAvailablePropertyId, &yes_no(true))?;
            let kind = |k: UIA_CONTROLTYPE_ID| {
                let mut x = VARIANT::default();
                (*x.Anonymous.Anonymous).vt = VT_I4;
                (*x.Anonymous.Anonymous).Anonymous.lVal = k.0;
                api.CreatePropertyCondition(UIA_ControlTypePropertyId, &x)
            };
            let page = api.CreateOrCondition(&kind(UIA_DocumentControlTypeId)?, &kind(UIA_EditControlTypeId)?)?;
            let has_text = api.CreatePropertyCondition(UIA_IsTextPatternAvailablePropertyId, &yes_no(true))?;
            let readable = api.CreateAndCondition(&shown, &api.CreateAndCondition(&page, &has_text)?)?;
            let pages = api.CreateAndCondition(&kind(UIA_DocumentControlTypeId)?, &has_text)?;
            let (links, pictures) = (kind(UIA_HyperlinkControlTypeId)?, kind(UIA_ImageControlTypeId)?);
            Ok(Uia { api, wanted, around, shown, hidden, scrolling, readable, pages, links, pictures })
        }
    }

    /// Everything on show in a window and its menus, each thing after the one that contains it. Leaves
    /// out a window that's blocked by its own dialog.
    pub fn controls(&self, top: HWND) -> Vec<Control> {
        let mut windows = popups(top);
        windows.push(top);
        if !windows.iter().all(|h| blocked(*h)) {
            windows.retain(|h| !blocked(*h));
        }
        let inside = |h: HWND| {
            let mut all = unsafe { self.api.ElementFromHandle(h) }.map(|e| self.find(&e, &self.shown)).unwrap_or_default();
            Self::correct_frame(h, &mut all);
            all
        };
        windows.into_iter().enumerate().flat_map(|(layer, h)| inside(h).into_iter().map(move |c| Control { layer, popup: h != top, ..c })).collect()
    }

    /// Some programs, like Firefox, draw the buttons in their title bar themselves. Windows tells of these buttons all the
    /// same, but in the wrong place: its "Maximise" is where Firefox has the one that closes the window.
    fn correct_frame(h: HWND, all: &mut [Control]) {
        let buttons = frame_buttons(h);
        for c in all.iter_mut().filter(|c| c.kind == "button" && buttons.iter().any(|b| holds(&b.place, c.middle()))) {
            let which = match unsafe { c.element.CurrentAutomationId() }.unwrap_or_default().to_string().as_str() {
                "Minimize-Restore" => HTMINBUTTON,
                "Maximize-Restore" => HTMAXBUTTON,
                "Close" => HTCLOSE,
                _ => continue,
            };
            if let Some(b) = buttons.iter().find(|b| b.which == which) {
                (c.rect, c.frame) = (b.place, true);
            }
        }
    }

    fn find(&self, inside: &IUIAutomationElement, which: &IUIAutomationCondition) -> Vec<Control> {
        let mut tries = 0;
        unsafe {
            let all = loop {
                match inside.FindAllBuildCache(TreeScope_Descendants, which, &self.wanted) {
                    Ok(all) => break all,
                    // Something disappeared in the middle, and then Windows drops the whole search. Explorer does that a lot.
                    Err(e) if e.code().0 as u32 == UIA_E_ELEMENTNOTAVAILABLE && tries < 6 => {
                        tries += 1;
                        sleep(Duration::from_millis(40));
                    }
                    Err(_) => return vec![],
                }
            };
            (0..all.Length().unwrap_or(0)).filter_map(|i| Self::control(all.GetElement(i).ok()?).ok()).collect()
        }
    }

    fn control(element: IUIAutomationElement) -> Win<Control> {
        unsafe {
            let get = |p| element.GetCachedPropertyValue(p).unwrap_or_default();
            let kind = element.CachedControlType()?;
            let kind = KINDS.iter().find(|k| k.0 == kind).map_or("", |k| k.1);
            let secret = number(&get(UIA_IsPasswordPropertyId)) == Some(1);
            let is = |p, n| number(&get(p)) == Some(n);
            let state = if is(UIA_ToggleToggleStatePropertyId, 1) {
                "on"
            } else if is(UIA_ToggleToggleStatePropertyId, 0) && matches!(kind, "checkbox" | "button") {
                "off"
            } else if is(UIA_SelectionItemIsSelectedPropertyId, 1) {
                "selected"
            } else if is(UIA_ExpandCollapseExpandCollapseStatePropertyId, 1) {
                "open"
            } else {
                ""
            };
            // Many pages listen for clicks everywhere, so all of their text seems to react. Headings hardly ever do.
            let idle = is_passive(kind) && (is(UIA_IsInvokePatternAvailablePropertyId, 0) || words(&get(UIA_AriaRolePropertyId)) == "heading");
            Ok(Control {
                kind,
                idle,
                name: element.CachedName().unwrap_or_default().to_string(),
                value: if secret { String::new() } else { words(&get(UIA_ValueValuePropertyId)) },
                state,
                rect: element.CachedBoundingRectangle()?,
                enabled: element.CachedIsEnabled().is_ok_and(|b| b.as_bool()),
                element,
                layer: 0,
                popup: false,
                frame: false,
            })
        }
    }

    /// The part of something that's in view: what the window, the page and lists that scroll leave of it.
    /// Nothing if that's hardly anything.
    pub fn in_view(&self, top: HWND, c: &Control) -> Option<RECT> {
        let whole = unsafe {
            let walker = self.api.RawViewWalker().ok()?;
            let (mut r, mut e) = (c.rect, c.element.clone());
            for _ in 0..100 {
                let Ok(parent) = walker.GetParentElementBuildCache(&e, &self.around) else { break };
                let is = |p| parent.GetCachedPropertyValue(p).is_ok_and(|v| number(&v) == Some(1));
                let window = parent.CachedNativeWindowHandle().unwrap_or_default();
                if !window.is_invalid() && window == root(window) {
                    r = overlap(&r, &crate::capture::visible_rect(window))?;
                    break;
                }
                if !window.is_invalid() || is(UIA_IsScrollPatternAvailablePropertyId) || parent.CachedControlType() == Ok(UIA_DocumentControlTypeId) {
                    r = overlap(&r, &parent.CachedBoundingRectangle().ok()?)?;
                }
                e = parent;
            }
            overlap(&r, &crate::capture::visible_rect(top)).unwrap_or(r)
        };
        let enough = |now: i32, all: i32| now >= all.min(6);
        (enough(whole.right - whole.left, c.rect.right - c.rect.left) && enough(whole.bottom - whole.top, c.rect.bottom - c.rect.top)).then_some(whole)
    }

    /// Things with this name that are out of view, further up or down a page.
    pub fn out_of_view(&self, top: HWND, name: &str) -> Vec<Control> {
        let how = PropertyConditionFlags(PropertyConditionFlags_IgnoreCase.0 | PropertyConditionFlags_MatchSubstring.0);
        let search = || unsafe {
            let named = self.api.CreatePropertyConditionEx(UIA_NamePropertyId, &text(name), how)?;
            Win::Ok(self.find(&self.api.ElementFromHandle(top)?, &self.api.CreateAndCondition(&self.hidden, &named)?))
        };
        search().unwrap_or_default()
    }

    /// The page or document in a window: the largest thing on show that can give its whole text.
    pub fn page(&self, top: HWND) -> Option<Control> {
        let window = unsafe { self.api.ElementFromHandle(top) }.ok()?;
        // Of two that are equally large, it's the outer one, which comes first.
        self.find(&window, &self.readable).into_iter().rev().max_by_key(|c| (c.kind == "document", c.area()))
    }

    /// The pages embedded in a page, also those out of view.
    pub fn embedded(&self, page: &Control) -> Vec<Control> {
        self.find(&page.element, &self.pages)
    }

    /// The text of a page for reading: with line breaks, the names of pictures and fields, and the text of the pages
    /// embedded in it. It may stop once there are this many characters.
    pub fn lines(&self, page: &Control, enough: usize) -> Option<String> {
        let mut lines = vec![];
        let done = self.add_lines(&page.element, enough, 0, &mut lines);
        if done.is_err() && lines.is_empty() { page.text().map(|t| trimmed(&t)) } else { Some(lines.join("\n")) }
    }

    fn add_lines(&self, page: &IUIAutomationElement, enough: usize, depth: usize, lines: &mut Vec<String>) -> Win<()> {
        unsafe {
            let text: IUIAutomationTextPattern = page.GetCurrentPatternAs(UIA_TextPatternId)?;
            let whole = text.DocumentRange()?;
            if !page.CurrentFrameworkId().is_ok_and(|f| f == "Gecko") {
                let raw = whole.GetText(-1)?.to_string();
                let pictures = self.pictures(&text, &whole, page, raw.matches(THING).count())?;
                lines.push(trimmed(&filled(&raw, &pictures)));
                return Ok(());
            }
            // Firefox gives a text without line breaks, so this goes by paragraph.
            let piece = whole.Clone()?;
            piece.MoveEndpointByRange(TextPatternRangeEndpoint_End, &whole, TextPatternRangeEndpoint_Start)?;
            piece.ExpandToEnclosingUnit(TextUnit_Paragraph)?;
            let mut length = 0;
            loop {
                let line = piece.GetText(-1)?.to_string();
                let marks = line.matches(THING).count();
                let left_out = if marks > 0 { self.left_out(&text, &piece, marks, enough, depth)? } else { vec![] };
                let line = trimmed(&filled(&line, &left_out));
                if !line.is_empty() {
                    length += line.chars().count() + 1;
                    lines.push(line);
                }
                if length >= enough || piece.Move(TextUnit_Paragraph, 1)? == 0 {
                    return Ok(());
                }
            }
        }
    }

    /// What a piece of text only has a mark for, in the same order: pictures, fields and embedded pages.
    unsafe fn left_out(&self, text: &IUIAutomationTextPattern, piece: &IUIAutomationTextRange, marks: usize, enough: usize, depth: usize) -> Win<Vec<String>> {
        let (rest, mut all) = (piece.Clone()?, vec![]);
        while all.len() < marks {
            let Ok(mark) = rest.FindText(&BSTR::from(THING.to_string()), false, false) else { break };
            all.push(self.stands_for(text, mark.GetEnclosingElement()?, enough, depth)?);
            rest.MoveEndpointByRange(TextPatternRangeEndpoint_Start, &mark, TextPatternRangeEndpoint_End)?;
        }
        Ok(all)
    }

    /// The same for programs that give the whole text at once. They can't find a mark in it, so this looks where the
    /// pictures are. Embedded pages are in such a text already.
    unsafe fn pictures(&self, text: &IUIAutomationTextPattern, whole: &IUIAutomationTextRange, page: &IUIAutomationElement, marks: usize) -> Win<Vec<String>> {
        let (between, mut all, mut n) = (whole.Clone()?, vec![String::new(); marks], 0);
        for c in if marks > 0 { self.find(page, &self.pictures) } else { vec![] } {
            let Ok(place) = text.RangeFromChild(&c.element) else { continue };
            between.MoveEndpointByRange(TextPatternRangeEndpoint_End, &place, TextPatternRangeEndpoint_Start)?;
            n += between.GetText(-1)?.to_string().matches(THING).count();
            between.MoveEndpointByRange(TextPatternRangeEndpoint_Start, &place, TextPatternRangeEndpoint_Start)?;
            if let Some(place) = all.get_mut(n) {
                *place = self.stands_for(text, c.element, 0, 0)?;
            }
        }
        Ok(all)
    }

    unsafe fn stands_for(&self, text: &IUIAutomationTextPattern, thing: IUIAutomationElement, enough: usize, depth: usize) -> Win<String> {
        let mut c = Self::control(thing.BuildUpdatedCache(&self.wanted)?)?;
        if c.kind != "image" && depth < 4 {
            let mut lines = vec![];
            if thing.FindFirst(TreeScope_Children, &self.pages).is_ok_and(|page| self.add_lines(&page, enough, depth + 1, &mut lines).is_ok()) {
                return Ok(format!("\n{}\n", lines.join("\n")));
            }
        }
        // The button around an icon says more than the icon does, as long as there's nothing else on it.
        let large = c.kind == "image" && c.rect.right - c.rect.left >= 60 && c.rect.bottom - c.rect.top >= 60;
        let (walker, mut name) = (self.api.ControlViewWalker()?, String::new());
        for _ in 0..5 {
            let known = !c.name.trim().is_empty();
            if matches!(c.kind, "checkbox" | "radio" | "progress") || c.kind != "document" && (is_field(c.kind) || known && !c.passive()) {
                return Ok(format!("[{}]", c.describe(200)));
            }
            if known && name.is_empty() && c.kind != "document" {
                name = format!("[{}]", short(&c.name, 200));
            }
            let Ok(around) = walker.GetParentElementBuildCache(&c.element, &self.wanted) else { break };
            let words = text.RangeFromChild(&around).and_then(|r| r.GetText(-1)).unwrap_or_default().to_string();
            if words.matches(THING).count() != 1 || !trimmed(&words).is_empty() {
                break;
            }
            c = Self::control(around)?;
        }
        Ok(if name.is_empty() && large { "[image]".into() } else { name })
    }

    /// The links of a page and their addresses.
    pub fn links(&self, page: &Control) -> Vec<(String, String)> {
        let mut all: Vec<(String, String)> = vec![];
        for link in self.find(&page.element, &self.links).into_iter().map(|c| (short(&c.name, 120), c.value)) {
            if !link.1.is_empty() && !all.contains(&link) {
                all.push(link);
            }
        }
        all
    }

    /// Presses something without the mouse. Says what was done.
    pub fn press(c: &Control, button: &str, times: u32) -> Result<(), String> {
        if !c.enabled {
            return Err(format!("\"{}\" is greyed out.", short(&c.name, 60)));
        }
        fn pattern<T: Interface>(c: &Control, id: UIA_PATTERN_ID) -> Option<T> {
            unsafe { c.element.GetCurrentPatternAs::<T>(id) }.ok()
        }
        crate::input::note_press();
        unsafe {
            // In older programs, invoking something in a list means opening it. One click only selects it.
            let old = || c.element.CurrentFrameworkId().is_ok_and(|f| f != "XAML" && f != "WinUI");
            let only_selects = times == 1 && matches!(c.kind, "item" | "row" | "tree item") && old();
            let done = if button == "right" {
                c.element.cast::<IUIAutomationElement3>().and_then(|e| e.ShowContextMenu())
            } else if let Some(p) = pattern::<IUIAutomationLegacyIAccessiblePattern>(c, UIA_LegacyIAccessiblePatternId).filter(|_| times == 2) {
                p.DoDefaultAction()
            } else if let Some(p) = pattern::<IUIAutomationSelectionItemPattern>(c, UIA_SelectionItemPatternId).filter(|_| only_selects) {
                p.Select()
            } else if let Some(p) = pattern::<IUIAutomationInvokePattern>(c, UIA_InvokePatternId) {
                p.Invoke()
            } else if let Some(p) = pattern::<IUIAutomationSelectionItemPattern>(c, UIA_SelectionItemPatternId) {
                p.Select()
            } else if let Some(p) = pattern::<IUIAutomationTogglePattern>(c, UIA_TogglePatternId) {
                p.Toggle()
            } else if let Some(p) = pattern::<IUIAutomationExpandCollapsePattern>(c, UIA_ExpandCollapsePatternId) {
                if p.CurrentExpandCollapseState() == Ok(ExpandCollapseState_Expanded) { p.Collapse() } else { p.Expand() }
            } else if is_field(c.kind) {
                // Focusing it this way would pull the window to the front.
                return Err(format!("\"{}\" takes no clicks in the background. Use set to fill it in, or a shortcut that goes there.", short(&c.name, 60)));
            } else {
                return Err(format!("\"{}\" can't be pressed.", short(&c.name, 60)));
            };
            match done {
                // Pressing something that opens a dialog often only returns once the dialog is closed.
                Err(e) if e.code().0 as u32 != UIA_E_TIMEOUT => Err(format!("\"{}\" refused: {}", short(&c.name, 60), e.message())),
                _ => Ok(()),
            }
        }
    }

    /// Replaces the text of a field, without needing the keyboard focus.
    pub fn write(c: &Control, text: &str) -> Result<(), String> {
        unsafe {
            if let Ok(p) = c.element.GetCurrentPatternAs::<IUIAutomationRangeValuePattern>(UIA_RangeValuePatternId) {
                let n: f64 = text.trim().trim_end_matches('%').trim().parse().map_err(|_| "it takes a number")?;
                let (Ok(from), Ok(to)) = (p.CurrentMinimum(), p.CurrentMaximum()) else { return Err("it doesn't say what it takes".into()) };
                return if n < from || n > to { Err(format!("it goes from {from} to {to}")) } else { p.SetValue(n).map_err(|e| e.message()) };
            }
            let p: IUIAutomationValuePattern = c.element.GetCurrentPatternAs(UIA_ValuePatternId).map_err(|_| "it doesn't take text")?;
            if p.CurrentIsReadOnly().is_ok_and(|r| r.as_bool()) {
                return Err("it's read-only".into());
            }
            p.SetValue(&BSTR::from(text)).map_err(|e| e.message())
        }
    }

    /// The one thing with this id, which doesn't depend on the program's language.
    pub fn with_id(&self, top: HWND, id: &str) -> Option<Control> {
        unsafe {
            let which = self.api.CreatePropertyCondition(UIA_AutomationIdPropertyId, &text(id)).ok()?;
            let found = self.api.ElementFromHandle(top).ok()?.FindFirstBuildCache(TreeScope_Descendants, &which, &self.wanted).ok()?;
            Self::control(found).ok().filter(|c| c.area() > 0)
        }
    }

    /// Scrolls whatever scrolls at a point, without the mouse. False when nothing there can be.
    pub fn scroll(&self, top: HWND, p: POINT, notches: i32, sideways: bool) -> bool {
        let Ok(window) = (unsafe { self.api.ElementFromHandle(top) }) else { return false };
        let mut there: Vec<Control> = self.find(&window, &self.scrolling).into_iter().filter(|c| c.holds(p)).collect();
        there.sort_by_key(|c| c.area());
        for c in there {
            let Ok(s) = (unsafe { c.element.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId) }) else { continue };
            unsafe {
                let can = if sideways { s.CurrentHorizontallyScrollable() } else { s.CurrentVerticallyScrollable() };
                if !can.is_ok_and(|b| b.as_bool()) {
                    continue;
                }
                // The position goes from 0 to 100 over the part that isn't in view.
                let (now, view) = if sideways { (s.CurrentHorizontalScrollPercent(), s.CurrentHorizontalViewSize()) } else { (s.CurrentVerticalScrollPercent(), s.CurrentVerticalViewSize()) };
                let (Ok(now), Ok(view)) = (now, view) else { continue };
                let size = if sideways { c.rect.right - c.rect.left } else { c.rect.bottom - c.rect.top } as f64;
                let hidden = size * (100.0 / view.max(0.01) - 1.0);
                let to = (now + notches as f64 * NOTCH as f64 / hidden.max(1.0) * 100.0).clamp(0.0, 100.0);
                let keep = UIA_ScrollPatternNoScroll as f64;
                if if sideways { s.SetScrollPercent(to, keep) } else { s.SetScrollPercent(keep, to) }.is_ok() {
                    return true;
                }
            }
        }
        false
    }
}

/// About how many pixels one notch of the wheel scrolls.
pub const NOTCH: i32 = 100;

/// What stands for a picture or something else that isn't text.
const THING: char = '\u{FFFC}';

/// A text with what its marks stand for in their place, and a space where that would stick to a word.
fn filled(line: &str, things: &[String]) -> String {
    let mut parts = line.split(THING);
    let mut all = parts.next().unwrap_or("").to_string();
    for (n, part) in parts.enumerate() {
        let thing = things.get(n).map_or("", |t| t);
        let sticks = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == ']' || c == '[');
        if sticks(all.chars().next_back()) {
            all.push(' ');
        }
        all.push_str(thing);
        if sticks(part.chars().next()) || part.is_empty() {
            all.push(' ');
        }
        all.push_str(part);
    }
    all
}

/// Text without spaces, line breaks and capitals, for finding something in it. Pages often break up their text.
pub fn plain(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace() && !is_invisible(*c) && *c != THING).flat_map(char::to_lowercase).collect()
}

/// A text without empty lines, and without spaces around its lines.
pub fn trimmed(s: &str) -> String {
    let lines = s.split(['\n', '\r', '\u{2028}']).map(|l| l.replace(THING, " ")).map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "));
    lines.filter(|l| l.chars().any(|c| !is_invisible(c))).collect::<Vec<_>>().join("\n")
}

impl Control {
    /// The whole text of a page, also what's out of view, just as the program gives it. In Firefox that's
    /// without line breaks.
    pub fn text(&self) -> Option<String> {
        unsafe { self.element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId).ok()?.DocumentRange().ok()?.GetText(-1) }.ok().map(|s| s.to_string())
    }

    /// What it is, its name, what's in it and how it's set.
    pub fn describe(&self, most: usize) -> String {
        let value = if self.value.trim().is_empty() || self.value == self.name || matches!(self.kind, "link" | "document") { String::new() } else { format!(" = \"{}\"", short(&self.value, most)) };
        format!("{} \"{}\"{value}{}", self.kind, short(&self.name, most), self.states())
    }

    pub fn states(&self) -> String {
        [self.state, if self.enabled { "" } else { "greyed out" }].into_iter().filter(|s| !s.is_empty()).map(|s| format!(" ({s})")).collect()
    }

    /// Scrolls something into view and waits until it has stopped moving. False if it stays out of view.
    pub fn show(&self) -> bool {
        unsafe {
            if self.element.GetCurrentPatternAs::<IUIAutomationScrollItemPattern>(UIA_ScrollItemPatternId).and_then(|s| s.ScrollIntoView()).is_err() {
                return false;
            }
            let mut before = None;
            for _ in 0..40 {
                sleep(Duration::from_millis(30));
                let (Ok(now), Ok(hidden)) = (self.element.CurrentBoundingRectangle(), self.element.CurrentIsOffscreen()) else { return false };
                if !hidden.as_bool() && before == Some(now) {
                    return true;
                }
                before = Some(now);
            }
            false
        }
    }

    pub fn holds(&self, p: POINT) -> bool {
        holds(&self.rect, p)
    }

    pub fn area(&self) -> i64 {
        (self.rect.right - self.rect.left) as i64 * (self.rect.bottom - self.rect.top) as i64
    }

    pub fn middle(&self) -> POINT {
        middle(&self.rect)
    }

    pub fn passive(&self) -> bool {
        is_passive(self.kind)
    }
}

pub fn middle(r: &RECT) -> POINT {
    POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 }
}

/// The smallest thing at a point that can be pressed, in the front one of the windows there.
pub fn at(all: &[Control], p: POINT) -> Option<&Control> {
    let front = all.iter().filter(|c| c.holds(p)).map(|c| c.layer).min()?;
    all.iter().filter(|c| c.layer == front && c.holds(p) && !c.passive()).min_by_key(|c| c.area())
}

/// How well a name fits: lower is better, None is not at all. From PARTLY on, it's only a part of a word.
fn fit(wanted: &str, name: &str) -> Option<u8> {
    let clean = |s: &str| short(&s.replace('&', "").to_lowercase(), 400);
    let (w, n) = (clean(wanted), clean(name));
    if w.is_empty() || !n.contains(&w) {
        return None;
    }
    // "Lesson 1" means "Lesson 1: Start" rather than "Lesson 10: End".
    let apart = |c: Option<char>| !c.is_some_and(char::is_alphanumeric);
    let whole = |at: usize| apart(n[..at].chars().next_back()) && apart(n[at + w.len()..].chars().next());
    Some(match n.starts_with(&w) {
        _ if n == w => 0,
        true if whole(0) => 1,
        _ if n.match_indices(&w).any(|(at, _)| whole(at)) => 2,
        true => PARTLY,
        false => PARTLY + 1,
    })
}
const PARTLY: u8 = 3;

fn is_address(text: &str) -> bool {
    text.contains(['.', ':', '/']) && !text.contains(char::is_whitespace)
}

/// The same for something that's to be clicked. What does something comes before what only shows something. From
/// UNSURE on, it's a guess: either a click does nothing there, or the name is only a part of a word.
fn rank(fit: u8, passive: bool, idle: bool) -> u8 {
    fit * 2 + passive as u8 + if fit >= PARTLY { 2 * UNSURE } else if idle { UNSURE } else { 0 }
}
const UNSURE: u8 = 10;

/// The one thing with this name. When several fit equally well, all of those. `sure` leaves out mere guesses.
pub fn pick(all: Vec<Control>, wanted: &str, field: bool, sure: bool) -> Result<Control, Vec<Control>> {
    let usable = |c: &Control| c.area() > 0 && (!field || is_field(c.kind));
    // The address in a browser's address bar often has the name of something on the page in it, or of what has just been there.
    let bars: Vec<RECT> = all.iter().filter(|c| matches!(c.kind, "field" | "drop-down") && is_address(&c.value)).map(|c| c.rect).collect();
    let address = |c: &Control| c.passive() && is_address(&c.name) && bars.iter().any(|r| holds(r, c.middle()));
    let ranked = |c: Control| {
        let fit = fit(wanted, &c.name).filter(|fit| *fit < 2 || !address(&c))?;
        Some((rank(fit, c.passive() && !field, c.idle && !field), c))
    };
    let mut ranked: Vec<(u8, Control)> = all.into_iter().filter(usable).filter_map(ranked).collect();
    ranked.retain(|(rank, _)| !sure || *rank < UNSURE);
    let best = ranked.iter().map(|(rank, c)| (*rank, c.layer)).min();
    ranked.retain(|(rank, c)| Some((*rank, c.layer)) == best);
    // The same thing often shows up twice, one inside the other.
    let mut kept: Vec<Control> = vec![];
    ranked.sort_by_key(|(_, c)| c.area());
    for (_, c) in ranked {
        if !kept.iter().any(|k| c.holds(k.middle())) {
            kept.push(c);
        }
    }
    if kept.len() == 1 { Ok(kept.remove(0)) } else { Err(kept) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_fit_from_exact_to_part() {
        assert_eq!(fit("save", "&Save"), Some(0));
        assert_eq!(fit("Save", "save"), Some(0));
        assert_eq!(fit("save", "Save as…"), Some(1));
        assert_eq!(fit("save", "Don't save"), Some(2));
        assert_eq!(fit("save", "Saved"), Some(PARTLY));
        assert_eq!(fit("save", "Unsaved"), Some(PARTLY + 1));
        assert_eq!(fit("save", "Open"), None);
        assert_eq!(fit("", "Open"), None);
        assert!(fit("lesson 1", "Lesson 1: Start") < fit("lesson 1", "Lesson 10: End"));
        assert!(fit("page 2", "Go to page 2, or 20") < fit("page 2", "Go to page 20"));
    }

    #[test]
    fn a_click_is_for_what_does_something() {
        let rank = |name: &str, passive: bool, idle: bool| rank(fit("Lesson 3", name).unwrap(), passive, idle);
        let from_best = [
            rank("Lesson 3", false, false),
            rank("Lesson 3", true, false),       // words in something that reacts to a click
            rank("Lesson 3: Rivers", false, false),
            rank("On to lesson 3", false, false),
            rank("Lesson 3", true, true),        // a heading
            rank("Lesson 30", false, false),
        ];
        assert!(from_best.is_sorted() && from_best[3] < UNSURE && from_best[4] >= UNSURE);
    }

    #[test]
    fn a_text_is_found_however_the_page_breaks_it_up() {
        assert!(plain("The  end of\u{a0}page\n2.").contains(&plain("End of page 2")));
        assert_eq!(trimmed(" a \r\n\n\u{200b}\n\u{FFFC}b  c\n"), "a\nb c");
    }

    #[test]
    fn pictures_and_fields_stand_where_they_are_in_a_text() {
        let things = |all: &[&str]| all.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let filled = |line: &str, all: &[&str]| trimmed(&filled(line, &things(all)));
        assert_eq!(filled("Read \u{FFFC}, or \u{FFFC}.", &["[A]", "[B]"]), "Read [A], or [B].");
        assert_eq!(filled("Name\u{FFFC}\u{FFFC}Next\u{FFFC}", &["[field \"Name\"]", "", "[C]"]), "Name [field \"Name\"] Next [C]");
        assert_eq!(filled("\u{FFFC}\u{FFFC}", &["\none\n"]), "one");
        assert_eq!(filled("(\u{FFFC})", &["[A]"]), "([A])");
    }

    #[test]
    fn long_text_is_cut_to_one_line() {
        assert_eq!(short("  a\n b\t c ", 10), "a b c");
        assert_eq!(short("אבגדה", 3), "אבג…");
        assert_eq!(short("\u{2068}a\u{2069}\u{200e} ", 9), "a");
    }
}
