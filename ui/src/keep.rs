//! "Keep this screen?" after "TV as a second screen" changed the screens. `rokast start` prints `status: confirm <s>`
//! and removes the screen unless it gets SIGUSR1 in time, so a change that left every screen black undoes itself.

use gtk::glib;
use gtk::prelude::*;
use std::cell::Cell;
use std::rc::Rc;

/// The question, over `parent`. `keep` or `undo` runs when a button is pressed; the CLI does the timing, this only
/// shows it, and closes itself when the time is up.
pub fn ask(
    parent: &gtk::ApplicationWindow,
    seconds: u32,
    keep: impl Fn() + 'static,
    undo: impl Fn() + 'static,
) -> gtk::Window {
    parent.present(); // it may be hidden in the tray
    let dialog = gtk::Window::builder()
        .title("Keep this screen?")
        .transient_for(parent)
        .modal(true)
        .build();
    dialog.set_resizable(false);
    let text = gtk::Label::new(Some(&question(seconds)));
    text.set_wrap(true);
    text.set_max_width_chars(44);
    let undo_button = gtk::Button::with_label("Undo");
    let keep_button = gtk::Button::with_label("Keep this screen");
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    buttons.append(&undo_button);
    buttons.append(&keep_button);
    let body = gtk::Box::new(gtk::Orientation::Vertical, 16);
    for side in [
        gtk::Box::set_margin_top,
        gtk::Box::set_margin_bottom,
        gtk::Box::set_margin_start,
        gtk::Box::set_margin_end,
    ] {
        side(&body, 20);
    }
    body.append(&text);
    body.append(&buttons);
    dialog.set_child(Some(&body));
    // Undo has the focus: a key pressed blind must not keep a screen nobody can see
    gtk::prelude::GtkWindowExt::set_focus(&dialog, Some(&undo_button));

    let d = dialog.clone();
    keep_button.connect_clicked(move |_| {
        keep();
        d.close();
    });
    let d = dialog.clone();
    undo_button.connect_clicked(move |_| {
        undo();
        d.close();
    });
    let closed = Rc::new(Cell::new(false));
    let c = closed.clone();
    dialog.connect_close_request(move |_| {
        c.set(true);
        glib::Propagation::Proceed
    });
    let (d, mut left) = (dialog.clone(), seconds);
    glib::timeout_add_seconds_local(1, move || {
        left = left.saturating_sub(1);
        if closed.get() {
            return glib::ControlFlow::Break;
        }
        if left == 0 {
            d.close();
            return glib::ControlFlow::Break;
        }
        text.set_text(&question(left));
        glib::ControlFlow::Continue
    });
    dialog.present();
    dialog
}

fn question(seconds: u32) -> String {
    format!("Can you see your screens properly? The second screen is removed in {seconds} seconds unless you keep it.")
}
