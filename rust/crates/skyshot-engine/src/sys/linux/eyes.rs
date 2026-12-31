//! AT-SPI, the accessibility bus. Every fact about a control is its own message there, so
//! a whole level of the tree is asked about at once instead of one control at a time.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use zbus::zvariant::{DynamicType, OwnedObjectPath, OwnedValue, Type};
use zbus::Connection;

use super::win;
use crate::eyes::{El, Found};
use crate::win::Rect;

/// Looking stops here, with whatever was found, rather than keep the user waiting.
const BUDGET: Duration = Duration::from_millis(900);
const MAX_NODES: usize = 4000;
const REGISTRY: (&str, &str) = ("org.a11y.atspi.Registry", "/org/a11y/atspi/accessible/root");
const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const COMPONENT: &str = "org.a11y.atspi.Component";

const ACTIVE: u32 = 1;
const CHECKED: u32 = 4;
const EDITABLE: u32 = 7;
const FOCUSED: u32 = 12;
const SENSITIVE: u32 = 24;
const SHOWING: u32 = 25;
const SELECTED: u32 = 23;
/// Not hidden, though it may be scrolled out of view.
const VISIBLE: u32 = 30;
const WEB_PAGE: u32 = 95;

/// Where a control lives: the app's address on the bus, and its path there.
#[derive(Debug, Clone, PartialEq, serde::Deserialize, Type)]
pub struct Node(String, OwnedObjectPath);

pub struct Backend {
    rt: tokio::runtime::Runtime,
    bus: Bus,
}

struct Bus(Connection);

struct Facts {
    role: u32,
    states: [u32; 2],
    name: String,
    rect: Rect,
}

impl Facts {
    fn is(&self, state: u32) -> bool {
        self.states[state as usize / 32] >> (state % 32) & 1 == 1
    }
}

impl Backend {
    pub fn new() -> Option<Self> {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
        let bus = rt.block_on(async {
            let session = Connection::session().await.ok()?;
            // Apps skip building their tree unless something says it's wanted.
            let on = ("org.a11y.Status", "IsEnabled", zbus::zvariant::Value::from(true));
            let _ = session.call_method(Some("org.a11y.Bus"), "/org/a11y/bus", Some("org.freedesktop.DBus.Properties"), "Set", &on).await;
            let r = session.call_method(Some("org.a11y.Bus"), "/org/a11y/bus", Some("org.a11y.Bus"), "GetAddress", &()).await.ok()?;
            let address: String = r.body().deserialize().ok()?;
            zbus::connection::Builder::address(address.as_str()).ok()?.build().await.ok().map(Bus)
        })?;
        Some(Self { rt, bus })
    }

    fn run<T>(&self, ms: u64, f: impl std::future::Future<Output = Option<T>>) -> Option<T> {
        self.rt.block_on(async { tokio::time::timeout(Duration::from_millis(ms), f).await.ok().flatten() })
    }

    pub fn snap(&self, roots: &[isize], area: Rect, text: bool, found: &mut Found<Node>) {
        for &root in roots {
            let Some(w) = win::info(root) else { continue };
            self.run(1150, async { Some(self.bus.snap(&w, area, text, found).await) });
        }
    }

    /// Where the control is now, and whether it's scrolled out of view.
    pub fn place(&self, n: &Node) -> Option<(Rect, bool)> {
        self.run(400, async {
            let f = self.bus.facts(n).await?;
            let shift = self.bus.shift(n, win::foreground_hwnd()).await;
            Some((moved(f.rect, shift), !f.is(SHOWING)))
        })
    }

    /// Asks the app to scroll it into view.
    pub fn reveal(&self, n: &Node) -> bool {
        const ANYWHERE: u32 = 6;
        self.run(300, self.bus.ask::<bool>(n, COMPONENT, "ScrollTo", &(ANYWHERE,))).unwrap_or(false)
    }

    pub fn press(&self, n: &Node) -> Option<&'static str> {
        self.run(350, self.bus.ask::<bool>(n, "org.a11y.atspi.Action", "DoAction", &(0i32,)))
            .filter(|ok| *ok)
            .map(|_| "atspi_action")
    }

    pub fn hit_test(&self, n: &Node, x: i32, y: i32) -> bool {
        let Some((r, _)) = self.place(n) else { return true };
        r.contains(x, y)
    }

    pub fn at(&self, x: i32, y: i32) -> Option<El> {
        let w = win::foreground().filter(|w| w.rect.contains(x, y))?;
        self.run(230, async {
            for top in self.bus.windows(&w).await {
                let shift = self.bus.shift(&top, w.hwnd).await;
                let (mut best, mut at) = (None, top);
                // The answer may be a container, so keep asking until it's the control itself.
                for _ in 0..12 {
                    let q = (x - shift.0, y - shift.1, 0u32);
                    let Some(next) = self.bus.ask::<Node>(&at, COMPONENT, "GetAccessibleAtPoint", &q).await else { break };
                    if next.1.as_str().ends_with("/null") || next == at {
                        break;
                    }
                    let f = self.bus.facts(&next).await?;
                    if let Some(k) = kind(&f) {
                        best = Some(describe(&f, k, shift));
                    }
                    at = next;
                }
                if best.is_some() {
                    return best;
                }
            }
            None
        })
    }

    pub fn focused(&self) -> Option<El> {
        self.run(240, async {
            let (_, f) = self.bus.focus().await?;
            Some(describe(&f, kind(&f).unwrap_or("Pane"), (0, 0)))
        })
    }

    /// Text in the focused field. `None` if it isn't a field, is a password, or can't be read.
    pub fn typed(&self) -> Option<String> {
        self.run(280, async {
            let (n, f) = self.bus.focus().await?;
            if f.role == 40 || !matches!(kind(&f), Some("Edit" | "ComboBox")) {
                return None;
            }
            self.bus.text(&n, 20_000).await.filter(|t| !hollow(t))
        })
    }
}

impl Bus {
    async fn ask<T>(&self, n: &Node, iface: &str, method: &str, args: &(impl serde::Serialize + DynamicType)) -> Option<T>
    where
        T: serde::de::DeserializeOwned + Type,
    {
        let r = self.0.call_method(Some(n.0.as_str()), n.1.as_str(), Some(iface), method, args).await.ok()?;
        r.body().deserialize::<T>().ok()
    }

    async fn children(&self, n: &Node) -> Vec<Node> {
        self.ask(n, ACCESSIBLE, "GetChildren", &()).await.unwrap_or_default()
    }

    async fn text(&self, n: &Node, max: i32) -> Option<String> {
        self.ask(n, "org.a11y.atspi.Text", "GetText", &(0i32, max)).await
    }

    /// What a field holds. A drop-down list has no text of its own, only a chosen item.
    async fn value(&self, n: &Node) -> Option<String> {
        // A slider has a number instead of text.
        if self.ask::<u32>(n, ACCESSIBLE, "GetRole", &()).await == Some(51) {
            let v: OwnedValue = self.ask(n, "org.freedesktop.DBus.Properties", "Get", &("org.a11y.atspi.Value", "CurrentValue")).await?;
            return f64::try_from(v).ok().map(|v| ((v * 1000.0).round() / 1000.0).to_string());
        }
        let own = self.text(n, 200).await;
        // A cell may only hold the thing that has the text.
        if own.as_ref().is_none_or(|t| hollow(t)) && self.ask::<u32>(n, ACCESSIBLE, "GetRole", &()).await == Some(56) {
            let inside = self.children(n).await;
            let said: Vec<String> = join_all(inside.iter().take(10).map(|c| self.facts(c))).await.into_iter().flatten().map(|f| f.name).filter(|t| !t.is_empty()).collect();
            return (!said.is_empty()).then(|| said.join(" "));
        }
        if own.as_ref().is_some_and(|t| !hollow(t)) || self.ask::<u32>(n, ACCESSIBLE, "GetRole", &()).await != Some(11) {
            return own.filter(|t| !hollow(t));
        }
        let mut level = vec![n.clone()];
        for _ in 0..3 {
            level = join_all(level.iter().map(|n| self.children(n))).await.into_iter().flatten().take(200).collect();
            let facts = join_all(level.iter().map(|n| self.facts(n))).await;
            if let Some(f) = facts.into_iter().flatten().find(|f| f.is(SELECTED) && !f.name.is_empty()) {
                return Some(f.name);
            }
        }
        None
    }

    async fn facts(&self, n: &Node) -> Option<Facts> {
        let (role, states, name, rect) = tokio::join!(
            self.ask::<u32>(n, ACCESSIBLE, "GetRole", &()),
            self.ask::<Vec<u32>>(n, ACCESSIBLE, "GetState", &()),
            self.ask::<OwnedValue>(n, "org.freedesktop.DBus.Properties", "Get", &(ACCESSIBLE, "Name")),
            self.ask::<((i32, i32, i32, i32),)>(n, COMPONENT, "GetExtents", &(0u32,)),
        );
        let ((x, y, w, h),) = rect.unwrap_or_default();
        let s = states.unwrap_or_default();
        Some(Facts {
            role: role?,
            states: [s.first().copied().unwrap_or(0), s.get(1).copied().unwrap_or(0)],
            name: name.and_then(|v| String::try_from(v).ok()).unwrap_or_default(),
            rect: Rect { x, y, w, h },
        })
    }

    /// The app's own top-level windows, menus included, as the accessibility bus sees them.
    async fn windows(&self, w: &crate::win::Win) -> Vec<Node> {
        let root = Node(REGISTRY.0.into(), OwnedObjectPath::try_from(REGISTRY.1).expect("a valid path"));
        let apps = self.children(&root).await;
        let bus = Node("org.freedesktop.DBus".into(), OwnedObjectPath::try_from("/org/freedesktop/DBus").expect("a valid path"));
        let pids = join_all(apps.iter().map(|a| {
            let (bus, name) = (&bus, (a.0.as_str(),));
            async move { self.ask::<u32>(bus, "org.freedesktop.DBus", "GetConnectionUnixProcessID", &name).await }
        }))
        .await;
        let Some(app) = apps.iter().zip(pids).find(|(_, p)| *p == Some(w.pid)).map(|(a, _)| a) else { return Vec::new() };
        let tops = self.children(app).await;
        let facts = join_all(tops.iter().map(|t| self.facts(t))).await;
        let shown: Vec<(Node, Facts)> = tops.into_iter().zip(facts).filter_map(|(t, f)| Some((t, f?))).filter(|(_, f)| f.is(SHOWING)).collect();
        // Several documents open: the one in front, plus any menu or pop-up over it.
        let front = shown.iter().any(|(_, f)| f.is(ACTIVE));
        let menu = |f: &Facts| matches!(f.role, 33 | 41 | 69);
        let mut keep: Vec<_> = shown.into_iter().filter(|(_, f)| !front || f.is(ACTIVE) || menu(f)).collect();
        keep.sort_by_key(|(_, f)| !menu(f));
        keep.into_iter().map(|(n, _)| n).collect()
    }

    /// GTK 4 reports positions within the window, everyone else on the screen.
    async fn shift(&self, n: &Node, hwnd: isize) -> (i32, i32) {
        let Some(real) = win::info(hwnd).map(|w| w.rect) else { return (0, 0) };
        let app = Node(n.0.clone(), OwnedObjectPath::try_from(REGISTRY.1).expect("a valid path"));
        let kit = self.ask::<OwnedValue>(&app, "org.freedesktop.DBus.Properties", "Get", &("org.a11y.atspi.Application", "Version")).await;
        let name = self.ask::<OwnedValue>(&app, "org.freedesktop.DBus.Properties", "Get", &("org.a11y.atspi.Application", "ToolkitName")).await;
        let s = |v: Option<OwnedValue>| v.and_then(|v| String::try_from(v).ok()).unwrap_or_default();
        if s(name).eq_ignore_ascii_case("gtk") && s(kit).starts_with('4') { (real.x, real.y) } else { (0, 0) }
    }

    async fn snap(&self, w: &crate::win::Win, area: Rect, text: bool, found: &mut Found<Node>) {
        let t0 = Instant::now();
        let tops = self.windows(w).await;
        let Some(first) = tops.first() else { return };
        let shift = self.shift(first, w.hwnd).await;
        // With the part of the page that's in view, for whatever is inside a page.
        let mut level: Vec<(Vec<u32>, Node, Option<Rect>)> = tops.into_iter().enumerate().map(|(i, n)| (vec![i as u32], n, None)).collect();
        let mut away: Vec<(Vec<u32>, El, Node)> = Vec::new();
        let mut page: Option<Rect> = None;
        // Found level by level, but listed in reading order, which is the order of the tree.
        let mut all: HashMap<Vec<u32>, (El, Node)> = HashMap::new();
        let mut seen = 0;
        while !level.is_empty() && seen < MAX_NODES && t0.elapsed() < BUDGET {
            level.truncate(600);
            seen += level.len();
            let facts = join_all(level.iter().map(|(_, n, _)| async move { tokio::join!(self.facts(n), self.children(n)) })).await;
            let mut next = Vec::new();
            let mut fields = Vec::new();
            for ((key, node, mut inside), (f, children)) in level.into_iter().zip(facts) {
                let Some(f) = f else { continue };
                // Hidden pages, closed menus and rows scrolled away, with everything in them.
                let further = !f.is(SHOWING) && f.is(VISIBLE) && inside.is_some() && found.everything();
                if !f.is(SHOWING) && !further {
                    continue;
                }
                let r = moved(f.rect, shift);
                let k = kind(&f);
                if f.role == WEB_PAGE && f.is(SHOWING) && inside.is_none() {
                    inside = r.intersect(&area);
                    if inside.is_some_and(|v| page.is_none_or(|p| v.w * v.h > p.w * p.h)) {
                        page = inside;
                    }
                }
                if let (true, Some(k)) = (further, k.filter(|k| *k != "Text" || text)) {
                    away.push((key.clone(), describe(&f, k, shift), node));
                } else if let (Some(k), Some(r)) = (k.filter(|k| *k != "Text" || text), r.intersect(&area)) {
                    let mut e = describe(&f, k, shift);
                    e.rect = r;
                    if (matches!(k, "Edit" | "ComboBox" | "Slider") || crate::eyes::has_place(&e)) && !e.password {
                        fields.push((key.clone(), node.clone()));
                    }
                    all.insert(key.clone(), (e, node));
                }
                next.extend(children.into_iter().enumerate().map(|(i, c)| {
                    let mut k = key.clone();
                    k.push(i as u32);
                    (k, c, inside)
                }));
            }
            let values = join_all(fields.iter().map(|(_, n)| self.value(n))).await;
            for ((key, _), v) in fields.into_iter().zip(values) {
                if let (Some((e, _)), Some(v)) = (all.get_mut(&key), v) {
                    e.value = v;
                }
            }
            level = next;
        }
        // The cells of a spreadsheet say it all: not their rows as well, nor the text in them.
        let cells: std::collections::HashSet<Vec<u32>> = all.iter().filter(|(_, (e, _))| crate::eyes::has_place(e)).map(|(k, _)| k.clone()).collect();
        let rows: std::collections::HashSet<Vec<u32>> = cells.iter().map(|k| k[..k.len() - 1].to_vec()).collect();
        all.retain(|k, (e, _)| !(e.kind == "ListItem" && rows.contains(k) || e.kind == "Text" && (1..k.len()).any(|n| cells.contains(&k[..n]))));
        let mut list: Vec<_> = all.into_iter().collect();
        list.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, (e, n)) in list {
            found.add(e, n);
        }
        if let Some(view) = page {
            away.sort_by(|a, b| a.0.cmp(&b.0));
            let values = join_all(away.iter().map(|(_, e, n)| async move { if matches!(e.kind.as_str(), "Edit" | "ComboBox" | "Slider") || crate::eyes::has_place(e) { self.value(n).await } else { None } })).await;
            let rest = away.into_iter().zip(values).map(|((_, e, n), v)| (El { value: v.unwrap_or(e.value.clone()), ..e }, n)).collect();
            found.add_away(rest, view);
        }
    }

    /// The control with the keyboard, in the app in front.
    async fn focus(&self) -> Option<(Node, Facts)> {
        let w = win::foreground()?;
        let mut level = self.windows(&w).await;
        let mut seen = 0;
        while !level.is_empty() && seen < 2000 {
            level.truncate(400);
            seen += level.len();
            let facts = join_all(level.iter().map(|n| async move { tokio::join!(self.facts(n), self.children(n)) })).await;
            let mut next = Vec::new();
            for (n, (f, children)) in level.into_iter().zip(facts) {
                let Some(f) = f.filter(|f| f.is(SHOWING)) else { continue };
                if f.is(FOCUSED) && kind(&f).is_some() {
                    return Some((n, f));
                }
                next.extend(children);
            }
            level = next;
        }
        None
    }
}

/// Browsers put this mark where a control sits inside a text.
fn hollow(t: &str) -> bool {
    !t.is_empty() && t.chars().all(|c| c == '\u{fffc}')
}

fn moved(r: Rect, by: (i32, i32)) -> Rect {
    Rect { x: r.x + by.0, y: r.y + by.1, ..r }
}

fn describe(f: &Facts, kind: &str, shift: (i32, i32)) -> El {
    El {
        id: 0,
        kind: kind.into(),
        name: f.name.clone(),
        value: if matches!(kind, "CheckBox" | "RadioButton") { if f.is(CHECKED) { "on" } else { "off" }.into() } else { String::new() },
        rect: moved(f.rect, shift),
        focused: f.is(FOCUSED),
        enabled: f.is(SENSITIVE),
        password: f.role == 40,
        away: 0,
        more: false,
    }
}

/// The same names as on Windows, so the model and the safety rules see one vocabulary.
/// Numbers are AT-SPI's roles.
fn kind(f: &Facts) -> Option<&'static str> {
    Some(match f.role {
        43 | 62 | 129 => "Button",
        40 | 79 => "Edit",
        60 | 61 | 73 | 82 if f.is(EDITABLE) => "Edit",
        11 => "ComboBox",
        88 => "Hyperlink",
        7 => "CheckBox",
        44 => "RadioButton",
        37 => "TabItem",
        8 | 33 | 35 | 45 => "MenuItem",
        32 | 26 | 90 => "ListItem",
        91 => "TreeItem",
        56 => "DataItem",
        WEB_PAGE => "Document",
        51 => "Slider",
        52 => "Spinner",
        // A picture with a label says something: the squares of a board often are one each.
        27 | 29 | 61 | 73 | 83 | 116 => "Text",
        _ => return None,
    })
}
