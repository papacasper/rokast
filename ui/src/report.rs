//! The Report button: `rokast doctor --report` plus the log of the last mirror, for a bug report. Nothing is sent: the
//! text is copied and can be saved to a file.
use crate::config::rokast_cmd;
use gtk::prelude::*;
use gtk::gio;
use std::process::Stdio;

/// Run doctor and put the report together. Waits for it (and its password prompt): call off the main thread.
pub fn collect(log: &str) -> String {
    let doctor = match rokast_cmd(&["doctor", "--report"]).stderr(Stdio::piped()).output() {
        // a failed check makes doctor exit 1; the report is just as good then
        Ok(o) => format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)),
        Err(e) => format!("could not run rokast doctor: {e}\n"),
    };
    let home = std::env::var("HOME").unwrap_or_default();
    compose(&doctor, log, &home)
}

fn compose(doctor: &str, log: &str, home: &str) -> String {
    let log = if log.trim().is_empty() { "none since rokast was opened" } else { log.trim_end() };
    // doctor prints the kept log of the last mirror: it has what Details has, and more
    let text = if doctor.contains("\n--- mirror log ") {
        format!("{}\n", doctor.trim_end())
    } else {
        format!("{}\n\n--- last mirror (Details) ---\n{log}\n", doctor.trim_end())
    };
    let text = if home.len() > 1 { text.replace(home, "~") } else { text };
    hide_macs(&text)
}

/// `aa:bb:cc:dd:ee:ff` becomes `xx:xx:xx:xx:xx:xx`: the report is meant for a public issue.
fn hide_macs(text: &str) -> String {
    let mut out = text.as_bytes().to_vec();
    let mac = |w: &[u8]| w.iter().enumerate().all(|(i, c)| if i % 3 == 2 { *c == b':' } else { c.is_ascii_hexdigit() });
    let mut i = 0;
    while i + 17 <= out.len() {
        if mac(&out[i..i + 17]) {
            out[i..i + 17].copy_from_slice(b"xx:xx:xx:xx:xx:xx");
            i += 17;
        } else {
            i += 1;
        }
    }
    String::from_utf8(out).expect("only ASCII was replaced")
}

/// Ask where to save `text`; `done` gets the path, or why it could not be written. Not called on Cancel.
pub fn save(parent: &gtk::ApplicationWindow, text: String, done: impl Fn(Result<String, String>) + 'static) {
    let dialog = gtk::FileChooserNative::new(
        Some("Save the report"),
        Some(parent),
        gtk::FileChooserAction::Save,
        Some("Save"),
        Some("Cancel"),
    );
    dialog.set_current_name("rokast-report.txt");
    // a native dialog is gone when the last reference is: this one keeps it until it is answered
    let keep = std::cell::RefCell::new(Some(dialog.clone()));
    dialog.connect_response(move |d, answer| {
        let file = d.file().filter(|_| answer == gtk::ResponseType::Accept);
        if let Some(file) = file {
            let name = file.path().map_or_else(|| file.uri().to_string(), |p| p.display().to_string());
            let res = file.replace_contents(text.as_bytes(), None, false, gio::FileCreateFlags::NONE, gio::Cancellable::NONE);
            done(res.map(|_| name).map_err(|e| e.to_string()));
        }
        keep.borrow_mut().take();
    });
    dialog.show();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_has_both_parts_without_macs_or_the_home_folder() {
        let r = compose(
            "rokast 1.2.3\nlog: /home/ann/.cache/rokast\n",
            "target: TV (192.168.0.63, p2p 02:00:00:aa:bb:cc)\n",
            "/home/ann",
        );
        assert_eq!(
            r,
            "rokast 1.2.3\nlog: ~/.cache/rokast\n\n--- last mirror (Details) ---\n\
             target: TV (192.168.0.63, p2p xx:xx:xx:xx:xx:xx)\n"
        );
    }

    #[test]
    fn macs_are_hidden_and_other_text_stays() {
        assert_eq!(hide_macs("é AA:bb:00:11:22:33, 12:34:56 é"), "é xx:xx:xx:xx:xx:xx, 12:34:56 é");
        assert_eq!(hide_macs("short aa:bb"), "short aa:bb");
    }

    #[test]
    fn a_kept_log_is_not_followed_by_details() {
        let r = compose("d\n--- mirror log 1 of 1, newest first (x) ---\n+0.0s a\n", "a\n", "");
        assert!(!r.contains("(Details)"));
    }

    #[test]
    fn an_empty_log_says_so() {
        assert!(compose("d\n", "  \n", "").contains("none since rokast was opened"));
    }
}
