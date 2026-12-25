// SPDX-License-Identifier: GPL-3.0-only
//! "Forgot PIN?": the library, presets and LUTs go first, the app lock last.
//!
//! That a reset has started is written down before anything else, in a file that survives the app
//! being killed. The lock only comes off when the rest is done, and a reset that was cut off is
//! finished at the next start, before a window shows (main.rs).

use std::path::PathBuf;

use crate::data::{guard, lock, paths, settings::Settings};

fn marker() -> PathBuf {
    paths::files_dir().join("reset-started")
}

/// Makes a file made or removed next to the marker survive a power cut.
fn sync_dir() {
    if let Some(d) = marker().parent().and_then(|d| std::fs::File::open(d).ok()) {
        let _ = d.sync_all();
    }
}

/// A reset was started and not finished.
pub fn pending() -> bool {
    marker().exists()
}

/// Writes down that a reset has started. False: it can't be, so nothing may be deleted yet.
pub fn begin() -> bool {
    let ok = guard::write_private(&marker(), b"1").is_ok();
    sync_dir();
    if ok {
        test_kill("started");
    }
    ok
}

/// The right PIN was given after all (a reset that couldn't delete everything): what is left stays.
pub fn cancel() {
    if pending() {
        let _ = std::fs::remove_file(marker());
        sync_dir();
    }
}

/// Test builds: CTRL_TEST_RESET_KILL=<step> ends the app on the spot at that step.
fn test_kill(step: &str) {
    if crate::hook!("CTRL_TEST_RESET_KILL").as_deref() == Ok(step) {
        std::process::abort();
    }
}

/// Does the whole reset. False: something couldn't be deleted (or the start couldn't be written
/// down); the lock is still on.
pub async fn run() -> bool {
    if !begin() {
        return false;
    }
    if !tokio::task::spawn_blocking(erase).await.unwrap_or(false) {
        return false;
    }
    test_kill("erased");
    Settings::load().reset_all();
    if !lock::reset().await {
        return false;
    }
    test_kill("unlocked");
    crate::intact::forget(&paths::files_dir());
    cancel();
    true
}

/// Everything in the app's own folders except the lock's state and the marker.
fn erase() -> bool {
    [paths::files_dir(), paths::cache_dir()].iter().all(|d| {
        // A thumbnail still being written can get in the way once.
        (0..5).any(|n| {
            std::thread::sleep(std::time::Duration::from_millis(200 * n.min(1)));
            empty(d)
        })
    })
}

fn empty(d: &std::path::Path) -> bool {
    let Ok(list) = std::fs::read_dir(d) else { return false };
    let mut all = true;
    for e in list.flatten() {
        if matches!(e.file_name().to_str(), Some("reset-started" | "lock.json" | "lock.json.copy" | "lock.json.tries" | "lock.json.writer")) {
            continue;
        }
        let p = e.path();
        let gone = if e.file_type().is_ok_and(|t| t.is_dir()) { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
        all &= gone.is_ok() || !p.exists();
    }
    all
}
