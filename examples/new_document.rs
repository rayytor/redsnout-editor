//! Trial of the new-document editor: one window with a blank A4 page to type in. There is no
//! Save; what is typed is gone when the window is closed.
//!
//! `cargo run --example new_document`

#[path = "../src/flow/mod.rs"]
mod flow;
#[path = "../src/trace.rs"]
mod trace;

use adw::prelude::*;
use gtk::glib;

fn main() -> glib::ExitCode {
    let app = adw::Application::builder()
        .application_id("io.github.rayytor.RedsnoutEditor.NewDocumentTrial")
        .build();
    app.connect_activate(|app| {
        let toasts = adw::ToastOverlay::new();
        let shown = toasts.downgrade();
        let view = flow::view::FlowView::new(move |error| {
            if let Some(toasts) = shown.upgrade() {
                toasts.add_toast(adw::Toast::new(error));
            }
        });
        toasts.set_child(Some(view.widget()));
        let frame = adw::ToolbarView::new();
        frame.add_top_bar(&adw::HeaderBar::new());
        frame.set_content(Some(&toasts));
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("New Document (Trial)")
            .default_width(1000)
            .default_height(800)
            .content(&frame)
            .build();
        window.present();
        view.grab_focus();
        trace::watch(&window);
        // The handlers hold the view weakly; it lives as long as its window.
        window.connect_destroy(move |_| {
            let _ = &view;
        });
    });
    app.run()
}
