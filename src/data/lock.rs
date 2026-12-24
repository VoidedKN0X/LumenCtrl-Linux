// SPDX-License-Identifier: GPL-3.0-only
//! The app lock (LockVault.kt, AppLock.kt): an app PIN of its own. In LumenCtrl it is a screen lock:
//! it keeps the window closed to someone holding the phone. The library's files are not encrypted
//! with it (they are private files of this user, as on Android).
//!
//! - A random 32-byte vault key is kept in the keyring wrapped with a key stretched from the PIN
//!   (600,000 rounds of PBKDF2-SHA256), and only exists in memory while LumenCtrl is unlocked:
//!   opening it is how a PIN is checked. The PIN itself is never stored.
//! - Fingerprint unlock (fprintd) releases a second copy of the vault key kept in the keyring; the
//!   PIN is still needed after the phone restarts and at least every 72 hours.
//! - Wrong PINs: after 5 tries a wait of 30 seconds, doubling up to 15 minutes. The wait is measured
//!   on the monotonic clock and survives restarting the app or the phone.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

use aes_gcm::aead::{Aead, KeyInit};
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};

use crate::data::guard;

pub const PIN_MIN: usize = 6;
pub const PIN_MAX: usize = 12;
const ROUNDS: u32 = 600_000;
const MAX_TRIES: u32 = 5;
const PIN_EVERY_S: i64 = 72 * 3600;

static KEY: Mutex<Option<[u8; 32]>> = Mutex::new(None);
/// The lock screen is showing (or should): requests wait, nothing is sent.
static LOCKED: AtomicBool = AtomicBool::new(false);
static LEFT_AT: AtomicI64 = AtomicI64::new(0);
static LAST_CONFIRM: AtomicI64 = AtomicI64::new(0);
static EXPECT_RETURN: AtomicI64 = AtomicI64::new(0);
static UNLOCKED_ONCE: AtomicBool = AtomicBool::new(false);

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

fn now_s() -> i64 {
    gtk::glib::monotonic_time() / 1_000_000
}

fn boot_id() -> String {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default().trim().to_string()
}

/// Keyring calls give up after this: a keyring that never answers (or an unlock prompt nobody
/// sees) must not leave the app waiting for ever.
const KEYRING_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

/// One keyring request (guard.rs's one function). Err: it didn't answer, so nothing is known.
async fn kr(kind: &str, what: guard::Secret) -> Result<Option<Vec<u8>>, ()> {
    guard::ask_again();
    tokio::time::timeout(KEYRING_WAIT, guard::keyring(crate::app_id(), kind, what)).await.map_err(|_| ())?
}

async fn kr_put(kind: &str, label: &str, value: Vec<u8>) -> bool {
    kr(kind, guard::Secret::Put { label: label.to_string(), value }).await.is_ok()
}

async fn kr_delete(kind: &str) -> bool {
    kr(kind, guard::Secret::Delete).await.is_ok()
}

fn aes_seal(key: &[u8; 32], plain: &[u8]) -> Vec<u8> {
    let c = aes_gcm::Aes256Gcm::new_from_slice(key).expect("key");
    let mut iv = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut iv);
    let nonce = aes_gcm::Nonce::try_from(&iv[..]).expect("nonce");
    let mut out = iv.to_vec();
    out.extend(c.encrypt(&nonce, plain).expect("encrypt"));
    out
}

fn aes_open(key: &[u8; 32], data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 28 {
        return None;
    }
    let c = aes_gcm::Aes256Gcm::new_from_slice(key).ok()?;
    let nonce = aes_gcm::Nonce::try_from(&data[..12]).ok()?;
    c.decrypt(&nonce, &data[12..]).ok()
}


/// The key that wraps the vault key: the PIN stretched (PBKDF2), then, from version 2 on, keyed with
/// the pepper from the keyring (HMAC-SHA256, as one PBKDF2 round), so the wrapped key alone isn't
/// enough to try PINs against.
fn kek(pin: &str, salt: &[u8], pepper: Option<&[u8; 32]>) -> [u8; 32] {
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<sha2::Sha256>(pin.as_bytes(), salt, ROUNDS, &mut out);
    if let Some(p) = pepper {
        let mut mixed = [0u8; 32];
        pbkdf2::pbkdf2_hmac::<sha2::Sha256>(&out, p, 1, &mut mixed);
        guard::wipe(&mut out);
        out = mixed;
    }
    out
}

/// What [VaultFile::v] is for a key wrapped with the pepper.
const WITH_PEPPER: u32 = 2;

#[derive(Serialize, Deserialize, Default)]
struct VaultFile {
    salt: String,
    wrapped: String,
    pin_len: usize,
    /// 0 (releases before the pepper): PBKDF2 only. 2: with the keyring pepper.
    #[serde(default)]
    v: u32,
}

// ---------- State on disk (not secret) ----------

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct LockState {
    failed: u32,
    lockout_remaining_s: i64,
    lockout_base_s: i64,
    lockout_boot: String,
    pin_used_s: i64,
    pin_used_boot: String,
    #[serde(default)]
    app_lock: bool,
    #[serde(default)]
    fingerprint: bool,
}

/// The lock's own switches (kept with its state, not in the exportable settings file).
struct LockPrefs {
    app_lock: bool,
    app_lock_fingerprint: bool,
    lock_changes: bool,
    /// Seconds away before locking again; -1 = only when the app restarts.
    lock_timeout: i64,
}

fn prefs_load() -> LockPrefs {
    let s = load_state();
    LockPrefs { app_lock: s.app_lock, app_lock_fingerprint: s.fingerprint, lock_changes: false, lock_timeout: crate::data::settings::Settings::load().lock_timeout.secs() }
}

fn prefs_save(p: &LockPrefs) {
    let mut s = load_state();
    s.app_lock = p.app_lock;
    s.fingerprint = p.app_lock_fingerprint;
    save_state(&s);
}

/// Fingerprint unlock is on.
pub fn fingerprint_enabled() -> bool {
    prefs_load().app_lock_fingerprint
}

fn state_path() -> std::path::PathBuf {
    gtk::glib::user_data_dir().join("lumenctrl").join("lock.json")
}
fn load_state() -> LockState {
    std::fs::read(state_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}
fn save_state(s: &LockState) {
    let p = state_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = guard::write_private(&p, &serde_json::to_vec(s).unwrap_or_default());
}

// ---------- The keyring's copy of the lock state ----------

/// The keyring also knows that a lock is set and how many wrong PINs there were, so deleting
/// the app's files neither turns the lock off nor resets the wait.
fn mark_of(st: &LockState) -> guard::Mark {
    guard::Mark { on: enabled(), failed: st.failed, wait_ms: st.lockout_remaining_s.max(0) * 1000 }
}

async fn sync_mark() {
    let m = mark_of(&load_state());
    let _ = tokio::task::spawn_blocking(move || {
        if m.on {
            guard::mark_save(crate::app_id(), &m);
        } else {
            let _ = guard::mark_clear(crate::app_id());
        }
    })
    .await;
}

/// Call once at start (on a thread: it asks the keyring): brings the app's files and the keyring's copy in
/// line. A lock the keyring knows of is on even when the files are gone, and the larger wrong-PIN
/// count and wait win. A lock set by a release before this is written to the keyring here. With
/// a keyring that doesn't answer, the files are what counts, as before.
/// True when a lock was turned back on: the caller shows the lock screen.
pub fn reconcile() -> bool {
    let mut restored = false;
    guard::make_private(&state_path());
    let mut st = load_state();
    match guard::mark_load(crate::app_id()) {
        Ok(Some(m)) if m.on => {
            let mut changed = false;
            if !st.app_lock {
                st.app_lock = true;
                changed = true;
                restored = true;
            }
            if m.failed > st.failed {
                st.failed = m.failed;
                changed = true;
            }
            if m.wait_ms > st.lockout_remaining_s.max(0) * 1000 {
                st.lockout_remaining_s = (m.wait_ms + 999) / 1000;
                st.lockout_base_s = now_s();
                st.lockout_boot = boot_id();
                changed = true;
            }
            if changed {
                save_state(&st);
            }
        }
        Ok(_) if enabled() => {
            guard::mark_save(crate::app_id(), &mark_of(&st));
        }
        _ => {}
    }
    restored
}

// ---------- Public API ----------

pub fn enabled() -> bool {
    prefs_load().app_lock
}

pub fn is_open() -> bool {
    KEY.lock().unwrap().is_some()
}

/// LumenCtrl is locked: the lock screen shows and nothing is sent.
pub fn is_locked() -> bool {
    LOCKED.load(Ordering::SeqCst)
}

/// Too obvious PINs (all the same digit, or a run like 123456) are refused.
pub fn too_easy(pin: &str) -> bool {
    let distinct: std::collections::HashSet<char> = pin.chars().collect();
    distinct.len() == 1 || "0123456789012".contains(pin) || "9876543210987".contains(pin)
}

async fn store_pin(pin: &str, key: &[u8; 32]) -> bool {
    let mut salt = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut salt);
    let p = pin.to_string();
    // Without the pepper (a keyring that doesn't answer) nothing is stored: the old PIN stays.
    let Some(mut k) = tokio::task::spawn_blocking(move || guard::pepper(crate::app_id(), true).ok().flatten().map(|pepper| kek(&p, &salt, Some(&pepper)))).await.ok().flatten() else { return false };
    let wrapped = aes_seal(&k, key);
    guard::wipe(&mut k);
    let file = VaultFile { salt: b64().encode(salt), wrapped: b64().encode(wrapped), pin_len: pin.len(), v: WITH_PEPPER };
    kr_put("vault", "LumenCtrl app lock", serde_json::to_vec(&file).unwrap_or_default()).await
}

/// Turns the app lock on with [pin]: passwords are sealed from now on (unless background checks are on).
pub async fn set_up(pin: String) -> bool {
    let mut key = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut key);
    if !store_pin(&pin, &key).await {
        return false;
    }
    *KEY.lock().unwrap() = Some(key);
    let mut p = prefs_load();
    p.app_lock = true;
    prefs_save(&p);
    mark_pin_used();
    UNLOCKED_ONCE.store(true, Ordering::SeqCst);
    sync_mark().await;
    true
}

/// A new PIN for the same vault key (needs it open).
pub async fn change_pin(pin: String) -> bool {
    let Some(key) = *KEY.lock().unwrap() else { return false };
    let ok = store_pin(&pin, &key).await;
    if ok {
        mark_pin_used();
    }
    ok
}

/// The keyring no longer says that a lock is set. First of all, as that alone would bring the lock
/// back with no PIN that opens it. False: the keyring didn't answer.
async fn clear_mark() -> bool {
    guard::ask_again();
    tokio::task::spawn_blocking(|| guard::mark_clear(crate::app_id())).await.unwrap_or(false)
}

/// Turns the app lock off (after the PIN was checked): passwords are unsealed first.
/// False: the keyring didn't answer; the lock is still on and nothing changed.
#[must_use]
pub async fn disable() -> bool {
    if !clear_mark().await {
        return false;
    }
    let mut p = prefs_load();
    p.app_lock = false;
    p.app_lock_fingerprint = false;
    p.lock_changes = false;
    prefs_save(&p);
    kr_delete("vault").await;
    kr_delete("vault-bio").await;
    drop_key();
    LOCKED.store(false, Ordering::SeqCst);
    let _ = tokio::task::spawn_blocking(|| {
        guard::pepper_clear(crate::app_id());
    })
    .await;
    true
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum PinResult {
    Ok,
    Wrong,
    LockedOut,
    /// The keyring didn't answer, so the PIN couldn't be checked. Not counted.
    NoKeyring,
    /// What the PIN is checked with is gone from the keyring. The PIN isn't wrong; not counted.
    KeyGone,
}

/// One PIN check at a time: a second try (say, Enter on a keyboard while the first is still being
/// checked) waits its turn, and then sees the wait a wrong PIN before it may have started.
static PIN_GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Checks [pin] (slow on purpose). Every try is counted before it's checked.
pub async fn unlock_with_pin(pin: String) -> PinResult {
    let _gate = PIN_GATE.lock().await;
    if lockout_remaining() > 0 {
        return PinResult::LockedOut;
    }
    let file = match kr("vault", guard::Secret::Get).await {
        Ok(Some(b)) => serde_json::from_slice::<VaultFile>(&b).ok(),
        Ok(None) => None,
        Err(()) => return PinResult::NoKeyring,
    };
    let Some((file, salt, wrapped)) = file.and_then(|f| Some((b64().decode(&f.salt).ok()?, b64().decode(&f.wrapped).ok()?)).map(|(s, w)| (f, s, w))) else { return PinResult::KeyGone };
    let peppered = file.v >= WITH_PEPPER;
    let pepper = if peppered {
        match tokio::task::spawn_blocking(|| guard::pepper(crate::app_id(), false)).await.unwrap_or(Err(())) {
            Ok(Some(p)) => Some(p),
            Ok(None) => return PinResult::KeyGone,
            Err(()) => return PinResult::NoKeyring,
        }
    } else {
        None
    };
    let mut st = load_state();
    st.failed += 1;
    let fails = st.failed;
    save_state(&st);
    let pin2 = pin.clone();
    let Ok(mut k) = tokio::task::spawn_blocking(move || kek(&pin2, &salt, pepper.as_ref())).await else { return PinResult::Wrong };
    match aes_open(&k, &wrapped).and_then(|v| <[u8; 32]>::try_from(v.as_slice()).ok()) {
        Some(key) => {
            guard::wipe(&mut k);
            let mut st = load_state();
            st.failed = 0;
            st.lockout_remaining_s = 0;
            save_state(&st);
            *KEY.lock().unwrap() = Some(key);
            mark_pin_used();
            // A PIN from a release before the pepper is wrapped again with it (the old item stays
            // as it was when that doesn't work, and is tried again next time).
            if !peppered {
                let _ = store_pin(&pin, &key).await;
            }
            sync_mark().await;
            crate::data::reset::cancel();
            PinResult::Ok
        }
        None => {
            guard::wipe(&mut k);
            if fails >= MAX_TRIES {
                let shift = ((fails - MAX_TRIES) / MAX_TRIES).min(5);
                start_lockout((30i64 << shift).min(900));
            }
            sync_mark().await;
            PinResult::Wrong
        }
    }
}

fn mark_pin_used() {
    let mut st = load_state();
    st.pin_used_s = now_s();
    st.pin_used_boot = boot_id();
    save_state(&st);
}

/// The fingerprint may not be used now: after a restart, or 72 hours after the PIN was last used.
pub fn pin_required() -> bool {
    let st = load_state();
    st.pin_used_boot != boot_id() || now_s() - st.pin_used_s > PIN_EVERY_S
}

fn start_lockout(seconds: i64) {
    let mut st = load_state();
    st.lockout_remaining_s = seconds;
    st.lockout_base_s = now_s();
    st.lockout_boot = boot_id();
    save_state(&st);
}

/// Seconds of wrong-PIN wait left (0 when none). After a restart it continues from the last checkpoint.
pub fn lockout_remaining() -> i64 {
    let mut st = load_state();
    if st.lockout_remaining_s <= 0 {
        return 0;
    }
    let now = now_s();
    let rebooted = st.lockout_boot != boot_id() || now < st.lockout_base_s;
    let left = if rebooted { st.lockout_remaining_s } else { (st.lockout_remaining_s - (now - st.lockout_base_s)).max(0) };
    st.lockout_remaining_s = left;
    st.lockout_base_s = now;
    st.lockout_boot = boot_id();
    save_state(&st);
    left
}

/// Fingerprint unlock on: a copy of the vault key for fprintd to release.
pub async fn enable_fingerprint() -> bool {
    let Some(key) = *KEY.lock().unwrap() else { return false };
    if !kr_put("vault-bio", "LumenCtrl fingerprint unlock", key.to_vec()).await {
        return false;
    }
    let mut p = prefs_load();
    p.app_lock_fingerprint = true;
    prefs_save(&p);
    true
}

pub async fn disable_fingerprint() {
    kr_delete("vault-bio").await;
    let mut p = prefs_load();
    p.app_lock_fingerprint = false;
    prefs_save(&p);
}

/// After fprintd matched: opens the vault with the fingerprint copy.
pub async fn unlock_with_fingerprint() -> bool {
    if pin_required() || lockout_remaining() > 0 {
        return false;
    }
    let Ok(Some(v)) = kr("vault-bio", guard::Secret::Get).await else { return false };
    let Ok(key) = <[u8; 32]>::try_from(v.as_slice()) else { return false };
    *KEY.lock().unwrap() = Some(key);
    true
}

/// "Forgot PIN?": the vault and its copies go (servers and passwords are removed by the caller).
/// False: the keyring didn't answer; the lock is still on and nothing changed.
#[must_use]
pub async fn reset() -> bool {
    if !clear_mark().await {
        return false;
    }
    drop_key();
    let _ = std::fs::remove_file(state_path());
    let mut p = prefs_load();
    p.app_lock = false;
    p.app_lock_fingerprint = false;
    p.lock_changes = false;
    prefs_save(&p);
    kr_delete("vault").await;
    kr_delete("vault-bio").await;
    LOCKED.store(false, Ordering::SeqCst);
    let _ = tokio::task::spawn_blocking(|| {
        guard::pepper_clear(crate::app_id());
    })
    .await;
    true
}

/// The key leaves memory, overwritten first.
fn drop_key() {
    let mut k = KEY.lock().unwrap();
    if let Some(key) = k.as_mut() {
        guard::wipe(key);
    }
    *k = None;
}

// ---------- Locking and unlocking the app ----------

/// Locks now: the key and every decrypted password leave memory.
pub fn lock() {
    if !enabled() {
        return;
    }
    LOCKED.store(true, Ordering::SeqCst);
    drop_key();
    LAST_CONFIRM.store(0, Ordering::SeqCst);
}

pub fn unlocked() {
    LOCKED.store(false, Ordering::SeqCst);
    LEFT_AT.store(0, Ordering::SeqCst);
    LAST_CONFIRM.store(now_s(), Ordering::SeqCst);
    UNLOCKED_ONCE.store(true, Ordering::SeqCst);
}

/// Opening a link in the browser doesn't count as leaving, unless away for more than 5 minutes.
pub fn expect_return() {
    EXPECT_RETURN.store(now_s(), Ordering::SeqCst);
}

pub fn left_app() {
    LEFT_AT.store(now_s(), Ordering::SeqCst);
}

/// Whether the lock screen should show now (at start, or after the "Lock again" time away).
pub fn needs_unlock() -> bool {
    if !enabled() {
        return false;
    }
    if is_locked() || !UNLOCKED_ONCE.load(Ordering::SeqCst) || !is_open() {
        return true;
    }
    let left = LEFT_AT.load(Ordering::SeqCst);
    if left == 0 {
        return false;
    }
    let away = now_s() - left;
    let expected = EXPECT_RETURN.swap(0, Ordering::SeqCst);
    if expected > 0 && left - expected < 5 && away < 300 {
        LEFT_AT.store(0, Ordering::SeqCst);
        return false;
    }
    let timeout = prefs_load().lock_timeout;
    if timeout < 0 {
        return false;
    }
    away >= timeout
}

/// Fingerprint check through fprintd (net.reactivated.Fprint), when the phone has it.
pub async fn verify_fingerprint() -> bool {
    use gtk::gio;
    let Ok(conn) = gio::bus_get_future(gio::BusType::System).await else { return false };
    let Ok(dev) = conn
        .call_future(Some("net.reactivated.Fprint"), "/net/reactivated/Fprint/Manager", "net.reactivated.Fprint.Manager", "GetDefaultDevice", None, None, gio::DBusCallFlags::NONE, 5000)
        .await
    else {
        return false;
    };
    let Some((path,)) = dev.get::<(gtk::glib::variant::ObjectPath,)>() else { return false };
    let path = path.as_str().to_string();
    let iface = "net.reactivated.Fprint.Device";
    let user = gtk::glib::user_name().to_string_lossy().to_string();
    if conn.call_future(Some("net.reactivated.Fprint"), &path, iface, "Claim", Some(&(user,).into()), None, gio::DBusCallFlags::NONE, 5000).await.is_err() {
        return false;
    }
    let (tx, rx) = async_channel::bounded::<bool>(1);
    #[allow(deprecated)]
    let sub = conn.signal_subscribe(Some("net.reactivated.Fprint"), Some(iface), Some("VerifyStatus"), Some(&path), None, gio::DBusSignalFlags::NONE, move |_, _, _, _, _, params| {
        if let Some((result, done)) = params.get::<(String, bool)>() {
            if done || result == "verify-match" {
                let _ = tx.try_send(result == "verify-match");
            }
        }
    });
    let started = conn.call_future(Some("net.reactivated.Fprint"), &path, iface, "VerifyStart", Some(&("any",).into()), None, gio::DBusCallFlags::NONE, 5000).await.is_ok();
    let ok = if started {
        match futures_util::future::select(Box::pin(rx.recv()), Box::pin(gtk::glib::timeout_future_seconds(30))).await {
            futures_util::future::Either::Left((r, _)) => r.unwrap_or(false),
            futures_util::future::Either::Right(_) => false,
        }
    } else {
        false
    };
    #[allow(deprecated)]
    conn.signal_unsubscribe(sub);
    let _ = conn.call_future(Some("net.reactivated.Fprint"), &path, iface, "VerifyStop", None, None, gio::DBusCallFlags::NONE, 5000).await;
    let _ = conn.call_future(Some("net.reactivated.Fprint"), &path, iface, "Release", None, None, gio::DBusCallFlags::NONE, 5000).await;
    ok
}

/// Whether fprintd has a fingerprint reader with an enrolled finger for this user.
pub async fn fingerprint_available() -> bool {
    use gtk::gio;
    let Ok(conn) = gio::bus_get_future(gio::BusType::System).await else { return false };
    let Ok(dev) = conn
        .call_future(Some("net.reactivated.Fprint"), "/net/reactivated/Fprint/Manager", "net.reactivated.Fprint.Manager", "GetDefaultDevice", None, None, gio::DBusCallFlags::NONE, 3000)
        .await
    else {
        return false;
    };
    let Some((path,)) = dev.get::<(gtk::glib::variant::ObjectPath,)>() else { return false };
    let user = gtk::glib::user_name().to_string_lossy().to_string();
    conn.call_future(Some("net.reactivated.Fprint"), path.as_str(), "net.reactivated.Fprint.Device", "ListEnrolledFingers", Some(&(user,).into()), None, gio::DBusCallFlags::NONE, 3000)
        .await
        .ok()
        .and_then(|v| v.get::<(Vec<String>,)>())
        .map(|(f,)| !f.is_empty())
        .unwrap_or(false)
}
