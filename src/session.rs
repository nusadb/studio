//! The Query tabs that were open when Studio closed (Settings › General › Restore open tabs),
//! kept in `tabs.json` beside the other files. Only text and where it pointed: never results
//! and never passwords.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// One Query tab as it is remembered.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedTab {
    pub title: String,
    pub sql: String,
    /// The `.sql` file the tab belongs to, if any.
    #[serde(default)]
    pub path: Option<PathBuf>,
    /// The server id and database the tab ran against.
    #[serde(default)]
    pub server: Option<u32>,
    #[serde(default)]
    pub database: String,
}

/// The tabs and which one was in front.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub tabs: Vec<SavedTab>,
    #[serde(default)]
    pub active: usize,
}

/// A query saved to favourites: a name and its SQL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Favourite {
    pub name: String,
    pub sql: String,
}

/// `favourites.json` in the folder of `servers.json`.
#[must_use]
pub fn favourites_path(servers: &Path) -> PathBuf {
    servers.with_file_name("favourites.json")
}

/// The saved favourites; none when the file is missing or unreadable.
#[must_use]
pub fn load_favourites(path: &Path) -> Vec<Favourite> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Write the favourites.
///
/// # Errors
///
/// The I/O error when the file cannot be written.
pub fn save_favourites(path: &Path, favourites: &[Favourite]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_string_pretty(favourites).map_err(std::io::Error::other)?;
    std::fs::write(path, text)
}

/// `tabs.json` in the folder of `servers.json`.
#[must_use]
pub fn path_beside(servers: &Path) -> PathBuf {
    servers.with_file_name("tabs.json")
}

/// The remembered tabs; nothing when the file is missing or unreadable.
#[must_use]
pub fn load(path: &Path) -> Session {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Write the tabs; a failure only costs the convenience, so it is reported and ignored.
pub fn save(path: &Path, session: &Session) {
    let write = || -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = serde_json::to_string_pretty(session).map_err(std::io::Error::other)?;
        std::fs::write(path, text)
    };
    if let Err(error) = write() {
        eprintln!("nusadb-studio: cannot save the open tabs: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_survive_a_restart() {
        let dir = std::env::temp_dir().join(format!("nusadb-studio-tabs-{}", std::process::id()));
        let path = path_beside(&dir.join("servers.json"));
        assert_eq!(load(&path), Session::default(), "no file: no tabs");
        let session = Session {
            tabs: vec![SavedTab {
                title: "Sales".into(),
                sql: "SELECT 1;".into(),
                path: None,
                server: Some(1),
                database: "billing".into(),
            }],
            active: 0,
        };
        save(&path, &session);
        assert_eq!(load(&path), session);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
