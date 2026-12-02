//! blackthorn as an app: a window on your hub's web UI.
//!
//! It opens on a page of its own (ui/index.html) that asks for the hub's
//! address once and then goes there; the hub's pages get no access to the
//! app or the device (no capabilities are granted to remote content).
//! On a computer the Hub menu goes back to that page, or reloads.

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default();
    #[cfg(desktop)]
    let builder = builder.setup(|app| {
        use tauri::menu::{MenuBuilder, PredefinedMenuItem, SubmenuBuilder};
        use tauri::Manager;
        let Some(window) = app.get_webview_window("main") else {
            return Ok(());
        };
        // The app's own page, where it started.
        let start = window.url()?;
        let edit = SubmenuBuilder::new(app, "Edit")
            .item(&PredefinedMenuItem::undo(app, None)?)
            .item(&PredefinedMenuItem::redo(app, None)?)
            .separator()
            .item(&PredefinedMenuItem::cut(app, None)?)
            .item(&PredefinedMenuItem::copy(app, None)?)
            .item(&PredefinedMenuItem::paste(app, None)?)
            .item(&PredefinedMenuItem::select_all(app, None)?)
            .build()?;
        let hub = SubmenuBuilder::new(app, "Hub")
            .text("change-hub", "Change hub…")
            .text("reload", "Reload")
            .separator()
            .item(&PredefinedMenuItem::quit(app, None)?)
            .build()?;
        let menu = MenuBuilder::new(app).item(&hub).item(&edit).build()?;
        app.set_menu(menu)?;
        app.on_menu_event(move |app, event| {
            let Some(w) = app.get_webview_window("main") else {
                return;
            };
            match event.id().as_ref() {
                "change-hub" => {
                    let mut url = start.clone();
                    url.set_query(Some("change=1"));
                    let _ = w.navigate(url);
                }
                "reload" => {
                    let _ = w.eval("location.reload()");
                }
                _ => {}
            }
        });
        Ok(())
    });
    builder
        .run(tauri::generate_context!())
        .expect("error while running blackthorn");
}
