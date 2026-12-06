//! Menu-bar (macOS) / system-tray (Windows) icon: one line per device, Show, Quit.
//! Optional: hide the macOS Dock icon, and close-to-tray (see Settings in lib.rs).

use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::TrayIconBuilder,
    AppHandle, Emitter, Manager,
};

use crate::{printers::Status, Mon};

const ID: &str = "main";

pub fn create(app: &AppHandle) -> tauri::Result<()> {
    TrayIconBuilder::with_id(ID)
        .icon(app.default_window_icon().cloned().expect("bundle icon"))
        .tooltip("MakerMon")
        // Platform habits: macOS opens the menu on click; Windows opens the app on left-click, menu on right-click.
        .show_menu_on_left_click(cfg!(target_os = "macos"))
        .on_tray_icon_event(|t, e| {
            use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
            if !cfg!(target_os = "macos") {
                if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                    show(t.app_handle());
                }
            }
        })
        .on_menu_event(|app, e| match e.id().as_ref() {
            "quit" => app.exit(0),
            "update" if app.state::<Mon>().update.lock().unwrap().is_some() => {
                if let Err(e) = crate::open_release(app.clone()) {
                    eprintln!("open release: {e}");
                }
            }
            "update" => crate::check_from_tray(app),
            "toggle" if visible(app) => hide(app),
            "toggle" => show(app),
            id => {
                if let Some(dev) = id.strip_prefix("dev:") {
                    show(app);
                    let _ = app.emit("open_device", dev);
                }
            }
        })
        .build(app)?;
    let s = app.state::<Mon>().settings.lock().unwrap().clone();
    apply(app, s.tray);
    Ok(())
}

/// Show/hide the tray; settings are already updated, dock() reads hide_dock from them.
pub fn apply(app: &AppHandle, on: bool) {
    if let Some(t) = app.tray_by_id(ID) {
        let _ = t.set_visible(on);
    }
    dock(app, visible(app));
    if !on {
        show(app); // never leave the user with a hidden window and no tray to bring it back
    }
    *app.state::<Mon>().tray_key.lock().unwrap() = String::new(); // force a rebuild
    refresh(app);
}

/// macOS drops Dock-less ("accessory") apps from Cmd+Tab too, so "hide Dock icon" only applies while
/// the window is hidden: showing the window brings the Dock icon and Cmd+Tab back.
fn dock(app: &AppHandle, shown: bool) {
    #[cfg(target_os = "macos")]
    {
        let s = app.state::<Mon>().settings.lock().unwrap().clone();
        let accessory = s.tray && s.hide_dock && !shown;
        let _ = app.set_activation_policy(if accessory { tauri::ActivationPolicy::Accessory } else { tauri::ActivationPolicy::Regular });
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (app, shown);
}

pub fn show(app: &AppHandle) {
    dock(app, true);
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
    refresh(app);
}

pub fn hide(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.hide();
    }
    dock(app, false);
    refresh(app);
}

/// On screen (shown and not minimized): the menu then offers Hide instead of Show.
fn visible(app: &AppHandle) -> bool {
    app.get_webview_window("main").is_some_and(|w| w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(false))
}

/// Rebuild the menu when the visible text changed. Called on every status update, so it must be cheap.
pub fn refresh(app: &AppHandle) {
    let shown = visible(app); // before taking any lock: this round-trips to the main thread
    let mon = app.state::<Mon>();
    let rows: Vec<(String, String)> = {
        let devices = mon.devices.lock().unwrap();
        let st = mon.statuses.lock().unwrap();
        devices.iter().map(|d| (d.id().to_string(), line(d.name(), st.get(d.id())))).collect()
    };
    let title: Vec<String> = {
        let st = mon.statuses.lock().unwrap();
        rows.iter()
            .filter_map(|(id, _)| st.get(id).filter(|s| s.online && s.state == "printing").and_then(|s| s.progress))
            .map(|p| format!("{p:.0}%"))
            .collect()
    };
    let update = mon.update.lock().unwrap().clone().map(|u| u.0);
    let key = format!("{rows:?}{title:?}{shown}{update:?}");
    if *mon.tray_key.lock().unwrap() == key {
        return;
    }
    let Some(tray) = app.tray_by_id(ID) else { return };
    let build = || -> tauri::Result<Menu<_>> {
        let menu = Menu::new(app)?;
        if rows.is_empty() {
            menu.append(&MenuItem::new(app, "no devices", false, None::<&str>)?)?;
        }
        for (id, text) in &rows {
            menu.append(&MenuItem::with_id(app, format!("dev:{id}"), text, true, None::<&str>)?)?;
        }
        menu.append(&PredefinedMenuItem::separator(app)?)?;
        menu.append(&MenuItem::with_id(app, "toggle", if shown { "Hide MakerMon" } else { "Show MakerMon" }, true, None::<&str>)?)?;
        let label = update.as_ref().map_or("Check for Updates…".to_string(), |t| format!("Download MakerMon {t}…"));
        menu.append(&MenuItem::with_id(app, "update", label, true, None::<&str>)?)?;
        menu.append(&MenuItem::with_id(app, "quit", "Quit MakerMon", true, None::<&str>)?)?;
        Ok(menu)
    };
    match build() {
        Ok(menu) => {
            let _ = tray.set_menu(Some(menu));
        }
        Err(e) => return eprintln!("tray: {e}"),
    }
    // macOS shows the title next to the icon; Windows has no title, so the tooltip carries the summary.
    let _ = tray.set_title(Some(title.join(" ")));
    let tip: String = std::iter::once("MakerMon".to_string()).chain(rows.iter().map(|r| r.1.clone())).collect::<Vec<_>>().join("\n");
    let _ = tray.set_tooltip(Some(tip.chars().take(127).collect::<String>())); // Windows tooltip limit
    *mon.tray_key.lock().unwrap() = key;
}

fn line(name: &str, s: Option<&Status>) -> String {
    let Some(s) = s.filter(|s| s.online) else {
        return format!("○ {name}: {}", if s.is_some() { "offline" } else { "connecting…" });
    };
    let mut out = format!("● {name}: {}", if s.state.is_empty() { "online" } else { &s.state });
    if matches!(s.state.as_str(), "printing" | "paused") {
        if let Some(p) = s.progress {
            out += &format!(" {p:.0}%");
        }
        if let Some(m) = s.remaining_min {
            out += &format!(" · {}h{:02}m left", m as u64 / 60, m as u64 % 60);
        }
    }
    if s.error.is_some() {
        out += " ⚠";
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lines() {
        let p = Status { online: true, state: "printing".into(), progress: Some(42.4), remaining_min: Some(83.0), ..Default::default() };
        assert_eq!(line("P1S", Some(&p)), "● P1S: printing 42% · 1h23m left");
        assert_eq!(line("U1", None), "○ U1: connecting…");
        assert_eq!(line("U1", Some(&Status::default())), "○ U1: offline");
        let e = Status { online: true, state: "alarm".into(), error: Some("x".into()), ..Default::default() };
        assert_eq!(line("CNC", Some(&e)), "● CNC: alarm ⚠");
    }
}
