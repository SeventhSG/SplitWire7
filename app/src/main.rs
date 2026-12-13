#![windows_subsystem = "windows"]

mod catalog;
mod config;
mod launch;
mod shell;
mod stats;
mod tray;
mod watch;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sw7_common::adapters::{self, Adapter, Kind};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use config::{Config, Rule};
use watch::{Event, Target};

slint::include_modules!();

const BG: (u8, u8, u8) = (0x13, 0x13, 0x16);

fn glyph(kind: Kind) -> &'static str {
    match kind {
        Kind::Ethernet => "\u{E839}",
        Kind::WiFi => "\u{E701}",
        Kind::UsbTether | Kind::Cellular => "\u{E8EA}",
        Kind::Virtual => "\u{E968}",
        Kind::Other => "\u{E774}",
    }
}

fn address(a: &Adapter) -> String {
    let ip = match (a.ipv4, a.ipv6) {
        (Some(v4), _) => v4.to_string(),
        (None, Some(v6)) => v6.to_string(),
        _ => return "No address".into(),
    };
    if a.has_gateway {
        ip
    } else {
        format!("{ip}, no internet")
    }
}

/// Adapters worth showing: anything usable, plus physical ones that are
/// unplugged (so a phone tether shows up as "disconnected", not missing).
fn visible(all: &[Adapter]) -> Vec<Adapter> {
    let mut v: Vec<Adapter> = all
        .iter()
        .filter(|a| a.usable() || matches!(a.kind, Kind::Ethernet | Kind::WiFi | Kind::UsbTether | Kind::Cellular))
        .cloned()
        .collect();
    v.sort_by_key(|a| !a.usable());
    v
}

struct State {
    cfg: Config,
    all: Vec<Adapter>,
    shown: Vec<Adapter>,
    /// Live processes per rule, from the watcher.
    counts: HashMap<String, usize>,
    errors: HashMap<String, String>,
    /// Rules with a process that needs administrator rights to route.
    needs_admin: HashMap<String, String>,
    targets: Arc<Mutex<Vec<Target>>>,
    events: Receiver<Event>,
    icons: HashMap<String, Option<slint::Image>>,
    /// Apps offered in the Add panel, loaded each time it opens.
    catalog: Vec<catalog::Entry>,
    catalog_icons: HashMap<String, slint::Image>,
    catalog_query: String,
    default_if: Option<u32>,
    last_adapters: Vec<AdapterItem>,
    last_rules: Vec<RuleItem>,
    /// Traffic per adapter guid and per rule id.
    adapter_meters: HashMap<String, stats::Meter>,
    app_meters: HashMap<String, stats::Meter>,
    pid_owner: HashMap<u32, String>,
    pid_last: HashMap<u32, (u64, u64)>,
    last_sample: Option<std::time::Instant>,
    /// Per-app traffic is being counted (needs administrator rights).
    per_app: bool,
}

impl State {
    fn rescan(&mut self) {
        if demo() {
            self.all = demo_data::adapters();
            self.shown = self.all.clone();
            self.default_if = Some(1);
            self.counts = [("d1".to_string(), 1), ("d2".to_string(), 4)].into_iter().collect();
            let mk = |rr: u64, tr: u64, tot: u64| stats::Meter { rx_rate: rr, tx_rate: tr, rx_total: tot, tx_total: 0, ..Default::default() };
            self.adapter_meters = [
                ("{DEMO-0001}".to_string(), mk(1_843_000, 96_000, 2_180_000_000)),
                ("{DEMO-0002}".to_string(), mk(12_000, 3_000, 41_000_000)),
                ("{DEMO-0003}".to_string(), mk(6_420_000, 1_210_000, 9_870_000_000)),
            ]
            .into_iter()
            .collect();
            self.app_meters = [
                ("d1".to_string(), mk(6_390_000, 1_190_000, 9_640_000_000)),
                ("d2".to_string(), mk(1_790_000, 88_000, 1_930_000_000)),
            ]
            .into_iter()
            .collect();
            return;
        }
        self.all = adapters::list();
        self.shown = visible(&self.all);
        self.default_if = adapters::default_if_index();
        for r in &self.cfg.rules {
            self.icons.entry(r.path.clone()).or_insert_with(|| {
                shell::exe_icon(&r.path, 64).map(|px| {
                    slint::Image::from_rgba8(slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&px, 64, 64))
                })
            });
        }
        while let Ok(ev) = self.events.try_recv() {
            match ev {
                Event::Counts(c) => self.counts = c,
                Event::Pids(p) => self.pid_owner = p,
                Event::Missed { rule_id, image, admin: true } => {
                    let exe = std::path::Path::new(&image)
                        .file_name()
                        .map(|f| f.to_string_lossy().into_owned())
                        .unwrap_or(image);
                    self.needs_admin.insert(rule_id, exe);
                }
                Event::Missed { .. } => {}
            }
        }
        let targets = self.cfg.rules.iter().map(|r| self.target(r)).collect();
        if let Ok(mut t) = self.targets.lock() {
            *t = targets;
        }
    }

    /// One traffic sample. Called once a second by the poll timer.
    fn sample(&mut self) {
        let now = std::time::Instant::now();
        let secs = self.last_sample.map(|t| (now - t).as_secs_f64()).unwrap_or(1.0);
        self.last_sample = Some(now);
        if demo() {
            return;
        }
        for a in &self.shown {
            if let Some(c) = stats::interface(a.if_index) {
                self.adapter_meters.entry(a.guid.clone()).or_default().sample(c.rx, c.tx, secs);
            }
        }
        if !self.per_app {
            return;
        }
        let now_bytes = stats::per_pid();
        let mut per_rule: HashMap<String, (u64, u64)> = HashMap::new();
        for (pid, &(rx, tx)) in &now_bytes {
            let (lr, lt) = self.pid_last.get(pid).copied().unwrap_or((0, 0));
            if let Some(rule) = self.pid_owner.get(pid) {
                let e = per_rule.entry(rule.clone()).or_default();
                e.0 += rx.saturating_sub(lr);
                e.1 += tx.saturating_sub(lt);
            }
        }
        self.pid_last = now_bytes;
        for r in &self.cfg.rules {
            let (dr, dt) = per_rule.get(&r.id).copied().unwrap_or((0, 0));
            self.app_meters.entry(r.id.clone()).or_default().add(dr, dt, secs);
        }
    }

    fn target(&self, r: &Rule) -> Target {
        Target::new(
            &r.id,
            &r.path,
            &r.extras,
            // Off: still counted, never attached.
            if self.cfg.enabled {
                launch::resolve(r, &self.all).map(|a| a.guid.clone()).unwrap_or_default()
            } else {
                String::new()
            },
            self.cfg.strict,
        )
    }

    fn adapter_items(&self) -> Vec<AdapterItem> {
        self.shown
            .iter()
            .map(|a| AdapterItem {
                guid: a.guid.clone().into(),
                name: a.name.clone().into(),
                kind: a.kind.label().into(),
                glyph: glyph(a.kind).into(),
                address: address(a).into(),
                up: a.usable(),
                is_default: a.usable() && Some(a.if_index) == self.default_if,
                link: stats::interface(a.if_index)
                    .filter(|_| a.usable() && a.has_gateway)
                    .map(|c| stats::link(c.rx_speed.max(c.tx_speed)))
                    .unwrap_or_default()
                    .into(),
                rates: self
                    .adapter_meters
                    .get(&a.guid)
                    .filter(|_| a.usable())
                    .map(|m| format!("\u{2193} {}  \u{2191} {}", stats::rate(m.rx_rate), stats::rate(m.tx_rate)))
                    .unwrap_or_default()
                    .into(),
                total: self
                    .adapter_meters
                    .get(&a.guid)
                    .map(|m| stats::bytes(m.rx_total + m.tx_total))
                    .unwrap_or_default()
                    .into(),
                apps: self
                    .cfg
                    .rules
                    .iter()
                    .filter(|r| launch::resolve(r, &self.all).is_some_and(|x| x.guid == a.guid))
                    .count() as i32,
            })
            .collect()
    }

    fn rule_items(&self) -> (Vec<RuleItem>, Vec<SharedString>) {
        let mut guids = Vec::new();
        let items = self
            .cfg
            .rules
            .iter()
            .map(|r| {
                let resolved = launch::resolve(r, &self.all);
                guids.push(resolved.map(|a| a.guid.clone()).unwrap_or_default().into());
                let (name, detail, g, ok) = match resolved {
                    Some(a) => (a.name.clone(), format!("{}  {}", a.kind.label(), address(a)), glyph(a.kind), true),
                    None => {
                        let label = self
                            .all
                            .iter()
                            .find(|a| a.guid.eq_ignore_ascii_case(&r.adapter_guid))
                            .map(|a| a.name.clone())
                            .unwrap_or_else(|| short_description(&r.adapter_description));
                        (label, "Not connected".to_string(), "", false)
                    }
                };
                RuleItem {
                    extras: includes(&r.extras.iter().map(|x| stem(x)).collect::<Vec<_>>()).into(),
                    id: r.id.clone().into(),
                    name: r.name.clone().into(),
                    path: r.path.clone().into(),
                    letter: r
                        .name
                        .chars()
                        .find(|c| c.is_alphanumeric())
                        .map(|c| c.to_uppercase().to_string())
                        .unwrap_or_else(|| "?".into())
                        .into(),
                    icon: self.icons.get(&r.path).cloned().flatten().unwrap_or_default(),
                    has_icon: self.icons.get(&r.path).is_some_and(|i| i.is_some()),
                    adapter_name: name.into(),
                    adapter_detail: detail.into(),
                    adapter_glyph: g.into(),
                    adapter_ok: ok,
                    running: self.counts.get(&r.id).is_some_and(|&n| n > 0),
                    usage: self
                        .app_meters
                        .get(&r.id)
                        .filter(|m| self.per_app && (m.rx_total + m.tx_total > 0))
                        .map(|m| {
                            format!(
                                "\u{2193} {}   \u{2191} {}   {} used so far",
                                stats::rate(m.rx_rate),
                                stats::rate(m.tx_rate),
                                stats::bytes(m.rx_total + m.tx_total)
                            )
                        })
                        .unwrap_or_default()
                        .into(),
                    error: self
                        .errors
                        .get(&r.id)
                        .cloned()
                        .or_else(|| {
                            self.needs_admin.get(&r.id).map(|exe| {
                                format!("{exe} runs as administrator and is not routed. Run SplitWire7 as administrator to catch it too.")
                            })
                        })
                        .unwrap_or_default()
                        .into(),
                }
            })
            .collect();
        (items, guids)
    }
}

fn short_description(d: &str) -> String {
    if d.is_empty() {
        "Unknown adapter".into()
    } else {
        d.chars().take(40).collect()
    }
}

/// Add a rule for `path` unless it is already listed. Returns its name.
fn add_rule(st: &mut State, path: String, name: String, args: String, extras: Vec<String>) -> Option<String> {
    if st.cfg.rules.iter().any(|r| r.path.eq_ignore_ascii_case(&path)) {
        return None;
    }
    // Default to a tether if one is connected, since that is the usual
    // reason to be here.
    let pick = st
        .shown
        .iter()
        .find(|a| a.usable() && a.kind == Kind::UsbTether)
        .or_else(|| st.shown.iter().find(|a| a.usable()))
        .cloned();
    st.cfg.rules.push(Rule {
        id: config::new_id(),
        name: name.clone(),
        path,
        args,
        extras,
        adapter_guid: pick.as_ref().map(|a| a.guid.clone()).unwrap_or_default(),
        adapter_description: pick.as_ref().map(|a| a.description.clone()).unwrap_or_default(),
    });
    Some(name)
}

/// "Includes BraveUpdate, Brave Elevation Service and 2 more".
fn includes(names: &[String]) -> String {
    let mut uniq: Vec<&str> = Vec::new();
    for n in names {
        if !uniq.iter().any(|u| u.eq_ignore_ascii_case(n)) {
            uniq.push(n);
        }
    }
    match uniq.len() {
        0 => String::new(),
        1 => format!("Includes {}", uniq[0]),
        2 => format!("Includes {} and {}", uniq[0], uniq[1]),
        3 => format!("Includes {}, {} and {}", uniq[0], uniq[1], uniq[2]),
        n => format!("Includes {}, {} and {} more", uniq[0], uniq[1], n - 2),
    }
}

fn stem(p: &str) -> String {
    std::path::Path::new(p).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Rows for the Add panel: section headers plus matching apps.
fn catalog_items(st: &State) -> Vec<CatalogItem> {
    let q = st.catalog_query.trim().to_lowercase();
    let matches = |e: &&catalog::Entry| {
        q.is_empty() || e.name.to_lowercase().contains(&q) || e.path.to_lowercase().contains(&q)
    };
    let row = |e: &catalog::Entry| CatalogItem {
        header: "".into(),
        name: e.name.clone().into(),
        path: e.path.clone().into(),
        icon: st.catalog_icons.get(&e.path).cloned().unwrap_or_default(),
        has_icon: st.catalog_icons.contains_key(&e.path),
        added: st.cfg.rules.iter().any(|r| r.path.eq_ignore_ascii_case(&e.path)),
        extras: includes(&e.extras.iter().map(|x| x.name.clone()).collect::<Vec<_>>()).into(),
    };
    let header = |t: &str| CatalogItem { header: t.into(), ..Default::default() };
    let mut out = Vec::new();
    let live: Vec<_> = st.catalog.iter().filter(|e| e.live).filter(matches).collect();
    let installed: Vec<_> = st.catalog.iter().filter(|e| !e.live).filter(matches).collect();
    if !live.is_empty() {
        out.push(header("Using the network now"));
        out.extend(live.into_iter().map(row));
    }
    if !installed.is_empty() {
        out.push(header("Installed"));
        out.extend(installed.into_iter().map(row));
    }
    out
}

/// Push state into the window, only touching models that changed so an open
/// adapter menu is not torn down by the periodic refresh.
fn sync(ui: &AppWindow, st: &mut State) {
    let adapters = st.adapter_items();
    if adapters != st.last_adapters {
        ui.set_adapters(ModelRc::new(VecModel::from(adapters.clone())));
        st.last_adapters = adapters;
    }
    let (rules, guids) = st.rule_items();
    if rules != st.last_rules {
        ui.set_rules(ModelRc::new(VecModel::from(rules.clone())));
        ui.set_rule_guids(ModelRc::new(VecModel::from(guids)));
        st.last_rules = rules;
    }
}

fn notify(ui: &AppWindow, text: &str, error: bool) {
    ui.set_notice(text.into());
    ui.set_notice_is_error(error);
    let weak = ui.as_weak();
    let shown = text.to_string();
    slint::Timer::single_shot(Duration::from_secs(6), move || {
        if let Some(ui) = weak.upgrade() {
            if ui.get_notice() == shown.as_str() {
                ui.set_notice("".into());
            }
        }
    });
}

fn hwnd(ui: &AppWindow) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = ui.window().window_handle();
    let wh = handle.window_handle().ok()?;
    match wh.as_raw() {
        RawWindowHandle::Win32(w) => Some(w.hwnd.get()),
        _ => None,
    }
}

/// `SW7_DEMO=1`: made-up adapters and apps for screenshots. Nothing from
/// this PC is read or shown, and nothing is saved or routed.
fn demo() -> bool {
    std::env::var("SW7_DEMO").is_ok_and(|v| v == "1")
}

mod demo_data {
    use super::*;
    use std::net::Ipv4Addr;

    pub fn adapters() -> Vec<Adapter> {
        let a = |guid: &str, name: &str, desc: &str, kind: Kind, idx: u32, ip: [u8; 4]| Adapter {
            guid: guid.into(),
            name: name.into(),
            description: desc.into(),
            kind,
            if_index: idx,
            up: true,
            has_gateway: true,
            ipv4: Some(Ipv4Addr::from(ip)),
            ipv6: None,
        };
        vec![
            a("{DEMO-0001}", "Ethernet", "Gigabit Ethernet", Kind::Ethernet, 1, [192, 168, 1, 20]),
            a("{DEMO-0002}", "Wi-Fi", "Wireless adapter", Kind::WiFi, 2, [192, 168, 1, 34]),
            a("{DEMO-0003}", "Phone (USB)", "Remote NDIS based Internet Sharing Device", Kind::UsbTether, 3, [192, 168, 42, 129]),
        ]
    }

    pub fn config() -> Config {
        let r = |id: &str, name: &str, path: &str, guid: &str| Rule {
            id: id.into(),
            name: name.into(),
            path: path.into(),
            args: String::new(),
            adapter_guid: guid.into(),
            adapter_description: String::new(),
            extras: Vec::new(),
        };
        let mut c = Config::default();
        c.tray_hint_shown = true;
        c.rules = vec![
            r("d1", "qBittorrent", "C:\\Program Files\\qBittorrent\\qbittorrent.exe", "{DEMO-0003}"),
            r("d2", "Firefox", "C:\\Program Files\\Mozilla Firefox\\firefox.exe", "{DEMO-0001}"),
            r("d3", "Thunderbird", "C:\\Program Files\\Mozilla Thunderbird\\thunderbird.exe", "{DEMO-0002}"),
        ];
        c
    }
}

fn save(ui: &AppWindow, cfg: &Config) {
    if demo() {
        return;
    }
    if let Err(e) = cfg.save() {
        notify(ui, &format!("Could not save settings: {e}"), true);
    }
}

fn run_gui(start_hidden: bool) -> Result<(), slint::PlatformError> {
    shell::init_com();
    let ui = AppWindow::new()?;

    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    if !std::path::Path::new(&windir).join("Fonts").join("SegoeIcons.ttf").exists() {
        ui.global::<Theme>().set_icons("Segoe MDL2 Assets".into());
    }

    let cfg = if demo() { demo_data::config() } else { Config::load() };
    ui.set_strict(cfg.strict);
    ui.set_enabled(cfg.enabled);
    tray::set_paused_signal(!cfg.enabled);
    let targets = Arc::new(Mutex::new(Vec::new()));
    let (tx, events) = std::sync::mpsc::channel();
    if !demo() {
        watch::spawn(targets.clone(), launch::home(), tx);
    }
    let state = Rc::new(RefCell::new(State {
        cfg,
        all: Vec::new(),
        shown: Vec::new(),
        counts: HashMap::new(),
        errors: HashMap::new(),
        needs_admin: HashMap::new(),
        targets,
        events,
        icons: HashMap::new(),
        default_if: None,
        catalog: Vec::new(),
        catalog_icons: HashMap::new(),
        catalog_query: String::new(),
        last_adapters: Vec::new(),
        last_rules: Vec::new(),
        adapter_meters: HashMap::new(),
        app_meters: HashMap::new(),
        pid_owner: HashMap::new(),
        pid_last: HashMap::new(),
        last_sample: None,
        per_app: if demo() { true } else { stats::start() },
    }));
    ui.set_per_app(state.borrow().per_app);
    ui.on_restart_admin({
        move || {
            if stats::relaunch_as_admin() {
                tray::remove();
                let _ = slint::quit_event_loop();
            }
        }
    });
    {
        let mut st = state.borrow_mut();
        st.rescan();
        sync(&ui, &mut st);
    }

    // The Add panel: list loads on a worker thread, results come back
    // through a channel that a short timer drains while loading.
    let (cat_tx, cat_rx) = std::sync::mpsc::channel::<Vec<catalog::Entry>>();
    let cat_rx = Rc::new(cat_rx);
    let cat_timer = Rc::new(slint::Timer::default());

    ui.on_open_add({
        let (weak, state, timer, rx) = (ui.as_weak(), state.clone(), cat_timer.clone(), cat_rx.clone());
        move || {
            let Some(ui) = weak.upgrade() else { return };
            {
                let mut st = state.borrow_mut();
                st.catalog.clear();
                st.catalog_query.clear();
            }
            ui.set_catalog(ModelRc::new(VecModel::from(Vec::<CatalogItem>::new())));
            ui.set_catalog_loading(true);
            ui.set_sheet_open(true);
            let tx = cat_tx.clone();
            std::thread::spawn(move || {
                shell::init_com();
                let _ = tx.send(if demo() { Vec::new() } else { catalog::collect() });
            });
            let (weak, state, rx) = (weak.clone(), state.clone(), rx.clone());
            timer.start(slint::TimerMode::Repeated, Duration::from_millis(60), move || {
                let Ok(list) = rx.try_recv() else { return };
                let Some(ui) = weak.upgrade() else { return };
                let mut st = state.borrow_mut();
                for e in &list {
                    if let Some(px) = &e.icon {
                        st.catalog_icons.entry(e.path.clone()).or_insert_with(|| {
                            slint::Image::from_rgba8(slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                                px,
                                catalog::ICON,
                                catalog::ICON,
                            ))
                        });
                    }
                }
                st.catalog = list;
                ui.set_catalog_loading(false);
                ui.set_catalog(ModelRc::new(VecModel::from(catalog_items(&st))));
            });
        }
    });

    ui.on_search({
        let (weak, state) = (ui.as_weak(), state.clone());
        move |q| {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.catalog_query = q.to_string();
            ui.set_catalog(ModelRc::new(VecModel::from(catalog_items(&st))));
        }
    });

    ui.on_pick({
        let (weak, state) = (ui.as_weak(), state.clone());
        move |path| {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let (name, args, extras) = st
                .catalog
                .iter()
                .find(|e| e.path == path.as_str())
                .map(|e| (e.name.clone(), e.args.clone(), e.extras.iter().map(|x| x.path.clone()).collect()))
                .unwrap_or_else(|| (shell::app_name(&path), String::new(), Vec::new()));
            if let Some(added) = add_rule(&mut st, path.to_string(), name, args, extras) {
                save(&ui, &st.cfg);
                st.rescan();
                sync(&ui, &mut st);
                notify(&ui, &format!("Added {added}."), false);
            }
            ui.set_catalog(ModelRc::new(VecModel::from(catalog_items(&st))));
        }
    });

    ui.on_browse({
        let (weak, state) = (ui.as_weak(), state.clone());
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let Some(path) = shell::pick_exe(hwnd(&ui)) else { return };
            let mut st = state.borrow_mut();
            let name = shell::app_name(&path);
            match add_rule(&mut st, path, name, String::new(), Vec::new()) {
                Some(added) => {
                    save(&ui, &st.cfg);
                    st.rescan();
                    sync(&ui, &mut st);
                    notify(&ui, &format!("Added {added}."), false);
                    ui.set_sheet_open(false);
                }
                None => notify(&ui, "That app is already in the list.", false),
            }
        }
    });

    ui.on_choose_adapter({
        let (weak, state) = (ui.as_weak(), state.clone());
        move |id, index| {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some(a) = st.shown.get(index as usize).cloned() else { return };
            let running = st.counts.get(id.as_str()).is_some_and(|&n| n > 0);
            if let Some(r) = st.cfg.rules.iter_mut().find(|r| r.id == id.as_str()) {
                r.adapter_guid = a.guid.clone();
                r.adapter_description = a.description.clone();
                let name = r.name.clone();
                st.errors.remove(id.as_str());
                save(&ui, &st.cfg);
                if running {
                    notify(&ui, &format!("Restart {name} to switch it to {}.", a.name), false);
                }
            }
            sync(&ui, &mut st);
        }
    });

    ui.on_launch({
        let (weak, state) = (ui.as_weak(), state.clone());
        move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some(rule) = st.cfg.rule(id.as_str()).cloned() else { return };
            // A copy that is already open would take the request, so route it first.
            watch::attach_now(&st.target(&rule), &launch::home());
            match launch::launch(&rule, st.cfg.strict) {
                Ok(_) => {
                    st.errors.remove(&rule.id);
                    let via = launch::resolve(&rule, &st.all).map(|a| a.name.clone()).unwrap_or_default();
                    notify(&ui, &format!("Started {} on {via}.", rule.name), false);
                }
                Err(e) => {
                    st.errors.insert(rule.id.clone(), e);
                }
            }
            sync(&ui, &mut st);
        }
    });

    ui.on_remove({
        let (weak, state) = (ui.as_weak(), state.clone());
        move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.cfg.rules.retain(|r| r.id != id.as_str());
            st.errors.remove(id.as_str());
            st.needs_admin.remove(id.as_str());
            save(&ui, &st.cfg);
            sync(&ui, &mut st);
        }
    });

    ui.on_shortcut({
        let (weak, state) = (ui.as_weak(), state.clone());
        move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let st = state.borrow();
            let Some(rule) = st.cfg.rule(id.as_str()) else { return };
            let via = launch::resolve(rule, &st.all)
                .map(|a| a.name.clone())
                .unwrap_or_else(|| short_description(&rule.adapter_description));
            match shell::create_shortcut(&rule.name, &rule.id, &rule.path, &via) {
                Ok(file) => notify(&ui, &format!("Added \"{file}\" to the desktop."), false),
                Err(e) => notify(&ui, &format!("Could not create the shortcut: {e}"), true),
            }
        }
    });

    ui.on_reveal({
        let state = state.clone();
        move |id| {
            if let Some(r) = state.borrow().cfg.rule(id.as_str()) {
                shell::reveal(&r.path);
            }
        }
    });

    // Master switch, shared by the window and the tray menu.
    let set_enabled: Rc<dyn Fn(bool)> = Rc::new({
        let (weak, state) = (ui.as_weak(), state.clone());
        move |on| {
            let Some(ui) = weak.upgrade() else { return };
            let Ok(mut st) = state.try_borrow_mut() else { return };
            st.cfg.enabled = on;
            save(&ui, &st.cfg);
            tray::set_paused_signal(!on);
            tray::set_on(on);
            ui.set_enabled(on);
            st.rescan();
            sync(&ui, &mut st);
            notify(
                &ui,
                if on { "SplitWire7 is on. Apps use their chosen connections." } else { "SplitWire7 is off. Every app uses the Windows default." },
                false,
            );
        }
    });
    ui.on_enabled_changed({
        let set_enabled = set_enabled.clone();
        move |on| set_enabled(on)
    });

    ui.on_strict_changed({
        let (weak, state) = (ui.as_weak(), state.clone());
        move |v| {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.cfg.strict = v;
            save(&ui, &st.cfg);
            notify(
                &ui,
                if v { "Apps will lose connection rather than switch adapters." } else { "Apps may fall back to another adapter if theirs drops." },
                false,
            );
        }
    });

    // Adapters come and go (a phone being plugged in), and apps exit.
    let poll = slint::Timer::default();
    poll.start(slint::TimerMode::Repeated, Duration::from_secs(1), {
        let (weak, state) = (ui.as_weak(), state.clone());
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.rescan();
            st.sample();
            sync(&ui, &mut st);
        }
    });

    // Tray: close and minimize hide the window, the tray menu quits.
    let main_hwnd = Rc::new(Cell::new(0isize));
    let needs_centering = Rc::new(Cell::new(start_hidden));
    tray::refresh_autostart();
    let initially_on = state.borrow().cfg.enabled;
    tray::create({
        let (weak, state, main_hwnd, needs_centering) =
            (ui.as_weak(), state.clone(), main_hwnd.clone(), needs_centering.clone());
        move |action| match action {
            tray::Action::Open => {
                let h = main_hwnd.get();
                if h == 0 {
                    return;
                }
                if needs_centering.replace(false) {
                    if let Some(ui) = weak.upgrade() {
                        let size = ui.window().size();
                        let (sw, sh) = shell::screen_size();
                        ui.window().set_position(slint::PhysicalPosition::new(
                            (sw - size.width as i32) / 2,
                            (sh - size.height as i32) / 2,
                        ));
                    }
                }
                tray::show_main(h);
            }
            tray::Action::Quit => {
                tray::remove();
                stats::stop();
                let _ = slint::quit_event_loop();
            }
            tray::Action::ToggleRouting => set_enabled(!tray::is_on()),
            tray::Action::ToggleAutostart => tray::set_autostart(!tray::autostart_enabled()),
            tray::Action::Hidden => {
                let Ok(mut st) = state.try_borrow_mut() else { return };
                if !st.cfg.tray_hint_shown {
                    st.cfg.tray_hint_shown = true;
                    let _ = st.cfg.save();
                    tray::balloon(
                        "SplitWire7 is still running",
                        "Your apps stay routed. Right-click this icon to quit.",
                    );
                }
            }
        }
    });

    tray::set_on(initially_on);
    if start_hidden {
        // Started at login: create the window off screen, then hide it.
        ui.window().set_position(slint::PhysicalPosition::new(-32000, -32000));
    }
    ui.show()?;
    slint::Timer::single_shot(Duration::from_millis(30), {
        let (weak, main_hwnd) = (ui.as_weak(), main_hwnd.clone());
        move || {
            if let Some(h) = weak.upgrade().as_ref().and_then(hwnd) {
                shell::style_title_bar(h, BG);
                tray::hide_on_close(h);
                main_hwnd.set(h);
            }
        }
    });
    // Slint makes the window visible once its first frame is drawn, so in
    // tray mode keep hiding it until the user opens it from the tray.
    let keep_hidden = slint::Timer::default();
    if start_hidden {
        let (main_hwnd, needs_centering) = (main_hwnd.clone(), needs_centering.clone());
        let ticks = Cell::new(0u32);
        keep_hidden.start(slint::TimerMode::Repeated, Duration::from_millis(50), move || {
            let h = main_hwnd.get();
            if h != 0 && needs_centering.get() && ticks.get() < 100 {
                tray::hide_main(h);
            }
            ticks.set(ticks.get() + 1);
        });
    }
    slint::run_event_loop_until_quit()?;
    tray::remove();
    stats::stop();
    Ok(())
}

/// `--launch <id>` from a desktop shortcut: start one rule, no window.
fn run_shortcut(id: &str) -> i32 {
    shell::init_com();
    let cfg = Config::load();
    let Some(rule) = cfg.rule(id) else {
        shell::message("SplitWire7", "This shortcut points to an app that was removed from SplitWire7.");
        return 2;
    };
    let all = adapters::list();
    let target = Target::new(
        &rule.id,
        &rule.path,
        &rule.extras,
        launch::resolve(rule, &all).map(|a| a.guid.clone()).unwrap_or_default(),
        cfg.strict,
    );
    watch::attach_now(&target, &launch::home());
    match launch::launch(rule, cfg.strict) {
        Ok(_) => 0,
        Err(e) => {
            shell::message("SplitWire7", &format!("{} was not started.\n\n{e}", rule.name));
            1
        }
    }
}

/// `--list` prints adapters; `--run <adapter> <exe> [args]` starts any
/// program routed and waits for it, returning its exit code.
fn run_cli(args: &[String]) -> i32 {
    shell::attach_console();
    match args.first().map(String::as_str) {
        Some("--list") => {
            for a in adapters::list() {
                println!(
                    "{:<40} {:<12} {:<6} {:<16} {}",
                    a.guid,
                    a.kind.label(),
                    if a.up { "up" } else { "down" },
                    a.ipv4.map(|x| x.to_string()).unwrap_or_default(),
                    a.name
                );
            }
            0
        }
        Some("--attach") if args.len() == 3 => {
            let Some(a) = adapters::list()
                .into_iter()
                .find(|a| a.guid.eq_ignore_ascii_case(&args[1]) || a.name.eq_ignore_ascii_case(&args[1]))
            else {
                eprintln!("No adapter named {}. Try --list.", args[1]);
                return 2;
            };
            let Ok(pid) = args[2].parse::<u32>() else { return 2 };
            match watch::attach(pid, &a.guid, true, &launch::home()) {
                Ok(()) => 0,
                Err((e, _)) => {
                    eprintln!("{e}");
                    1
                }
            }
        }
        Some("--catalog") => {
            shell::init_com();
            for e in catalog::collect() {
                println!("{} {}  [{}]", if e.live { "*" } else { " " }, e.name, e.path);
                for x in &e.extras {
                    println!("      + {}  [{}]", x.name, x.path);
                }
            }
            0
        }
        Some("--run") if args.len() >= 3 => {
            let all = adapters::list();
            let want = &args[1];
            let Some(a) = all
                .iter()
                .find(|a| a.guid.eq_ignore_ascii_case(want) || a.name.eq_ignore_ascii_case(want))
            else {
                eprintln!("No adapter named {want}. Try --list.");
                return 2;
            };
            let rule = Rule {
                id: String::new(),
                name: args[2].clone(),
                path: args[2].clone(),
                args: args[3..]
                    .iter()
                    .map(|s| if s.contains(' ') { format!("\"{s}\"") } else { s.clone() })
                    .collect::<Vec<_>>()
                    .join(" "),
                adapter_guid: a.guid.clone(),
                adapter_description: a.description.clone(),
                extras: Vec::new(),
            };
            match launch::launch(&rule, true) {
                Ok(p) => {
                    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
                    let mut code = 0u32;
                    unsafe {
                        WaitForSingleObject(p.process, INFINITE);
                        GetExitCodeProcess(p.process, &mut code);
                    }
                    code as i32
                }
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            }
        }
        _ => {
            eprintln!("Usage: SplitWire7 [--list | --run <adapter> <exe> [args] | --attach <adapter> <pid> | --catalog | --launch <id> | --tray | --quit]");
            2
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        None | Some("--tray") | Some("--restarted") => match tray::claim_single_instance(args.first().is_some_and(|a| a == "--restarted")) {
            false => 0, // the running copy shows its window instead
            true => match run_gui(args.first().is_some_and(|a| a == "--tray")) {
                Ok(()) => 0,
                Err(e) => {
                    shell::message("SplitWire7", &format!("The window could not open: {e}"));
                    1
                }
            },
        },
        Some("--launch") if args.len() == 2 => run_shortcut(&args[1]),
        Some("--quit") => {
            // Wait until it is gone so files can be replaced.
            if tray::quit_running() {
                for _ in 0..50 {
                    std::thread::sleep(Duration::from_millis(100));
                    if tray::claim_single_instance_probe() {
                        break;
                    }
                }
            }
            0
        }
        Some(_) => run_cli(&args),
    };
    std::process::exit(code);
}
