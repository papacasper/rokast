//! The "Help & tools" window: what the terminal can do and the main window doesn't, in plain words. Every button runs
//! the same `rokast` command and shows what it printed; the settings are written to rokast.conf.

use crate::config::{conf_file, conf_value, config_home, rokast_cmd};
use crate::fit::{row, switch};
use crate::{shared, update};
use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::Cell;
use std::rc::Rc;

/// Set while a command that must not overlap a mirror runs: the main window's Start waits.
pub type Busy = Rc<Cell<bool>>;

/// Settings with a list of choices: label on screen, value in rokast.conf. The first entry is the CLI's default.
type Choices = &'static [(&'static str, &'static str)];

const CHANNELS: Choices = &[("Finished releases (recommended)", "stable"), ("Beta", "beta"), ("Alpha (newest, untested)", "alpha")];
const SIDES: Choices = &[("Right of this screen", "right"), ("Left", "left"), ("Above", "above"), ("Below", "below")];
const LINKS: Choices = &[
    ("Straight to the TV (recommended)", "direct"),
    ("Home network, not encrypted", "lan"),
    ("Home network if the TV can, not encrypted", "auto"),
];

/// Pure: the entry for a value from rokast.conf; unset or unknown shows the default.
fn index(choices: Choices, value: &str) -> u32 {
    choices.iter().position(|c| c.1 == value.trim()).unwrap_or(0) as u32
}

/// A command a button runs.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Job {
    Check,
    Fix,
    Test,
    Updates,
    Update,
    Rollback,
}

impl Job {
    fn args(self) -> &'static [&'static str] {
        match self {
            Job::Check => &["doctor"],
            Job::Fix => &["doctor", "--fix"],
            Job::Test => &["selftest"],
            Job::Updates => &["update", "--check"],
            Job::Update => &["update", "--yes"],
            Job::Rollback => &["update", "--rollback"],
        }
    }

    /// Would break a running mirror, or be broken by it.
    fn needs_idle(self) -> bool {
        !matches!(self, Job::Check | Job::Updates)
    }

    fn working(self) -> &'static str {
        match self {
            Job::Check => "Checking your computer…",
            Job::Fix => "Putting sound and screen back…",
            Job::Test => "Testing screen capture for a few seconds. If asked, pick a screen to share.",
            Job::Updates => "Looking for updates…",
            Job::Update => "Updating. Enter your password if asked.",
            Job::Rollback => "Going back to the previous version…",
        }
    }

    /// Pure: the plain sentence above the command's own output.
    fn result(self, ok: bool, out: &str) -> &'static str {
        match (self, ok) {
            (Job::Check, true) => "Your computer is ready.",
            (Job::Check, false) => "Something needs attention. Look at the lines marked FAIL.",
            (Job::Fix, true) => "Done.",
            (Job::Test, true) => "Screen capture works.",
            (Job::Test, false) => "Screen capture did not work.",
            (Job::Updates, true) if out.contains("update: available") => "A newer version is ready. Press Update now.",
            (Job::Updates, true) => "You have the newest version.",
            (Job::Update, true) if out.contains("update: uptodate") => "You have the newest version.",
            (Job::Update | Job::Rollback, true) => "Done. Quit rokast and open it again.",
            _ => "That did not work. The details are below.",
        }
    }
}

struct Panel {
    said: gtk::Label,
    out: gtk::TextView,
    buttons: Vec<gtk::Button>,
    /// The "Update now" line, shown once a check finds a newer version.
    update_row: gtk::Box,
    busy: Busy,
}

impl Panel {
    fn run(self: &Rc<Self>, job: Job) {
        if self.busy.get() {
            return;
        }
        if job.needs_idle() && update::mirroring() {
            return self.said.set_text("Stop mirroring first.");
        }
        self.busy.set(true);
        self.buttons.iter().for_each(|b| b.set_sensitive(false));
        self.said.set_text(job.working());
        self.out.buffer().set_text("");
        let (tx, rx) = async_channel::bounded::<(bool, String)>(1);
        std::thread::spawn(move || {
            let res = rokast_cmd(job.args()).output();
            let _ = tx.send_blocking(match res {
                Ok(o) => (o.status.success(), [o.stdout, o.stderr].map(|b| String::from_utf8_lossy(&b).into_owned()).concat()),
                Err(e) => (false, e.to_string()),
            });
        });
        let me = self.clone();
        glib::spawn_future_local(async move {
            let (ok, out) = rx.recv().await.unwrap_or_default();
            me.busy.set(false);
            me.buttons.iter().for_each(|b| b.set_sensitive(true));
            me.said.set_text(job.result(ok, &out));
            me.out.buffer().set_text(&out);
            if job == Job::Updates {
                me.update_row.set_visible(ok && out.contains("update: available"));
            } else if job == Job::Update && ok {
                me.update_row.set_visible(false);
            }
        });
    }
}

fn heading(text: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.add_css_class("heading");
    l.set_xalign(0.0);
    l.set_margin_top(8);
    l
}

/// A dropdown that writes `key` to rokast.conf when changed.
fn choice(key: &'static str, choices: Choices, said: &gtk::Label) -> gtk::DropDown {
    let d = gtk::DropDown::from_strings(&choices.iter().map(|c| c.0).collect::<Vec<_>>());
    d.set_selected(index(choices, &conf_value(key)));
    let said = said.clone();
    d.connect_selected_notify(move |d| {
        if let Some(c) = choices.get(d.selected() as usize) {
            keep(key, c.1, &said);
        }
    });
    d
}

/// A switch for a 0/1 setting.
fn toggle(key: &'static str, default: bool, tooltip: &str, said: &gtk::Label) -> gtk::Switch {
    let now = conf_value(key);
    let s = switch(if now.is_empty() { default } else { now == "1" }, tooltip);
    let said = said.clone();
    s.connect_active_notify(move |s| keep(key, if s.is_active() { "1" } else { "0" }, &said));
    s
}

fn keep(key: &'static str, value: &str, said: &gtk::Label) {
    match shared::save(&[(key, value.to_string())]) {
        Ok(()) => said.set_text("Saved. It applies the next time you start mirroring."),
        Err(e) => said.set_text(&format!("Couldn't save the setting: {e}")),
    }
}

/// Open rokast.conf in the desktop's text editor, creating it first if there is none.
fn open_conf(window: &gtk::Window, said: &gtk::Label) {
    let mut path = conf_file();
    if !path.exists() {
        path = config_home().join("rokast/rokast.conf");
        let made = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&path, ""));
        if let Err(e) = made {
            return said.set_text(&format!("Couldn't create the settings file: {e}"));
        }
    }
    gtk::show_uri(Some(window), &gio::File::for_path(&path).uri(), 0);
    said.set_text(&format!("Opening {}", path.display()));
}

/// Open the window. `report` is the main window's Report button: the same report, shown there.
pub fn open(parent: &gtk::ApplicationWindow, report: &gtk::Button, busy: Busy) {
    let window = gtk::Window::builder()
        .title("Help & tools")
        .transient_for(parent)
        .destroy_with_parent(true)
        .default_width(480)
        .default_height(640)
        .build();
    let body = gtk::Box::new(gtk::Orientation::Vertical, 8);
    for side in [gtk::Widget::set_margin_top, gtk::Widget::set_margin_bottom, gtk::Widget::set_margin_start, gtk::Widget::set_margin_end] {
        side(body.upcast_ref(), 18);
    }
    let said = gtk::Label::new(None);
    said.set_wrap(true);
    said.set_xalign(0.0);
    let out = gtk::TextView::new();
    out.set_editable(false);
    out.set_cursor_visible(false);
    out.set_wrap_mode(gtk::WrapMode::WordChar);
    out.add_css_class("log");

    let button = |label: &str, hint: &str| {
        let b = gtk::Button::with_label(label);
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let l = gtk::Label::new(Some(hint));
        l.set_xalign(0.0);
        l.set_wrap(true);
        l.set_hexpand(true);
        b.set_valign(gtk::Align::Center);
        b.set_size_request(170, -1);
        line.append(&l);
        line.append(&b);
        (b, line)
    };

    body.append(&heading("Something not working?"));
    let (check, a) = button("Check my computer", "Is everything rokast needs here?");
    let (fix, b) = button("Fix sound and screen", "If they stayed changed after mirroring.");
    let (test, c) = button("Test screen capture", "Records a few seconds. No TV needed.");
    let (ask, d) = button("Report a problem", "Saves a file to send with your question.");
    [&a, &b, &c, &d].into_iter().for_each(|l| body.append(l));

    body.append(&heading("Updates"));
    let version = gtk::Label::new(None);
    version.set_xalign(0.0);
    body.append(&version);
    body.append(&row("Which versions to get", &choice("UPDATE_CHANNEL", CHANNELS, &said)));
    let (updates, a) = button("Check for updates", "See if there is a newer version.");
    let (update_now, b) = button("Update now", "Downloads and installs it.");
    let (rollback, c) = button("Go back a version", "If an update made things worse.");
    [&a, &b, &c].into_iter().for_each(|l| body.append(l));
    update_now.add_css_class("suggested-action");
    let update_row = b.clone();
    update_row.set_visible(false);
    let daily = toggle("CHECK_UPDATES", true, "Asks GitHub once a day and tells you about a newer version", &said);
    body.append(&row("Look for updates every day", &daily));
    let auto = toggle("AUTO_UPDATE", false, "Only for installs made with rokast's install script", &said);
    body.append(&row("Install updates by itself", &auto));

    body.append(&heading("More settings"));
    body.append(&row("Second screen goes", &choice("EXTEND_SIDE", SIDES, &said)));
    body.append(&row("How to reach the TV", &choice("LINK", LINKS, &said)));
    let (edit, a) = button("Open settings file", "Every other setting, for advanced use.");
    body.append(&a);

    let panel = Rc::new(Panel {
        said: said.clone(),
        out: out.clone(),
        buttons: vec![check.clone(), fix.clone(), test.clone(), updates.clone(), update_now.clone(), rollback.clone(), ask.clone()],
        update_row,
        busy,
    });
    for (b, job) in
        [(check, Job::Check), (fix, Job::Fix), (test, Job::Test), (updates, Job::Updates), (update_now, Job::Update)]
    {
        let panel = panel.clone();
        b.connect_clicked(move |_| panel.run(job));
    }
    // Going back is not something to do by a slip of the mouse: the first press only asks.
    let (p, armed) = (panel.clone(), Cell::new(false));
    rollback.connect_clicked(move |b| {
        if armed.replace(!armed.get()) {
            b.set_label("Go back a version");
            p.run(Job::Rollback);
        } else {
            b.set_label("Press again to go back");
            p.said.set_text("This puts the previous version of rokast back. Press the button again to do it.");
        }
    });
    let (report, win, p) = (report.clone(), window.clone(), panel.clone());
    ask.connect_clicked(move |_| {
        if !report.is_sensitive() {
            return p.said.set_text("Stop mirroring first.");
        }
        win.close();
        report.emit_clicked();
    });
    let (win, s) = (window.clone(), said.clone());
    edit.connect_clicked(move |_| open_conf(&win, &s));

    let (tx, rx) = async_channel::bounded::<String>(1);
    std::thread::spawn(move || {
        if let Ok(o) = rokast_cmd(&["version"]).output() {
            let _ = tx.send_blocking(String::from_utf8_lossy(&o.stdout).trim().to_string());
        }
    });
    glib::spawn_future_local(async move {
        if let Ok(v) = rx.recv().await {
            version.set_text(&format!("You have rokast {v}."));
        }
    });

    // The answer sits under the scrolling list, so it is in view whichever button was pressed.
    let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let list = gtk::ScrolledWindow::builder().child(&body).vexpand(true).build();
    let answer = gtk::Box::new(gtk::Orientation::Vertical, 6);
    for side in [gtk::Widget::set_margin_bottom, gtk::Widget::set_margin_start, gtk::Widget::set_margin_end] {
        side(answer.upcast_ref(), 18);
    }
    said.add_css_class("heading");
    answer.set_visible(false);
    let shown = answer.clone();
    said.connect_label_notify(move |_| shown.set_visible(true));
    answer.append(&said);
    answer.append(&gtk::ScrolledWindow::builder().child(&out).min_content_height(150).build());
    page.append(&list);
    page.append(&answer);
    window.set_child(Some(&page));
    window.present();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unset_or_unknown_setting_shows_the_default() {
        assert_eq!(index(LINKS, ""), 0);
        assert_eq!(index(LINKS, "lan"), 1);
        assert_eq!(index(SIDES, "sideways"), 0);
        assert_eq!(index(CHANNELS, " alpha "), 2);
    }

    #[test]
    fn only_looking_is_allowed_while_mirroring() {
        for job in [Job::Fix, Job::Test, Job::Update, Job::Rollback] {
            assert!(job.needs_idle(), "{job:?}");
        }
        assert!(!Job::Check.needs_idle() && !Job::Updates.needs_idle());
    }

    #[test]
    fn results_are_said_plainly() {
        assert!(Job::Check.result(false, "FAIL  ffmpeg installed").contains("needs attention"));
        assert!(Job::Updates.result(true, "update: available 9.9.9").contains("Update now"));
        assert!(Job::Updates.result(true, "update: uptodate 1.0.0").contains("newest"));
        assert!(Job::Rollback.result(true, "").contains("open it again"));
    }
}
