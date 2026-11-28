//! Debug builds only: several counters on one computer, for testing
//! multi-counter sync. Start each window with `DIWAN_PROFILE=<name>` and it
//! keeps its own database, photos and backups under
//! `<app data>/profiles/<name>/`, and counts as its own device for the
//! licence. A release build ignores the variable, so a shop can never split
//! its data by accident.

use std::path::PathBuf;

use tauri::{AppHandle, Manager, Runtime};

/// The profile name: letters, digits, `-` and `_`, at most 32 characters.
pub fn name() -> Option<String> {
    if !cfg!(debug_assertions) {
        return None;
    }
    let raw = std::env::var("DIWAN_PROFILE").ok()?;
    let raw = raw.trim();
    let valid = !raw.is_empty() && raw.len() <= 32 && raw.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    valid.then(|| raw.to_string())
}

/// Where this app keeps its data: `app_data_dir()`, or the profile's folder.
pub fn data_dir<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<PathBuf> {
    let base = app.path().app_data_dir()?;
    Ok(match name() {
        Some(profile) => base.join("profiles").join(profile),
        None => base,
    })
}
