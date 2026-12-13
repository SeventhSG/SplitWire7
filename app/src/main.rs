#![windows_subsystem = "windows"]

mod config;
mod launch;
mod shell;
mod watch;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sw7_common::adapters::{self, Adapter, Kind};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use config::{Config, Rule};
use watch::{Event, Scope, Target};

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
    default_if: Option<u32>,
    last_adapters: Vec<AdapterItem>,
    last_rules: Vec<RuleItem>,
}

impl State {
    fn rescan(&mut self) {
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

    fn target(&self, r: &Rule) -> Target {
        Target {
            rule_id: r.id.clone(),
            scope: Scope::for_exe(&r.path),
            guid: launch::resolve(r, &self.all).map(|a| a.guid.clone()).unwrap_or_default(),
            strict: self.cfg.strict,
        }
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

fn save(ui: &AppWindow, cfg: &Config) {
    if let Err(e) = cfg.save() {
        notify(ui, &format!("Could not save settings: {e}"), true);
    }
}

fn run_gui() -> Result<(), slint::PlatformError> {
    shell::init_com();
    let ui = AppWindow::new()?;

    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    if !std::path::Path::new(&windir).join("Fonts").join("SegoeIcons.ttf").exists() {
        ui.global::<Theme>().set_icons("Segoe MDL2 Assets".into());
    }

    let cfg = Config::load();
    ui.set_strict(cfg.strict);
    let targets = Arc::new(Mutex::new(Vec::new()));
    let (tx, events) = std::sync::mpsc::channel();
    watch::spawn(targets.clone(), launch::home(), tx);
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
        last_adapters: Vec::new(),
        last_rules: Vec::new(),
    }));
    {
        let mut st = state.borrow_mut();
        st.rescan();
        sync(&ui, &mut st);
    }

    ui.on_add_app({
        let (weak, state) = (ui.as_weak(), state.clone());
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let Some(path) = shell::pick_exe(hwnd(&ui)) else { return };
            let mut st = state.borrow_mut();
            if st.cfg.rules.iter().any(|r| r.path.eq_ignore_ascii_case(&path)) {
                notify(&ui, "That app is already in the list.", false);
                return;
            }
            // Default to a tether if one is connected, since that is the
            // usual reason to be here.
            let pick = st
                .shown
                .iter()
                .find(|a| a.usable() && a.kind == Kind::UsbTether)
                .or_else(|| st.shown.iter().find(|a| a.usable()))
                .cloned();
            let name = shell::app_name(&path);
            st.cfg.rules.push(Rule {
                id: config::new_id(),
                name: name.clone(),
                path,
                args: String::new(),
                adapter_guid: pick.as_ref().map(|a| a.guid.clone()).unwrap_or_default(),
                adapter_description: pick.as_ref().map(|a| a.description.clone()).unwrap_or_default(),
            });
            save(&ui, &st.cfg);
            sync(&ui, &mut st);
            notify(&ui, &format!("Added {name}."), false);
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
            sync(&ui, &mut st);
        }
    });

    ui.show()?;
    ui.window().set_size(slint::LogicalSize::new(1060.0, 680.0));
    slint::Timer::single_shot(Duration::from_millis(30), {
        let weak = ui.as_weak();
        move || {
            if let Some(h) = weak.upgrade().as_ref().and_then(hwnd) {
                shell::style_title_bar(h, BG);
            }
        }
    });
    slint::run_event_loop()?;
    ui.hide()?;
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
    let target = Target {
        rule_id: rule.id.clone(),
        scope: Scope::for_exe(&rule.path),
        guid: launch::resolve(rule, &all).map(|a| a.guid.clone()).unwrap_or_default(),
        strict: cfg.strict,
    };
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
            eprintln!("Usage: SplitWire7 [--list | --run <adapter> <exe> [args] | --attach <adapter> <pid> | --launch <id>]");
            2
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        None => match run_gui() {
            Ok(()) => 0,
            Err(e) => {
                shell::message("SplitWire7", &format!("The window could not open: {e}"));
                1
            }
        },
        Some("--launch") if args.len() == 2 => run_shortcut(&args[1]),
        Some(_) => run_cli(&args),
    };
    std::process::exit(code);
}
