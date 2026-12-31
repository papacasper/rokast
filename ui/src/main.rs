//! rokast desktop UI (GTK4). A thin front end over `scripts/rokast`: it lists TVs with
//! `rokast list --json`, runs `rokast start <tv>` as a child process and follows its
//! `status: <state> [detail]` lines. All networking stays in the CLI, so both behave identically.
#![allow(deprecated)] // CssProvider::load_from_data / style_context_add_provider_for_display (kept for GTK 4.6)

mod autostart;
mod config;
mod delay;
mod monitors;
mod fit;
mod keep;
use fit::row;
mod mac;
mod report;
mod shared;
mod sound;
mod tools;
mod tray;
mod update;

use config::{load_prefs, rokast_cmd, rokast_script, save_prefs, update_prefs, Prefs};
use shared::{BITRATES, RES};

use gtk::prelude::*;
use gtk::{gio, glib};
use serde::Deserialize;
use std::cell::RefCell;
use std::io::{BufRead, BufReader};
use std::process::Stdio;
use std::rc::Rc;

const APP_ID: &str = "io.github.papacasper.rokast";
const CSS: &str = "
.status-title { font-size: 20pt; font-weight: 800; }
.status-detail { opacity: 0.75; }
.big-button { font-size: 14pt; font-weight: 700; padding: 10px 0; }
.log { font-family: monospace; font-size: 9pt; }
.update-banner { font-weight: 600; }
";

#[derive(Deserialize, Clone)]
struct Tv {
    name: String,
    ip: String,
    model: String,
    #[serde(default)]
    wifi_mac: String,
}

/// Where people can chip in. A plain link: nothing in rokast is gated behind it.
const KOFI: &str = "https://ko-fi.com/papacasper";

/// Shown under a failure: what to send along when asking for help.
const HELP: &str = "Open Help & tools and press Check my computer. Still stuck? Press Report, next to Details, and \
                    attach what it saves to a new issue at github.com/papacasper/rokast/issues.";

enum Ev {
    Tvs(Result<Vec<Tv>, String>),
    DefaultName(String),
    Line(String),
    Exit(i32),
    Report(String),
}

struct Ui {
    window: gtk::ApplicationWindow,
    tv_model: gtk::StringList,
    tv_drop: gtk::DropDown,
    monitor: monitors::Picker,
    refresh: gtk::Button,
    res_drop: gtk::DropDown,
    rate_drop: gtk::DropDown,
    sound: sound::Picker,
    screen: fit::Screen,
    name: gtk::Entry,
    mac: gtk::Entry,
    title: gtk::Label,
    detail: gtk::Label,
    spinner: gtk::Spinner,
    button: gtk::Button,
    report: gtk::Button,
    log: gtk::TextView,
    tray: Option<ksni::blocking::Handle<tray::Tray>>,
}

#[derive(Default)]
struct State {
    tvs: Vec<Tv>,
    child: Option<i32>,
    stopping: bool,
    confirm: Option<gtk::Window>, // "Keep this screen?"
    quit_after: bool,
    /// A report or a Help & tools command is running: no mirror may start under it.
    busy: tools::Busy,
    last_error: Option<String>,
    /// The settings the window was filled with (or last started with), to tell what was changed in the app.
    loaded: Prefs,
    /// The MAC the TV list was last searched with, to search again only when it changes.
    scanned_mac: Option<String>,
}

fn build(app: &gtk::Application) {
    let provider = gtk::CssProvider::new();
    provider.load_from_data(CSS);
    gtk::style_context_add_provider_for_display(
        &gtk::gdk::Display::default().expect("display"),
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );

    let window = gtk::ApplicationWindow::builder().application(app).title("rokast").default_width(440).build();
    let header = gtk::HeaderBar::new();
    window.set_titlebar(Some(&header));
    let refresh = gtk::Button::from_icon_name("view-refresh-symbolic");
    refresh.set_tooltip_text(Some("Search for TVs again"));
    header.pack_start(&refresh);
    let help = gtk::Button::with_label("Help & tools");
    header.pack_start(&help);

    let root = gtk::Box::new(gtk::Orientation::Vertical, 14);
    root.set_margin_top(18);
    root.set_margin_bottom(18);
    root.set_margin_start(18);
    root.set_margin_end(18);

    // Status
    let status = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let spinner = gtk::Spinner::new();
    spinner.set_size_request(28, 28);
    let texts = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let title = gtk::Label::new(Some("Ready"));
    title.add_css_class("status-title");
    title.set_xalign(0.0);
    let detail = gtk::Label::new(Some("Searching for TVs on your network…"));
    detail.add_css_class("status-detail");
    detail.set_xalign(0.0);
    detail.set_wrap(true);
    texts.append(&title);
    texts.append(&detail);
    status.append(&spinner);
    status.append(&texts);
    root.append(&status);

    // Controls
    let tv_model = gtk::StringList::new(&[]);
    let tv_drop = gtk::DropDown::new(Some(tv_model.clone()), None::<gtk::Expression>);
    tv_drop.set_hexpand(true);
    let prefs = load_prefs();
    let mut res_names: Vec<String> = RES.iter().map(|r| r.0.to_string()).collect();
    if !prefs.custom_res.is_empty() {
        res_names.push("From rokast.conf".into());
    }
    let res_drop = gtk::DropDown::from_strings(&res_names.iter().map(String::as_str).collect::<Vec<_>>());
    let rate_drop = gtk::DropDown::from_strings(&BITRATES.map(|b| b.trim_end_matches('M')).map(|b| match b {
        "2" => "2 Mbit/s (least delay)",
        "3" => "3 Mbit/s (weak Wi-Fi)",
        "4" => "4 Mbit/s",
        "5" => "5 Mbit/s",
        "6" => "6 Mbit/s",
        "8" => "8 Mbit/s",
        "12" => "12 Mbit/s",
        _ => "20 Mbit/s (sharpest)",
    }));
    if let (false, Some(list)) = (prefs.custom_rate.is_empty(), rate_drop.model().and_downcast::<gtk::StringList>()) {
        list.append(&format!("{} (rokast.conf)", prefs.custom_rate));
    }
    let name = gtk::Entry::new();
    name.set_max_length(32); // Wi-Fi Direct device-name limit (bytes; the CLI trims multi-byte names further)
    name.set_width_chars(18);
    name.set_tooltip_text(Some("What the TV calls this computer in its screen-mirroring prompt and device list"));

    let mac = gtk::Entry::new();
    mac.set_width_chars(18);
    mac.set_max_length(17);
    mac.set_placeholder_text(Some("only if the TV is not listed"));
    mac.set_tooltip_text(Some(
        "For a TV that is not on this network: its Wi-Fi MAC address, from the TV under Settings > Network > About, \
         \"Wireless MAC address\" (like 4c:50:dd:21:8b:c4). rokast then finds it over Wi-Fi Direct.",
    ));

    let monitor = monitors::Picker::new(row, prefs.monitor.clone());
    let sound = sound::Picker::new(sound::from_prefs(&prefs.sound, prefs.audio));
    let screen = fit::Screen::new(&prefs);
    let boot = fit::switch(autostart::enabled(), "Open rokast as a tray icon (no window) when you log in");

    let frame = gtk::Frame::new(None);
    let form = gtk::Box::new(gtk::Orientation::Vertical, 10);
    form.set_margin_top(12);
    form.set_margin_bottom(12);
    form.set_margin_start(12);
    form.set_margin_end(12);
    form.append(&row("TV", &tv_drop));
    form.append(&row("TV's Wi-Fi MAC", &mac));
    form.append(&monitor.row);
    form.append(&row("Name on TV", &name));
    form.append(&row("Quality", &res_drop));
    form.append(&row("Bitrate", &rate_drop));
    form.append(&row("Sound", &sound.drop));
    screen.rows(&form, row);
    form.append(&row("Start with my computer, in the tray", &boot));
    frame.set_child(Some(&form));
    root.append(&frame);

    let button = gtk::Button::with_label("Start mirroring");
    button.add_css_class("big-button");
    button.add_css_class("suggested-action");
    button.set_sensitive(false);
    root.append(&button);

    // Log
    let log = gtk::TextView::new();
    log.set_editable(false);
    log.set_cursor_visible(false);
    log.set_wrap_mode(gtk::WrapMode::WordChar);
    log.add_css_class("log");
    let scroll = gtk::ScrolledWindow::builder().child(&log).min_content_height(160).vexpand(true).build();
    let expander = gtk::Expander::new(Some("Details"));
    expander.set_child(Some(&scroll));
    expander.set_hexpand(true);
    let report = gtk::Button::with_label("Report");
    report.set_valign(gtk::Align::Start);
    report.set_tooltip_text(Some("Check this computer and save a report for a bug (stop mirroring first)"));
    let details = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    details.append(&expander);
    details.append(&report);
    root.append(&details);
    // Free and unlocked: this is only a way to say thanks. Opens in the browser, never inside the app.
    let kofi = gtk::LinkButton::with_label(KOFI, "Enjoying rokast? Buy me a coffee on Ko-fi");
    kofi.add_css_class("dim-label");
    kofi.set_halign(gtk::Align::Center);
    kofi.set_tooltip_text(Some(KOFI));
    root.append(&kofi);
    window.set_child(Some(&root));

    if prefs.width > 0 && prefs.height > 0 {
        window.set_default_size(prefs.width, prefs.height);
    }
    expander.set_expanded(prefs.details);
    let win = window.clone();
    expander.connect_expanded_notify(move |e| {
        update_prefs(|p| p.details = e.is_expanded());
        if !e.is_expanded() {
            win.set_default_size(win.width(), -1); // closing Details gives the log's height back
        }
    });
    res_drop.set_selected(prefs.res);
    rate_drop.set_selected(prefs.bitrate);
    name.set_text(&prefs.name);
    mac.set_text(&prefs.tv_mac);

    // Tray icon; None when the desktop has no StatusNotifier host (then closing the window quits, as before).
    let (tray, tray_rx) = tray::spawn();
    update::spawn(&root, &status, tray.clone());

    let ui = Rc::new(Ui {
        window, tv_model, tv_drop, monitor, refresh, res_drop, rate_drop, sound, screen, name, mac, title, detail, spinner, button, report, log, tray,
    });
    let st = Rc::new(RefCell::new(State { loaded: prefs.clone(), ..State::default() }));
    let (tx, rx) = async_channel::unbounded::<Ev>();

    {
        let (ui, st) = (ui.clone(), st.clone());
        glib::spawn_future_local(async move {
            while let Ok(cmd) = tray_rx.recv().await {
                tray::command(&ui, &st, cmd);
            }
        });
    }
    // Keep the tray menu in step with the window without touching every call site.
    {
        let u = ui.clone();
        ui.button.connect_sensitive_notify(move |_| tray::sync(&u));
        let u = ui.clone();
        ui.window.connect_visible_notify(move |_| tray::sync(&u));
    }

    // Event loop: all child/scan output arrives here on the GTK main thread.
    {
        let (ui, st) = (ui.clone(), st.clone());
        let preferred = prefs.target.clone();
        glib::spawn_future_local(async move {
            while let Ok(ev) = rx.recv().await {
                handle(&ui, &st, ev, &preferred);
            }
        });
    }

    {
        let (ui, st, tx) = (ui.clone(), st.clone(), tx.clone());
        ui.refresh.clone().connect_clicked(move |_| scan(&ui, &st, &tx));
    }
    {
        // red while it is not a MAC; a good one searches again (Enter, or leaving the box) so the TV shows in the list
        let u = ui.clone();
        ui.mac.connect_changed(move |_| mark_mac(&u));
        let (u, s, t) = (ui.clone(), st.clone(), tx.clone());
        ui.mac.connect_activate(move |_| scan_if_mac_changed(&u, &s, &t));
        let (u, s, t) = (ui.clone(), st.clone(), tx.clone());
        let focus = gtk::EventControllerFocus::new();
        focus.connect_leave(move |_| scan_if_mac_changed(&u, &s, &t));
        ui.mac.add_controller(focus);
        mark_mac(&ui);
    }
    {
        let (ui2, st, tx) = (ui.clone(), st.clone(), tx.clone());
        ui.button.connect_clicked(move |_| {
            if st.borrow().child.is_some() {
                stop(&ui2, &st);
            } else {
                start(&ui2, &st, &tx);
            }
        });
    }
    {
        let (ui2, st) = (ui.clone(), st.clone());
        help.connect_clicked(move |_| tools::open(&ui2.window, &ui2.report, st.borrow().busy.clone()));
    }
    {
        let (ui2, st, tx) = (ui.clone(), st.clone(), tx.clone());
        ui.report.connect_clicked(move |_| make_report(&ui2, &st, &tx));
    }
    {
        let ui2 = ui.clone();
        boot.connect_state_set(move |sw, on| {
            if let Err(e) = autostart::set(on) {
                set_status(&ui2, "Couldn't change autostart", &format!("{}: {e}", autostart::path().display()), false);
                sw.set_active(autostart::enabled());
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
    }
    {
        let st = st.clone();
        let ui2 = ui.clone();
        ui.window.connect_close_request(move |w| {
            let (width, height) = w.default_size();
            update_prefs(|p| (p.width, p.height) = (width, height));
            // With a tray icon, closing only hides the window (mirroring carries on); Quit is in the tray menu.
            if ui2.tray.is_some() && !st.borrow().quit_after {
                w.set_visible(false);
                return glib::Propagation::Stop;
            }
            // Never leave the Wi-Fi Direct link half up: stop the child and close once it has cleaned up.
            if st.borrow().child.is_some() {
                st.borrow_mut().quit_after = true;
                stop(&ui2, &st);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
    }

    if prefs.name.is_empty() {
        // Show, greyed, the name the CLI would use (this computer's) instead of a blank box.
        let tx = tx.clone();
        std::thread::spawn(move || {
            if let Ok(o) = rokast_cmd(&["name"]).output() {
                let _ = tx.send_blocking(Ev::DefaultName(String::from_utf8_lossy(&o.stdout).trim().to_string()));
            }
        });
    }
    scan(&ui, &st, &tx);
    // `--tray`: start hidden in the tray (e.g. from autostart); only when there is a tray to come back from.
    if !(ui.tray.is_some() && std::env::args().any(|a| a == "--tray")) {
        ui.window.present();
    }
}

fn append_log(ui: &Ui, line: &str) {
    let buf = ui.log.buffer();
    buf.insert(&mut buf.end_iter(), &format!("{line}\n"));
    let mark = buf.create_mark(None, &buf.end_iter(), false);
    ui.log.scroll_to_mark(&mark, 0.0, false, 0.0, 0.0);
    buf.delete_mark(&mark);
}

fn set_status(ui: &Ui, title: &str, detail: &str, busy: bool) {
    ui.title.set_text(title);
    ui.detail.set_text(detail);
    ui.spinner.set_spinning(busy);
    ui.spinner.set_visible(busy);
    tray::sync(ui);
}

fn set_running(ui: &Ui, running: bool) {
    for w in [ui.tv_drop.upcast_ref::<gtk::Widget>(), ui.monitor.drop.upcast_ref(), ui.res_drop.upcast_ref(),
              ui.rate_drop.upcast_ref(),
              ui.sound.drop.upcast_ref(), ui.name.upcast_ref(), ui.mac.upcast_ref(), ui.refresh.upcast_ref()] {
        w.set_sensitive(!running);
    }
    ui.screen.set_sensitive(!running);
    ui.report.set_sensitive(!running);
    ui.button.set_label(if running { "Stop mirroring" } else { "Start mirroring" });
    if running {
        ui.button.remove_css_class("suggested-action");
        ui.button.add_css_class("destructive-action");
    } else {
        ui.button.remove_css_class("destructive-action");
        ui.button.add_css_class("suggested-action");
    }
    tray::sync(ui);
}

fn scan(ui: &Ui, st: &Rc<RefCell<State>>, tx: &async_channel::Sender<Ev>) {
    if st.borrow().child.is_some() {
        return;
    }
    ui.sound.reload(); // apps playing sound now
    set_status(ui, "Searching", "Looking for Roku TVs on your network…", true);
    ui.refresh.set_sensitive(false);
    ui.button.set_sensitive(false);
    let mac = typed_mac(ui);
    st.borrow_mut().scanned_mac = Some(mac.clone().unwrap_or_default());
    let tx = tx.clone();
    std::thread::spawn(move || {
        let mut cmd = rokast_cmd(&["list", "--json"]);
        if let Some(mac) = &mac {
            cmd.env("TV_MAC", mac);
        }
        let res = cmd.stderr(Stdio::piped()).output().map_err(|e| e.to_string()).and_then(|o| {
            if o.status.success() {
                serde_json::from_slice::<Vec<Tv>>(&o.stdout).map_err(|e| e.to_string())
            } else {
                Err(String::from_utf8_lossy(&o.stderr).lines().last().unwrap_or("rokast list failed").to_string())
            }
        });
        let _ = tx.send_blocking(Ev::Tvs(res));
    });
}

/// The MAC in the box when it is a good one; None when the box is empty or not a MAC.
fn typed_mac(ui: &Ui) -> Option<String> {
    match mac::read(&ui.mac.text()) {
        mac::Typed::Mac(m) => Some(m),
        _ => None,
    }
}

/// Red box and a hint while what is typed is not a MAC; Start waits for a fix.
fn mark_mac(ui: &Ui) {
    let bad = mac::read(&ui.mac.text()) == mac::Typed::Bad;
    if bad {
        ui.mac.add_css_class("error");
        ui.mac.set_secondary_icon_name(Some("dialog-warning-symbolic"));
        ui.mac.set_secondary_icon_tooltip_text(Some("Not a MAC address. It looks like 4c:50:dd:21:8b:c4: six pairs of 0-9 and a-f."));
    } else {
        ui.mac.remove_css_class("error");
        ui.mac.set_secondary_icon_name(None);
    }
    if ui.button.label().is_some_and(|l| l == "Start mirroring") {
        ui.button.set_sensitive(!bad && ui.tv_model.n_items() > 0);
    }
}

fn scan_if_mac_changed(ui: &Ui, st: &Rc<RefCell<State>>, tx: &async_channel::Sender<Ev>) {
    let mac = mac::read(&ui.mac.text());
    if mac == mac::Typed::Bad || st.borrow().child.is_some() {
        return;
    }
    let now = typed_mac(ui).unwrap_or_default();
    if st.borrow().scanned_mac.as_deref() != Some(now.as_str()) {
        scan(ui, st, tx);
    }
}

fn make_report(ui: &Ui, st: &Rc<RefCell<State>>, tx: &async_channel::Sender<Ev>) {
    if st.borrow().child.is_some() || st.borrow().busy.get() {
        return;
    }
    st.borrow().busy.set(true);
    ui.report.set_sensitive(false);
    set_status(ui, "Making a report", "This takes a moment. Enter your password if asked.", true);
    let buf = ui.log.buffer();
    let log = buf.text(&buf.start_iter(), &buf.end_iter(), false).to_string();
    let tx = tx.clone();
    std::thread::spawn(move || {
        let _ = tx.send_blocking(Ev::Report(report::collect(&log)));
    });
}

fn start(ui: &Ui, st: &Rc<RefCell<State>>, tx: &async_channel::Sender<Ev>) {
    if st.borrow().busy.get() {
        return set_status(ui, "Still working", "Start again when the report or check is done.", false);
    }
    if mac::read(&ui.mac.text()) == mac::Typed::Bad {
        return set_status(ui, "Check the MAC address", "The TV's Wi-Fi MAC should look like 4c:50:dd:21:8b:c4.", false);
    }
    let Some(tv) = st.borrow().tvs.get(ui.tv_drop.selected() as usize).cloned() else { return };
    let loaded = st.borrow().loaded.clone();
    let mut prefs = Prefs {
        target: tv.name.clone(),
        res: ui.res_drop.selected(),
        bitrate: ui.rate_drop.selected(),
        audio: ui.sound.selected() != "off",
        sound: ui.sound.selected(),
        name: ui.name.text().trim().to_string(),
        tv_mac: ui.mac.text().trim().to_string(),
        monitor: if ui.monitor.row.is_visible() { ui.monitor.selected() } else { loaded.monitor.clone() },
        ..load_prefs()
    };
    ui.screen.save(&mut prefs);
    save_prefs(&prefs);
    // What changed goes into rokast.conf, which the CLI reads; also passed as environment, in case the write fails.
    let changes = shared::changes(&loaded, &prefs, &shared::read().unwrap_or_default());
    let saved = shared::save(&changes);
    st.borrow_mut().loaded = prefs;

    let mut cmd = rokast_cmd(&["start", &tv.name]);
    cmd.env("ROKAST_CONFIRM", "app"); // a second screen is removed unless the dialog's button keeps it
    for (key, value) in &changes {
        cmd.env(key, value);
    }
    if let Some(mac) = typed_mac(ui) {
        cmd.env("TV_MAC", mac);
    }
    let mut child = match cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
        Ok(c) => c,
        Err(e) => return set_status(ui, "Can't start", &format!("{}: {e}", rokast_script().display()), false),
    };
    ui.log.buffer().set_text("");
    if let Err(e) = saved {
        append_log(ui, &format!("note: couldn't save rokast.conf: {e}"));
    }
    {
        let mut s = st.borrow_mut();
        s.child = Some(child.id() as i32);
        s.stopping = false;
        s.last_error = None;
    }
    set_running(ui, true);
    set_status(ui, "Starting", &format!("Preparing to mirror to {}…", tv.name), true);

    let (out, err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let tx = tx.clone();
    std::thread::spawn(move || {
        let pump = |r: Box<dyn std::io::Read + Send>, tx: async_channel::Sender<Ev>| {
            std::thread::spawn(move || {
                for line in BufReader::new(r).lines().map_while(Result::ok) {
                    let _ = tx.send_blocking(Ev::Line(line));
                }
            })
        };
        let (a, b) = (pump(Box::new(out), tx.clone()), pump(Box::new(err), tx.clone()));
        let _ = (a.join(), b.join());
        let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(-1);
        let _ = tx.send_blocking(Ev::Exit(code));
    });
}

fn stop(ui: &Ui, st: &Rc<RefCell<State>>) {
    let mut s = st.borrow_mut();
    let Some(pid) = s.child else { return };
    if !s.stopping {
        s.stopping = true;
        // SIGTERM: the CLI tears down the stream, the patched supplicant and the P2P interface.
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
    ui.button.set_sensitive(false);
    set_status(ui, "Stopping", "Disconnecting from the TV and cleaning up…", true);
}

fn ask_to_keep(ui: &Ui, st: &Rc<RefCell<State>>, seconds: u32) {
    let (keeper, undoer) = (st.clone(), st.clone());
    let keep = move || {
        if let Some(pid) = keeper.borrow().child {
            // SAFETY: signals our own child, which handles SIGUSR1 as "keep"
            unsafe { libc::kill(pid, libc::SIGUSR1) };
        }
    };
    let undo = move || {
        let mut s = undoer.borrow_mut();
        if let Some(pid) = s.child {
            s.stopping = true;
            // SAFETY: as stop(): the CLI puts everything back
            unsafe { libc::kill(pid, libc::SIGTERM) };
        }
    };
    let dialog = keep::ask(&ui.window, seconds, keep, undo);
    st.borrow_mut().confirm = Some(dialog);
}

fn handle(ui: &Ui, st: &Rc<RefCell<State>>, ev: Ev, preferred: &str) {
    match ev {
        Ev::Tvs(Ok(tvs)) => {
            let names: Vec<String> = tvs
                .iter()
                .map(|t| match t.ip.as_str() {
                    "" => format!("{}  (over Wi-Fi Direct, not on this network)", t.name),
                    ip => format!("{}  ({ip}, {})", t.name, t.model),
                })
                .collect();
            ui.tv_model.splice(0, ui.tv_model.n_items(), &names.iter().map(String::as_str).collect::<Vec<_>>());
            // the TV whose MAC was typed, else the one picked last time
            let typed = typed_mac(ui);
            let pick = tvs.iter().position(|t| typed.as_deref().is_some_and(|m| t.wifi_mac == m && t.ip.is_empty()));
            if let Some(i) = pick.or_else(|| tvs.iter().position(|t| t.name == preferred)) {
                ui.tv_drop.set_selected(i as u32);
            }
            ui.refresh.set_sensitive(true);
            ui.button.set_sensitive(!tvs.is_empty() && mac::read(&ui.mac.text()) != mac::Typed::Bad);
            if tvs.is_empty() {
                set_status(
                    ui,
                    "No TVs found",
                    "Is the Roku on and on the same network as this computer? If it is on another network, type its \
                     Wi-Fi MAC address (TV Settings > Network > About) in the box above.",
                    false,
                );
            } else {
                let n = tvs.len();
                set_status(ui, "Ready", &format!("{n} TV{} found. Pick one and press Start.", if n == 1 { "" } else { "s" }), false);
            }
            st.borrow_mut().tvs = tvs;
        }
        Ev::DefaultName(n) => {
            ui.name.set_placeholder_text(Some(&n));
        }
        Ev::Report(text) => {
            st.borrow().busy.set(false);
            ui.report.set_sensitive(true);
            ui.window.clipboard().set_text(&text);
            set_status(ui, "Report copied", "Read it before you post it. Save it to a file to keep it.", false);
            let title = ui.title.clone();
            let detail = ui.detail.clone();
            report::save(&ui.window, text, move |res| match res {
                Ok(path) => {
                    title.set_text("Report saved");
                    detail.set_text(&format!("{path}\n\nRead it before you post it."));
                }
                Err(e) => {
                    title.set_text("Couldn't save the report");
                    detail.set_text(&format!("{e}\n\nIt is still on the clipboard."));
                }
            });
        }
        Ev::Tvs(Err(e)) => {
            ui.refresh.set_sensitive(true);
            set_status(ui, "Couldn't search for TVs", &e, false);
        }
        Ev::Line(line) => {
            append_log(ui, &line);
            if st.borrow().stopping {
                return;
            }
            if let Some(rest) = line.strip_prefix("status: ") {
                let (state, detail) = rest.split_once(' ').unwrap_or((rest, ""));
                match state {
                    "confirm" => ask_to_keep(ui, st, detail.parse().unwrap_or(15)),
                    "scanning" => set_status(ui, "Finding the TV", &format!("Checking {detail} is on your network…"), true),
                    "sharing" => set_status(ui, "Choose a screen", "Pick the screen to mirror in the screen-sharing dialog.", true),
                    "joining" => set_status(ui, "Connecting", &format!("Connecting to {detail}. Accept the prompt on the TV if it asks."), true),
                    "retrying" => set_status(ui, "Connecting", "That didn't work, starting over once more…", true),
                    "reconnecting" => set_status(ui, "Reconnecting", "The stream to the TV stopped. Joining the TV again…", true),
                    // the capture only; "streaming" follows at once
                    "restarting" => set_status(ui, "Mirroring", "Starting the screen capture again…", true),
                    "waiting" => set_status(ui, "Almost there", "Connected. Waiting for the TV to start the stream…", true),
                    "streaming" => {
                        ui.button.set_sensitive(true);
                        set_status(ui, "Mirroring", &format!("Your screen is on the TV ({detail})."), false);
                    }
                    "error" => st.borrow_mut().last_error = Some(detail.to_string()),
                    _ => {}
                }
            } else if let Some(note) = line.strip_prefix("note: channel: ") {
                // printed just after "streaming": add it under "Your screen is on the TV"
                ui.detail.set_text(&format!("{}\n\nThis may lag: {note}", ui.detail.text()));
            } else if let Some(note) = line.strip_prefix("note: unencrypted: ") {
                // LINK=lan or auto, also printed just after "streaming"
                ui.detail.set_text(&format!("{}\n\nNot over Wi-Fi Direct: {note}.", ui.detail.text()));
            } else if line.starts_with("p2p: join attempt") {
                ui.detail.set_text(&format!("{} The TV didn't answer yet, trying again…", line.trim_start_matches("p2p: ")));
            }
        }
        Ev::Exit(code) => {
            if let Some(dialog) = st.borrow_mut().confirm.take() {
                dialog.close();
            }
            let (quit, err, stopping) = {
                let mut s = st.borrow_mut();
                s.child = None;
                (s.quit_after, s.last_error.take(), s.stopping)
            };
            set_running(ui, false);
            ui.button.set_sensitive(!st.borrow().tvs.is_empty());
            match err {
                Some(e) if !stopping => set_status(ui, "Couldn't mirror", &format!("{e}\n\n{HELP}"), false),
                _ if code != 0 && !stopping => set_status(ui, "Couldn't mirror", &format!("rokast exited unexpectedly; open Details for the log.\n\n{HELP}"), false),
                _ => set_status(ui, "Stopped", "Mirroring ended and the connection was cleaned up.", false),
            }
            if quit {
                ui.window.destroy();
            }
        }
    }
}

fn main() -> glib::ExitCode {
    let app = gtk::Application::builder().application_id(APP_ID).flags(gio::ApplicationFlags::empty()).build();
    // assets/rokast.svg, installed into the hicolor theme; GTK is only initialised once startup runs
    app.connect_startup(|_| gtk::Window::set_default_icon_name(APP_ID));
    app.connect_activate(build);
    app.run_with_args(&std::env::args().take(1).collect::<Vec<_>>()) // our own flags (--tray) are read in build()
}
