//! Preferences that are not servers (the Settings screen and the theme switch). Kept in
//! `settings.json` next to `servers.json`. A missing or unreadable file, or a missing field,
//! means the default.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    /// `true` once the user picked the dark theme.
    #[serde(default)]
    pub dark: bool,
    /// SQL editor font size, in pixels.
    #[serde(default = "default_font")]
    pub editor_font: u32,
    /// Rows the Data screen loads per page.
    #[serde(default = "default_page")]
    pub page_size: usize,
    /// Show the details panel at start-up.
    #[serde(default)]
    pub details_panel: bool,
    /// Rows a query result keeps in the grid.
    #[serde(default = "default_result_rows")]
    pub result_rows: usize,
    /// Scripts the History tab keeps.
    #[serde(default = "default_history")]
    pub history: usize,
    /// Share of the Query screen's height the editor takes; the results get the rest.
    #[serde(default = "default_editor_share")]
    pub editor_share: f32,
    /// "light", "dark" or "system" (follow the operating system). Empty in files written
    /// before this setting existed: `dark` decides.
    #[serde(default)]
    pub theme: String,
    /// Row heights in the grids and the navigator: "compact", "normal" or "comfortable".
    #[serde(default = "default_density")]
    pub density: String,
    /// Line numbers beside the SQL editor.
    #[serde(default = "yes")]
    pub line_numbers: bool,
    /// Long lines wrap in the SQL editor.
    #[serde(default)]
    pub word_wrap: bool,
    /// Suggest names while typing.
    #[serde(default = "yes")]
    pub suggest: bool,
    /// Format SQL writes keywords in upper case (else lower case).
    #[serde(default = "yes")]
    pub keyword_upper: bool,
    /// A failing statement stops the rest of the script.
    #[serde(default = "yes")]
    pub stop_on_error: bool,
    /// Ask before destructive statements on development servers too.
    #[serde(default = "yes")]
    pub confirm_dev: bool,
    /// How the grids show NULL: "NULL", "null" or "empty".
    #[serde(default = "default_null")]
    pub null_text: String,
    /// Alternate row shading in the grids.
    #[serde(default = "yes")]
    pub striped: bool,
    /// CSV export separator: "comma", "semicolon" or "tab".
    #[serde(default = "default_separator")]
    pub csv_separator: String,
    /// CSV export starts with a header row.
    #[serde(default = "yes")]
    pub csv_header: bool,
    /// Navigator: list `information_schema`. Off by default: NusaDB's information_schema
    /// holds catalog views only, which the navigator does not list, so it showed as empty.
    /// (A new key, so the old default of `show_system: true` no longer applies.)
    #[serde(default, rename = "show_system_schemas")]
    pub show_system: bool,
    /// Navigator: column types beside column names.
    #[serde(default = "yes")]
    pub column_types: bool,
    /// Navigator: count the rows of every table when a Tables folder opens.
    #[serde(default)]
    pub count_rows: bool,
    /// Every statement commits on its own (else the editor opens a transaction).
    #[serde(default = "yes")]
    pub auto_commit: bool,
    /// Seconds a statement may run before the server cancels it; 0 for no limit.
    #[serde(default)]
    pub statement_timeout: u32,
    /// Seconds to wait for a server when connecting.
    #[serde(default = "default_connect")]
    pub connect_timeout: u32,
    /// Reopen the Query tabs that were open when Studio closed.
    #[serde(default = "yes")]
    pub restore_tabs: bool,
    /// Open the last database again at startup.
    #[serde(default = "yes")]
    pub reopen_last: bool,
    /// The database that was open last: server id and name.
    #[serde(default)]
    pub last_server: Option<u32>,
    #[serde(default)]
    pub last_database: String,
    /// Show the confirmation before leaving with unsaved edits or an open transaction.
    #[serde(default = "yes")]
    pub confirm_exit: bool,
}

const fn default_connect() -> u32 {
    8
}

const fn yes() -> bool {
    true
}

fn default_density() -> String {
    "normal".to_owned()
}

fn default_null() -> String {
    "NULL".to_owned()
}

fn default_separator() -> String {
    "comma".to_owned()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            dark: false,
            editor_font: default_font(),
            page_size: default_page(),
            details_panel: false,
            result_rows: default_result_rows(),
            history: default_history(),
            editor_share: default_editor_share(),
            theme: "light".to_owned(),
            density: default_density(),
            line_numbers: true,
            word_wrap: false,
            suggest: true,
            keyword_upper: true,
            stop_on_error: true,
            confirm_dev: true,
            null_text: default_null(),
            striped: true,
            csv_separator: default_separator(),
            csv_header: true,
            show_system: false,
            column_types: true,
            count_rows: false,
            auto_commit: true,
            statement_timeout: 0,
            connect_timeout: default_connect(),
            reopen_last: true,
            restore_tabs: true,
            last_server: None,
            last_database: String::new(),
            confirm_exit: true,
        }
    }
}

/// 0: keep every row; only a LIMIT in the SQL cuts a result.
const fn default_result_rows() -> usize {
    0
}

const fn default_history() -> usize {
    100
}

const fn default_editor_share() -> f32 {
    0.42
}

const fn default_font() -> u32 {
    13
}

const fn default_page() -> usize {
    200
}

impl Settings {
    /// Clamp values a hand-edited file could set out of range.
    #[must_use]
    pub fn sane(mut self) -> Self {
        self.editor_font = self.editor_font.clamp(10, 24);
        self.page_size = self.page_size.clamp(10, 10_000);
        // Older versions cut every result at 1,000 rows by default; the choices now are All
        // (only a LIMIT in the SQL cuts) or a large cap.
        if ![0, 10_000, 100_000, 1_000_000].contains(&self.result_rows) {
            self.result_rows = 0;
        }
        self.history = self.history.clamp(10, 5_000);
        if !self.editor_share.is_finite() {
            self.editor_share = default_editor_share();
        }
        // A split dragged shut stays shut for the session only: Studio opens with both
        // the editor and the results in view.
        if !(0.1..=0.9).contains(&self.editor_share) {
            self.editor_share = default_editor_share();
        }
        if !matches!(self.theme.as_str(), "light" | "dark" | "system") {
            self.theme = if self.dark { "dark" } else { "light" }.to_owned();
        }
        if !matches!(self.density.as_str(), "compact" | "normal" | "comfortable") {
            self.density = default_density();
        }
        if !matches!(self.null_text.as_str(), "NULL" | "null" | "empty") {
            self.null_text = default_null();
        }
        if ![0, 30, 300, 1800].contains(&self.statement_timeout) {
            self.statement_timeout = 0;
        }
        if ![5, 8, 15, 30].contains(&self.connect_timeout) {
            self.connect_timeout = default_connect();
        }
        if !matches!(self.csv_separator.as_str(), "comma" | "semicolon" | "tab") {
            self.csv_separator = default_separator();
        }
        self
    }
}

/// Where the settings live, beside the saved servers.
#[must_use]
pub fn path_beside(servers: &Path) -> PathBuf {
    servers.with_file_name("settings.json")
}

/// The saved settings, or the defaults.
#[must_use]
pub fn load(path: &Path) -> Settings {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Settings>(&text).ok())
        .unwrap_or_default()
        .sane()
}

/// Write `settings`; a failure only costs the preference, so it is reported and ignored.
pub fn save(path: &Path, settings: &Settings) {
    let write = || -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = serde_json::to_string_pretty(settings).map_err(std::io::Error::other)?;
        std::fs::write(path, text)
    };
    if let Err(error) = write() {
        eprintln!("nusadb-studio: cannot save settings: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::{Settings, load, path_beside, save};

    #[test]
    fn the_theme_choice_survives_a_restart_and_defaults_to_light() {
        let dir =
            std::env::temp_dir().join(format!("nusadb-studio-settings-{}", std::process::id()));
        let path = path_beside(&dir.join("servers.json"));
        assert!(!load(&path).dark, "no file: light");
        save(
            &path,
            &Settings {
                dark: true,
                page_size: 500,
                ..Settings::default()
            },
        );
        assert!(load(&path).dark);
        assert_eq!(load(&path).page_size, 500);
        assert_eq!(load(&path).editor_font, 13, "missing field: default");
        std::fs::write(&path, "not json").unwrap();
        assert!(!load(&path).dark, "unreadable: light");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn old_files_keep_their_theme_and_unknown_choices_fall_back() {
        let old: Settings = serde_json::from_str(r#"{"dark": true}"#).unwrap();
        let old = old.sane();
        assert_eq!(old.theme, "dark");
        assert!(old.line_numbers && old.suggest && old.stop_on_error && old.csv_header);
        let odd: Settings =
            serde_json::from_str(r#"{"theme": "neon", "null_text": "?", "csv_separator": "|"}"#)
                .unwrap();
        let odd = odd.sane();
        assert_eq!(odd.theme, "light");
        assert_eq!(odd.null_text, "NULL");
        assert_eq!(odd.csv_separator, "comma");
    }
}
