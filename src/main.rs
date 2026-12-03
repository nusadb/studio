//! NusaDB Studio — native desktop database-management GUI (Rust + Slint).
//!
//! This file is the composition root and nothing else: it builds the window, the server
//! store, and the connection probe, hands them to the controller, and runs the event loop.
//! Swapping in a different connection probe is a one-line change here.
//!
//! Module map:
//! - [`model`] — domain types and form validation (no Slint, no driver)
//! - [`store`] — the saved-server list, its identities, and its file on disk
//! - [`tree`] — the object hierarchy, flattened into navigator rows
//! - [`probe`] — the port a connection test goes through
//! - [`backend`] — the port live sessions go through, and the data they return
//! - [`driver`] — the adapter that fulfils both ports over the `nusadb` crate
//! - [`sql_highlight`] — token classification for the editor
//! - [`sql_split`] — cutting a script into statements
//! - [`complete`] — editor completions
//! - [`designer`] — the table designer and the DDL it produces
//! - [`ddl`] — reconstructing an object's DDL from its description
//! - [`edits`] — changes staged in the Data grid, and the SQL that applies them
//! - [`risk`] — which scripts must be confirmed before they run
//! - [`export`] — CSV / JSON files and clipboard text
//! - [`controller`] — the adapter binding the window to the modules above
//! - [`ui`] — bindings generated from `ui/app.slint`
//!
//! The `#![windows_subsystem = "windows"]` attribute keeps a console window from opening
//! alongside the GUI on Windows release builds; debug builds keep the console for logs.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod activity;
mod backend;
mod binary;
mod chart;
mod compare;
mod complete;
mod controller;
mod ddl;
mod designer;
mod detail;
mod driver;
mod editing;
mod edits;
mod erd;
mod export;
mod fts;
mod generate;
mod import;
mod keychain;
mod metrics;
mod model;
mod params;
mod pca;
mod pivot;
mod prefs;
mod probe;
mod profile;
mod progress;
mod result_source;
mod risk;
mod security;
mod session;
mod settings;
mod settings_ui;
mod sheet;
mod sql_format;
mod sql_highlight;
mod sql_split;
mod stats;
mod store;
mod transfer;
mod tree;
mod tunnel;
mod ui;
mod vector;
mod window_place;

use std::rc::Rc;

// `run()` / `new()` / `as_weak()` come from this trait; it must be in scope because the
// generated `AppWindow` lives in the `ui` submodule rather than at the crate root.
use slint::ComponentHandle;

use crate::backend::{Backend, OfflineBackend};
use crate::controller::Controller;
use crate::driver::DriverProbe;
use crate::probe::{ConnectionProbe, UnavailableProbe};
use crate::store::ServerStore;

fn main() -> Result<(), slint::PlatformError> {
    // Started by ssh as SSH_ASKPASS for a tunnel: answer with the password and stop.
    if let Ok(password) = std::env::var(tunnel::ASKPASS_ENV) {
        println!("{password}");
        return Ok(());
    }
    window_place::install();
    let window = ui::AppWindow::new()?;
    window_place::centre(&window);
    {
        // Shortcuts and their labels follow the platform: ⌘ on a Mac, Ctrl elsewhere.
        // NUSADB_STUDIO_PLATFORM=mac shows the Mac set on another system (for testing).
        let mac = cfg!(target_os = "macos")
            || std::env::var("NUSADB_STUDIO_PLATFORM").is_ok_and(|p| p == "mac");
        window.global::<ui::Keys>().set_mac(mac);
    }

    // If the driver's runtime cannot start there is no way to reach a server, so Studio still
    // opens — with ports that say exactly that, rather than buttons that fail in some
    // unexplained way.
    let (probe, backend): (Box<dyn ConnectionProbe>, Box<dyn Backend>) = match DriverProbe::new() {
        Ok(driver) => {
            let driver = Rc::new(driver);
            (Box::new(Rc::clone(&driver)), Box::new(driver))
        },
        Err(error) => {
            let reason = format!("the connection driver could not start ({error})");
            (
                Box::new(UnavailableProbe::new(reason.clone())),
                Box::new(OfflineBackend::new(reason)),
            )
        },
    };

    // The saved list, or the local engine on a first start. A list that exists but cannot be
    // read is not overwritten: Studio runs without saving rather than lose the user's servers.
    let mut path = store::default_path();
    let store = match path.as_deref().map(ServerStore::load) {
        Some(Ok(Some(store))) => store,
        Some(Ok(None)) | None => ServerStore::with_local_default(),
        Some(Err(error)) => {
            eprintln!("nusadb-studio: cannot read the saved server list: {error}");
            path = None;
            ServerStore::with_local_default()
        },
    };

    // Preferences: light theme and the other defaults unless the user changed them.
    let settings_path = path.as_deref().map(settings::path_beside);
    let tabs_path = path.as_deref().map(session::path_beside);
    let chosen = settings_path
        .as_deref()
        .map(settings::load)
        .unwrap_or_default();
    settings_ui::show(&window, &chosen);
    window.set_about_version(env!("CARGO_PKG_VERSION").into());
    window.set_about_driver(env!("NUSADB_DRIVER_VERSION").into());
    window.set_about_folder(
        path.as_deref()
            .and_then(std::path::Path::parent)
            .map(|d| d.display().to_string())
            .unwrap_or_default()
            .into(),
    );

    let controller = Rc::new(Controller::new(store, path, probe, backend));
    controller.set_page_size(chosen.page_size);
    controller.set_limits(chosen.result_rows, chosen.history);
    controller.tree_options(&window, chosen.show_system, chosen.column_types);
    controller.load_pins();
    let exit_path = settings_path.clone();
    {
        // Every change is saved at once, from what the window shows.
        let weak = window.as_weak();
        let handler = Rc::clone(&controller);
        let save = Rc::new(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut current = settings_ui::read(&w);
            if let Some((server, database)) = handler.last_target() {
                current.last_server = Some(server);
                current.last_database = database;
            }
            handler.tree_options(&w, current.show_system, current.column_types);
            w.set_inspector_visible(current.details_panel);
            handler.set_page_size(current.page_size);
            handler.set_limits(current.result_rows, current.history);
            if let Some(p) = settings_path.as_deref() {
                settings::save(p, &current);
            }
        });
        let on_theme = Rc::clone(&save);
        window.on_theme_changed(move |_| on_theme());
        let on_split = Rc::clone(&save);
        window.on_split_moved(move |_| on_split());
        let on_change = Rc::clone(&save);
        window.on_settings_changed(move || on_change());
        // Restore defaults: every preference back to its first-start value, then saved.
        let weak = window.as_weak();
        let told = Rc::clone(&controller);
        window.on_settings_restore(move || {
            let Some(w) = weak.upgrade() else { return };
            settings_ui::show(&w, &settings::Settings::default());
            save();
            told.notify(&w, "Every setting is back to its default.");
        });
        window
            .global::<ui::SettingsFind>()
            .on_hit(|text, query| settings_ui::hit(text.as_str(), query.as_str()));
    }
    controller::install(&window, Rc::clone(&controller));

    if chosen.reopen_last
        && let Some(server) = chosen.last_server
        && !chosen.last_database.is_empty()
    {
        controller.reopen(&window, server, &chosen.last_database);
    }
    if chosen.restore_tabs
        && let Some(p) = tabs_path.as_deref()
    {
        controller.restore_session(&window, session::load(p));
    }
    let outcome = window.run();
    // Remember the open tabs and where the session ended, for the next start.
    if let Some(p) = tabs_path.as_deref() {
        session::save(p, &controller.session(&window));
    }
    if let Some(p) = exit_path.as_deref() {
        let mut last = settings::load(p);
        last.last_server = controller.last_target().map(|(s, _)| s);
        last.last_database = controller.last_target().map(|(_, d)| d).unwrap_or_default();
        settings::save(p, &last);
    }
    // Closing Studio ends the process at once. Settings, servers and history are written as they
    // change, so nothing is pending; but a connection still being opened (a host that does not
    // answer) or a query still running would otherwise hold the runtime's threads, and Studio
    // would linger in the task manager with no window.
    if let Err(error) = &outcome {
        eprintln!("NusaDB Studio: {error}");
    }
    tunnel::close_all();
    std::process::exit(i32::from(outcome.is_err()));
}
