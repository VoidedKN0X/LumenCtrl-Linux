// SPDX-License-Identifier: GPL-3.0-only
//! The app lock (LockVault.kt, AppLock.kt): an app PIN of its own that encrypts the server passwords.
//!
//! - A random 32-byte vault key seals the passwords (AES-256-GCM). It is kept in the keyring wrapped
//!   with a key stretched from the PIN (600,000 rounds of PBKDF2-SHA256), and only exists in memory
//!   while LumenCtrl is unlocked. The PIN itself is never stored.
//! - Fingerprint unlock (fprintd) releases a second copy of the vault key kept in the keyring; the
//!   PIN is still needed after the phone restarts and at least every 72 hours.
//! - Wrong PINs: after 5 tries a wait of 30 seconds, doubling up to 15 minutes. The wait is measured
//!   on the monotonic clock and survives restarting the app or the phone.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

use aes_gcm::aead::{Aead, KeyInit};
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};

pub const PIN_MIN: usize = 6;
pub const PIN_MAX: usize = 12;
const SEALED: &str = "vault1:";
const ROUNDS: u32 = 600_000;
const MAX_TRIES: u32 = 5;
const PIN_EVERY_S: i64 = 72 * 3600;
/// "Confirm changes": one confirmation covers the next minute.
const CONFIRM_GRACE_S: i64 = 60;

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

fn attrs(kind: &str) -> HashMap<&'static str, String> {
    HashMap::from([("application", "com.vknxworks.LumenCtrl".to_string()), ("kind", kind.to_string())])
}

async fn kr_get(kind: &str) -> Option<Vec<u8>> {
    let kr = oo7::Keyring::new().await.ok()?;
    kr.unlock().await.ok();
    let items = kr.search_items(&attrs(kind)).await.ok()?;
    Some(items.first()?.secret().await.ok()?.to_vec())
}

async fn kr_put(kind: &str, label: &str, value: Vec<u8>) -> bool {
    let Ok(kr) = oo7::Keyring::new().await else { return false };
    kr.unlock().await.ok();
    kr.create_item(label, &attrs(kind), value, true).await.is_ok()
}

async fn kr_delete(kind: &str) {
    if let Ok(kr) = oo7::Keyring::new().await {
        let _ = kr.delete(&attrs(kind)).await;
    }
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

pub(crate) fn seal_bytes(key: &[u8; 32], plain: &[u8]) -> Vec<u8> {
    aes_seal(key, plain)
}
pub(crate) fn open_bytes(key: &[u8; 32], data: &[u8]) -> Option<Vec<u8>> {
    aes_open(key, data)
}

fn kek(pin: &str, salt: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<sha2::Sha256>(pin.as_bytes(), salt, ROUNDS, &mut out);
    out
}

#[derive(Serialize, Deserialize, Default)]
struct VaultFile {
    salt: String,
    wrapped: String,
    pin_len: usize,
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
    let _ = std::fs::write(p, serde_json::to_vec(s).unwrap_or_default());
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

pub fn is_sealed(v: &str) -> bool {
    v.starts_with(SEALED)
}

pub fn seal(plain: &str) -> Option<String> {
    let k = (*KEY.lock().unwrap())?;
    Some(format!("{SEALED}{}", b64().encode(aes_seal(&k, plain.as_bytes()))))
}

pub fn open(sealed: &str) -> Option<String> {
    let k = (*KEY.lock().unwrap())?;
    let raw = b64().decode(sealed.strip_prefix(SEALED)?).ok()?;
    String::from_utf8(aes_open(&k, &raw)?).ok()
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
    let k = tokio::task::spawn_blocking(move || kek(&p, &salt)).await.unwrap_or([0u8; 32]);
    let wrapped = aes_seal(&k, key);
    let file = VaultFile { salt: b64().encode(salt), wrapped: b64().encode(wrapped), pin_len: pin.len() };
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

/// Turns the app lock off (after the PIN was checked): passwords are unsealed first.
pub async fn disable() {
    kr_delete("vault").await;
    kr_delete("vault-bio").await;
    let mut p = prefs_load();
    p.app_lock = false;
    p.app_lock_fingerprint = false;
    p.lock_changes = false;
    prefs_save(&p);
    *KEY.lock().unwrap() = None;
    LOCKED.store(false, Ordering::SeqCst);
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum PinResult {
    Ok,
    Wrong,
    LockedOut,
}

/// Checks [pin] (slow on purpose). Every try is counted before it's checked.
pub async fn unlock_with_pin(pin: String) -> PinResult {
    if lockout_remaining() > 0 {
        return PinResult::LockedOut;
    }
    let mut st = load_state();
    st.failed += 1;
    let fails = st.failed;
    save_state(&st);
    let t0 = std::time::Instant::now();
    let dbg = std::env::var_os("ADCTRL_DEBUG").is_some();
    let Some(file) = kr_get("vault").await.and_then(|b| serde_json::from_slice::<VaultFile>(&b).ok()) else { return PinResult::Wrong };
    if dbg {
        eprintln!("vault read in {:?}", t0.elapsed());
    }
    let (Ok(salt), Ok(wrapped)) = (b64().decode(&file.salt), b64().decode(&file.wrapped)) else { return PinResult::Wrong };
    let k = tokio::task::spawn_blocking(move || kek(&pin, &salt)).await.unwrap_or([0u8; 32]);
    if dbg {
        eprintln!("key derived after {:?}", t0.elapsed());
    }
    match aes_open(&k, &wrapped).and_then(|v| <[u8; 32]>::try_from(v.as_slice()).ok()) {
        Some(key) => {
            let mut st = load_state();
            st.failed = 0;
            save_state(&st);
            *KEY.lock().unwrap() = Some(key);
            mark_pin_used();
            PinResult::Ok
        }
        None => {
            if fails >= MAX_TRIES {
                let shift = ((fails - MAX_TRIES) / MAX_TRIES).min(5);
                start_lockout((30i64 << shift).min(900));
            }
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
    let Some(v) = kr_get("vault-bio").await else { return false };
    let Ok(key) = <[u8; 32]>::try_from(v.as_slice()) else { return false };
    *KEY.lock().unwrap() = Some(key);
    true
}

/// "Forgot PIN?": the vault and its copies go (servers and passwords are removed by the caller).
pub async fn reset() {
    kr_delete("vault").await;
    kr_delete("vault-bio").await;
    *KEY.lock().unwrap() = None;
    let _ = std::fs::remove_file(state_path());
    let mut p = prefs_load();
    p.app_lock = false;
    p.app_lock_fingerprint = false;
    p.lock_changes = false;
    prefs_save(&p);
    LOCKED.store(false, Ordering::SeqCst);
}

// ---------- Locking and unlocking the app ----------

/// Locks now: the key and every decrypted password leave memory.
pub fn lock() {
    if !enabled() {
        return;
    }
    LOCKED.store(true, Ordering::SeqCst);
    *KEY.lock().unwrap() = None;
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

/// Requests wait here while LumenCtrl is locked.
pub async fn wait_unlocked() {
    while is_locked() {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
}

// ---------- "Confirm changes" ----------

type ConfirmRequest = tokio::sync::oneshot::Sender<bool>;
static CONFIRM_TX: Mutex<Option<async_channel::Sender<ConfirmRequest>>> = Mutex::new(None);
static CONFIRM_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The window answers confirmation requests (see ui::lock).
pub fn set_confirm_channel(tx: async_channel::Sender<ConfirmRequest>) {
    *CONFIRM_TX.lock().unwrap() = Some(tx);
}

/// Asks for the fingerprint or app PIN before a change, when "Confirm changes" is on. False when
/// cancelled, or when there's no window to ask in (the change is then not sent).
pub async fn confirm_change() -> bool {
    let p = prefs_load();
    if !(p.app_lock && p.lock_changes) {
        return true;
    }
    let _g = CONFIRM_LOCK.lock().await;
    let last = LAST_CONFIRM.load(Ordering::SeqCst);
    if last != 0 && now_s() - last < CONFIRM_GRACE_S {
        return true;
    }
    let Some(tx) = CONFIRM_TX.lock().unwrap().clone() else { return false };
    let (otx, orx) = tokio::sync::oneshot::channel();
    if tx.send(otx).await.is_err() {
        return false;
    }
    let ok = orx.await.unwrap_or(false);
    if ok {
        LAST_CONFIRM.store(now_s(), Ordering::SeqCst);
    }
    ok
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
