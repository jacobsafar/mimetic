//! Mimetic, phase 1: a read-only overwatcher for AI coding threads.
pub mod decide;
pub mod engine;
pub mod extract;
pub mod hooks;
pub mod judge_cli;
pub mod ledger;
pub mod model;
pub mod providers;
pub mod t3;
pub mod transcript;
pub mod triage;
pub mod view;

pub fn db_path() -> std::path::PathBuf {
    std::env::var_os("MIMETIC_DB")
        .map(Into::into)
        .unwrap_or_else(|| {
            dirs::data_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join("mimetic")
                .join("ledger.db")
        })
}

pub fn port() -> u16 {
    std::env::var("MIMETIC_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(7457)
}
