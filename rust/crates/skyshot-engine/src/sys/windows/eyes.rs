//! Windows UI Automation. Every property arrives in one cached cross-process query
//! instead of a call per property.

use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use uiautomation::patterns::{
    UIExpandCollapsePattern, UIInvokePattern, UIPatternType, UIScrollItemPattern,
    UISelectionItemPattern, UITogglePattern, UIValuePattern,
};
use uiautomation::types::{ControlType, ExpandCollapseState, Handle, Point, TreeScope, UIProperty};
use uiautomation::variants::Variant;
use uiautomation::{UIAutomation, UIElement};
use windows::core::{Interface, BOOL};
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::Accessibility::{AccessibleObjectFromWindow, IAccessible};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetClassNameW, IsWindow, OBJID_CLIENT,
};

use crate::eyes::{El, Found};
use crate::win::Rect;

const INTERACTIVE: &[ControlType] = &[
    ControlType::Button,
    ControlType::Edit,
    ControlType::Hyperlink,
    ControlType::ListItem,
    ControlType::MenuItem,
    ControlType::CheckBox,
    ControlType::ComboBox,
    ControlType::RadioButton,
    ControlType::TabItem,
    ControlType::TreeItem,
    ControlType::Document,
    ControlType::Slider,
    ControlType::SplitButton,
    ControlType::DataItem,
    ControlType::Spinner,
];

const PROPS: &[UIProperty] = &[
    UIProperty::Name,
    UIProperty::ControlType,
    UIProperty::BoundingRectangle,
    UIProperty::IsEnabled,
    UIProperty::HasKeyboardFocus,
    UIProperty::IsPassword,
    UIProperty::ValueValue,
    UIProperty::RangeValueValue,
    UIProperty::ToggleToggleState,
    UIProperty::SelectionItemIsSelected,
];

/// Reading past what's in view takes as long as the page is big. Finding what's in view already
/// tells how big that is, so beyond this the rest is left for scrolling.
const SMALL_ENOUGH: Duration = Duration::from_millis(70);

pub struct Backend(UIAutomation);

impl Backend {
    pub fn new() -> Option<Self> {
        UIAutomation::new().ok().map(Self)
    }

    /// Wakes Chromium / Electron / WebView2 renderer DOM accessibility trees by requesting
    /// `IAccessible` (`OBJID_CLIENT`) from each `Chrome_RenderWidgetHostHWND` child window.
    pub fn wake(&self, w: &crate::win::Win) {
        let _ = enable_chromium_accessibility(w.hwnd);
    }

    pub fn snap(&self, roots: &[isize], area: Rect, text: bool, found: &mut Found<UIElement>) {
        let _ = snapshot(&self.0, roots, area, text, found);
    }

    /// Where the control is now, and whether it's scrolled out of view.
    pub fn place(&self, u: &UIElement) -> Option<(Rect, bool)> {
        Some((rect(&u.get_bounding_rectangle().ok()?), u.is_offscreen().unwrap_or(false)))
    }

    /// Asks the app to scroll it into view.
    pub fn reveal(&self, u: &UIElement) -> bool {
        u.get_pattern::<UIScrollItemPattern>().and_then(|p| p.scroll_into_view()).is_ok()
    }

    /// Programmatically triggers the element via UIA Invoke / Toggle / SelectionItem / ExpandCollapse.
    pub fn press(&self, u: &UIElement) -> Option<&'static str> {
        if let Ok(inv) = u.get_pattern::<UIInvokePattern>() {
            if inv.invoke().is_ok() {
                return Some("invoke");
            }
        }
        if let Ok(tog) = u.get_pattern::<UITogglePattern>() {
            if tog.toggle().is_ok() {
                return Some("toggle");
            }
        }
        if let Ok(sel) = u.get_pattern::<UISelectionItemPattern>() {
            if sel.select().is_ok() {
                return Some("select");
            }
        }
        if let Ok(ec) = u.get_pattern::<UIExpandCollapsePattern>() {
            let expanded = matches!(ec.get_state(), Ok(ExpandCollapseState::Expanded));
            let res = if expanded { ec.collapse() } else { ec.expand() };
            if res.is_ok() {
                return Some("expand");
            }
        }
        None
    }

    /// Checks whether clicking `(x, y)` hits `u` (or one of its descendants) rather than an occluding dialog/window.
    pub fn hit_test(&self, u: &UIElement, x: i32, y: i32) -> bool {
        let Ok(want_id) = u.get_runtime_id() else { return true };
        if want_id.is_empty() {
            return true;
        }
        let Ok(mut cur) = self.0.element_from_point(Point::new(x, y)) else {
            return false;
        };
        let Ok(walker) = self.0.get_control_view_walker() else {
            return true;
        };
        for _ in 0..15 {
            if cur.get_runtime_id().is_ok_and(|rid| rid == want_id) {
                return true;
            }
            match walker.get_parent(&cur) {
                Ok(p) => cur = p,
                Err(_) => break,
            }
        }
        false
    }

    pub fn at(&self, x: i32, y: i32) -> Option<El> {
        self.0.element_from_point(Point::new(x, y)).ok().map(|u| describe(&u))
    }

    pub fn focused(&self) -> Option<El> {
        self.0.get_focused_element().ok().map(|u| describe(&u))
    }

    /// Text in the focused field. `None` if it isn't a field, is a password, or can't be read.
    pub fn typed(&self) -> Option<String> {
        let u = self.0.get_focused_element().ok()?;
        if u.is_password().unwrap_or(true) || !matches!(u.get_control_type(), Ok(ControlType::Edit | ControlType::Document | ControlType::ComboBox)) {
            return None;
        }
        u.get_pattern::<UIValuePattern>().ok()?.get_value().ok()
    }
}

fn rect(r: &uiautomation::types::Rect) -> Rect {
    Rect { x: r.get_left(), y: r.get_top(), w: r.get_width(), h: r.get_height() }
}

/// Whether a box is ticked or a choice made. Without it, a model ticks a box and then unticks it.
fn ticked(u: &UIElement) -> Option<String> {
    let on = match u.get_cached_control_type().ok()? {
        ControlType::CheckBox => {
            let state: i32 = (&u.get_cached_property_value(UIProperty::ToggleToggleState).ok()?).try_into().ok()?;
            state == 1
        }
        ControlType::RadioButton => (&u.get_cached_property_value(UIProperty::SelectionItemIsSelected).ok()?).try_into().ok()?,
        _ => return None,
    };
    Some(if on { "on" } else { "off" }.into())
}

/// Where a slider stands, in apps that give it as a number only.
fn slid(u: &UIElement) -> Option<String> {
    if u.get_cached_control_type().ok()? != ControlType::Slider {
        return None;
    }
    let v: f64 = (&u.get_cached_property_value(UIProperty::RangeValueValue).ok()?).try_into().ok()?;
    Some(((v * 1000.0).round() / 1000.0).to_string())
}

fn describe(u: &UIElement) -> El {
    El {
        kind: u.get_control_type().map(|c| format!("{c:?}")).unwrap_or_default(),
        name: u.get_name().unwrap_or_default(),
        rect: u.get_bounding_rectangle().map(|r| rect(&r)).unwrap_or_default(),
        enabled: true,
        password: u.is_password().unwrap_or(false),
        ..Default::default()
    }
}

fn woken_chromium_widgets() -> &'static Mutex<HashSet<isize>> {
    static SET: OnceLock<Mutex<HashSet<isize>>> = OnceLock::new();
    SET.get_or_init(Default::default)
}

/// Pokes any new `Chrome_RenderWidgetHostHWND` child inside `hwnd` via `AccessibleObjectFromWindow`
/// (`OBJID_CLIENT`), which activates web DOM UI Automation in Chrome, Edge, Electron, and WebView2.
fn enable_chromium_accessibility(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    unsafe extern "system" fn cb(child: HWND, l: LPARAM) -> BOOL {
        let mut buf = [0u16; 64];
        let n = GetClassNameW(child, &mut buf);
        if n > 0 && String::from_utf16_lossy(&buf[..n as usize]) == "Chrome_RenderWidgetHostHWND" {
            (*(l.0 as *mut Vec<isize>)).push(child.0 as isize);
        }
        BOOL(1)
    }

    let mut widgets = Vec::<isize>::new();
    unsafe {
        let _ = EnumChildWindows(
            Some(HWND(hwnd as *mut _)),
            Some(cb),
            LPARAM(&mut widgets as *mut _ as isize),
        );
    }
    if widgets.is_empty() {
        return false;
    }

    let mut newly_asked = Vec::new();
    {
        let mut seen = woken_chromium_widgets().lock();
        if seen.len() > 128 {
            seen.retain(|&h| unsafe { IsWindow(Some(HWND(h as *mut _))).as_bool() });
        }
        for w in widgets {
            if seen.insert(w) {
                newly_asked.push(w);
            }
        }
    }

    for w in &newly_asked {
        unsafe {
            let mut obj: *mut core::ffi::c_void = std::ptr::null_mut();
            if AccessibleObjectFromWindow(
                HWND(*w as *mut _),
                OBJID_CLIENT.0 as u32,
                &IAccessible::IID,
                &mut obj,
            )
            .is_ok()
                && !obj.is_null()
            {
                let _acc = IAccessible::from_raw(obj);
            }
        }
    }
    !newly_asked.is_empty()
}

fn snapshot(uia: &UIAutomation, roots: &[isize], area: Rect, text: bool, found: &mut Found<UIElement>) -> uiautomation::Result<()> {
    let mut newly_woken = false;
    for &root in roots {
        newly_woken |= enable_chromium_accessibility(root);
    }

    let cache = uia.create_cache_request()?;
    for p in PROPS {
        cache.add_property(*p)?;
    }
    cache.add_pattern(UIPatternType::Value)?;

    let of_kind = |k: ControlType| uia.create_property_condition(UIProperty::ControlType, Variant::from(k as i32), None);
    let mut kinds = of_kind(INTERACTIVE[0])?;
    for k in &INTERACTIVE[1..] {
        kinds = uia.create_or_condition(kinds, of_kind(*k)?)?;
    }
    if text {
        // A picture with a label says something: the squares of a board often are one each.
        for k in [ControlType::Text, ControlType::Image] {
            kinds = uia.create_or_condition(kinds, of_kind(k)?)?;
        }
    }
    let shown = |off: bool| uia.create_property_condition(UIProperty::IsOffscreen, Variant::from(off), None);
    let cond = uia.create_and_condition(shown(false)?, kinds.clone())?;

    // If a Chromium/WebView2 widget was just woken for the first time, give it up to ~900ms to populate its Document tree.
    if newly_woken {
        let doc_cond = uia.create_and_condition(shown(false)?, of_kind(ControlType::Document)?)?;
        let deadline = Instant::now() + Duration::from_millis(900);
        while Instant::now() < deadline {
            let has_doc = roots.iter().any(|&r| {
                uia.element_from_handle(Handle::from(r))
                    .ok()
                    .and_then(|el| el.find_first(TreeScope::Descendants, &doc_cond).ok())
                    .is_some()
            });
            if has_doc {
                break;
            }
            std::thread::sleep(Duration::from_millis(110));
        }
    }

    let read = |u: &UIElement, r: Rect| El {
        kind: u.get_cached_control_type().map(|c| if c == ControlType::Image { "Text".into() } else { format!("{c:?}") }).unwrap_or_default(),
        name: u.get_cached_name().unwrap_or_default(),
        value: ticked(u)
            .or_else(|| u.get_cached_property_value(UIProperty::ValueValue).and_then(|v| v.get_string()).ok().filter(|v| !v.is_empty()))
            .or_else(|| slid(u))
            .unwrap_or_default(),
        rect: r,
        focused: u.has_cached_keyboard_focus().unwrap_or(false),
        enabled: u.is_cached_enabled().unwrap_or(true),
        password: u.is_cached_password().unwrap_or(false),
        ..Default::default()
    };
    // The page in the window: its biggest document.
    let mut page: Option<(Rect, UIElement)> = None;
    let mut quick = true;

    for &root in roots {
        let Ok(root) = uia.element_from_handle(Handle::from(root)) else { continue };
        let t0 = Instant::now();
        let Ok(list) = root.find_all_build_cache(TreeScope::Descendants, &cond, &cache) else { continue };
        quick &= t0.elapsed() < SMALL_ENOUGH;
        for u in list {
            if found.full() {
                return Ok(());
            }
            let Ok(r) = u.get_cached_bounding_rectangle() else { continue };
            let Some(r) = rect(&r).intersect(&area) else { continue };
            if u.get_cached_control_type().is_ok_and(|k| k == ControlType::Document) && page.as_ref().is_none_or(|(p, _)| r.w * r.h > p.w * p.h) {
                page = Some((r, u.clone()));
            }
            found.add(read(&u, r), u);
        }
    }
    if let Some((view, page)) = page.filter(|_| quick && found.everything()) {
        let rest = uia.create_and_condition(shown(true)?, kinds)?;
        let list = page.find_all_build_cache(TreeScope::Descendants, &rest, &cache)?;
        let els = list.into_iter().filter_map(|u| Some((read(&u, rect(&u.get_cached_bounding_rectangle().ok()?)), u)));
        found.add_away(els.collect(), view);
    }
    Ok(())
}
