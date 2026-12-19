//! Companion DLLs: optional native add-ons loaded next to the script extender.
//!
//! A companion is loaded only when script_extender.cfg names it together with its SHA-256:
//!
//!     companions = se_ext_example.dll:0123...abcd (64 hex chars), other.dll:...
//!
//! (the mod manager writes this line when it installs a companion). The file must sit in the
//! script extender's own folder, have a plain file name (no path), match the hash exactly, and
//! export `se_companion_init`. Anything else is logged and skipped; with no `companions` line
//! nothing is loaded and the script extender behaves exactly as before.
//!
//! The companion gets a C table of services (`SeApi`) and returns 0 on success. It may only
//! call `sync_feed` / `register_lua` / `register_lua_battle` during `se_companion_init`; later calls are ignored.
//! Every key fed through `sync_feed` goes into `build::sync_tag`, so a player with a
//! companion (or with different companion settings) never shares a lobby with one without.
use crate::lua::{self, CFunction, LuaState};
use crate::log;
use core::ffi::{c_char, c_int, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

pub const API_VERSION: u32 = 1;

#[repr(C)]
pub struct SeApi {
    pub version: u32,
    pub size: u32,
    pub exe_base: usize,
    pub exe_size: usize,
    /// Log one line into script_extender.log (prefixed with the companion's file name).
    pub log: unsafe extern "C" fn(*const u8, usize),
    /// Value of a cfg key, copied into `out` (no NUL). Returns the full length, or -1 when absent.
    pub cfg_get: unsafe extern "C" fn(*const u8, usize, *mut u8, usize) -> isize,
    /// Run `cb(ctx)` with every other thread suspended and outside [start, start+len).
    /// Returns cb's value, or -1 when a thread would not leave the range (cb not run).
    pub freeze_patch: unsafe extern "C" fn(usize, usize, unsafe extern "C" fn(*mut c_void) -> i32, *mut c_void) -> i32,
    /// Report an installed patch (name, cfg key, address) to the crash reporter.
    pub note_patch: unsafe extern "C" fn(*const u8, usize, *const u8, usize, usize),
    /// Add key=value to the multiplayer sync tag (init only).
    pub sync_feed: unsafe extern "C" fn(*const u8, usize, *const u8, usize),
    /// Expose a native as a Lua global in every script VM (init only).
    pub register_lua: unsafe extern "C" fn(*const u8, usize, CFunction),
    /// The game's Lua C functions, for the companion's own natives.
    pub lua: *const LuaFns,
    /// Expose a native as a Lua global in every globals table, battle scripts included (init
    /// only). Use only for natives that are safe outside the campaign model. Appended after
    /// `lua`: a companion checks `size` before using it.
    pub register_lua_battle: unsafe extern "C" fn(*const u8, usize, CFunction),
}

/// Stable (repr(C)) copy of the Lua functions a companion native needs. Field order is ABI:
/// only ever append, and bump API_VERSION when doing so.
#[repr(C)]
pub struct LuaFns {
    pub gettop: unsafe extern "C" fn(*mut LuaState) -> c_int,
    pub settop: unsafe extern "C" fn(*mut LuaState, c_int),
    pub type_: unsafe extern "C" fn(*mut LuaState, c_int) -> c_int,
    pub pushnil: unsafe extern "C" fn(*mut LuaState),
    pub pushboolean: unsafe extern "C" fn(*mut LuaState, c_int),
    pub pushinteger: unsafe extern "C" fn(*mut LuaState, isize),
    /// lua_Number is a 32-bit float in this game.
    pub pushnumber: unsafe extern "C" fn(*mut LuaState, f32),
    pub pushlstring: unsafe extern "C" fn(*mut LuaState, *const c_char, usize),
    pub toboolean: unsafe extern "C" fn(*mut LuaState, c_int) -> c_int,
    pub tointeger: unsafe extern "C" fn(*mut LuaState, c_int) -> isize,
    pub tonumber: unsafe extern "C" fn(*mut LuaState, c_int) -> f32,
    pub tolstring: unsafe extern "C" fn(*mut LuaState, c_int, *mut usize) -> *const c_char,
    pub touserdata: unsafe extern "C" fn(*mut LuaState, c_int) -> *mut c_void,
}

static LUA_FNS: OnceLock<LuaFns> = OnceLock::new();

type InitFn = unsafe extern "C" fn(*const SeApi) -> i32;

static INIT_OPEN: AtomicBool = AtomicBool::new(false);
static SYNC: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
static NATIVES: Mutex<Vec<(&'static str, CFunction)>> = Mutex::new(Vec::new());
static BATTLE_NATIVES: Mutex<Vec<(&'static str, CFunction)>> = Mutex::new(Vec::new());
static CURRENT: Mutex<String> = Mutex::new(String::new());

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match m.lock() { Ok(g) => g, Err(p) => p.into_inner() }
}

unsafe fn text<'a>(p: *const u8, n: usize) -> Option<&'a str> {
    if p.is_null() || n > 4096 { return None; }
    core::str::from_utf8(core::slice::from_raw_parts(p, n)).ok()
}

unsafe extern "C" fn api_log(p: *const u8, n: usize) {
    if let Some(s) = text(p, n) { log!("[{}] {s}", lock(&CURRENT)); }
}

unsafe extern "C" fn api_cfg_get(k: *const u8, kn: usize, out: *mut u8, cap: usize) -> isize {
    let Some(key) = text(k, kn) else { return -1 };
    let Some(v) = crate::build::config_value(key) else { return -1 };
    if !out.is_null() {
        let n = v.len().min(cap);
        core::ptr::copy_nonoverlapping(v.as_ptr(), out, n);
    }
    v.len() as isize
}

unsafe extern "C" fn api_freeze_patch(start: usize, len: usize, cb: unsafe extern "C" fn(*mut c_void) -> i32, ctx: *mut c_void) -> i32 {
    let ctx = ctx as usize;
    match crate::freeze::with_threads_frozen(start, len, || cb(ctx as *mut c_void)) {
        Ok(r) => r,
        Err(e) => { log!("[{}] freeze_patch at 0x{start:x} refused: {e}", lock(&CURRENT)); -1 }
    }
}

unsafe extern "C" fn api_note_patch(n: *const u8, nn: usize, k: *const u8, kn: usize, addr: usize) {
    let (Some(name), Some(key)) = (text(n, nn), text(k, kn)) else { return };
    // the crash reporter keeps &'static names; companions install a handful of patches once
    let name: &'static str = Box::leak(name.to_string().into_boxed_str());
    let key: &'static str = Box::leak(key.to_string().into_boxed_str());
    crate::crash::hook_installed(name, key, addr);
}

unsafe extern "C" fn api_sync_feed(k: *const u8, kn: usize, v: *const u8, vn: usize) {
    if !INIT_OPEN.load(Ordering::Acquire) { return; }
    let (Some(key), Some(val)) = (text(k, kn), text(v, vn)) else { return };
    lock(&SYNC).push((key.to_string(), val.to_string()));
}

unsafe fn native_name(n: *const u8, nn: usize) -> Option<&'static str> {
    if !INIT_OPEN.load(Ordering::Acquire) { return None; }
    let name = text(n, nn)?;
    if name.is_empty() || name.len() > 64 || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return None;
    }
    Some(Box::leak(name.to_string().into_boxed_str()))
}

unsafe extern "C" fn api_register_lua(n: *const u8, nn: usize, f: CFunction) {
    if let Some(name) = native_name(n, nn) { lock(&NATIVES).push((name, f)); }
}

unsafe extern "C" fn api_register_lua_battle(n: *const u8, nn: usize, f: CFunction) {
    if let Some(name) = native_name(n, nn) { lock(&BATTLE_NATIVES).push((name, f)); }
}

#[link(name = "bcrypt")]
extern "system" {
    fn BCryptHash(alg: usize, secret: *const u8, secret_len: u32, input: *const u8, input_len: u32, out: *mut u8, out_len: u32) -> i32;
}
#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(h: *mut c_void, name: *const u8) -> *mut c_void;
    fn FreeLibrary(h: *mut c_void) -> i32;
    fn GetModuleHandleExW(flags: u32, name: *const u16, out: *mut *mut c_void) -> i32;
}
/// Windows 10+ pseudo-handle for the SHA-256 provider.
const BCRYPT_SHA256_ALG_HANDLE: usize = 0x41;
const GET_MODULE_HANDLE_EX_FLAG_PIN: u32 = 0x1;

pub(crate) fn sha256(data: &[u8]) -> Option<[u8; 32]> {
    let mut out = [0u8; 32];
    let st = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, core::ptr::null(), 0, data.as_ptr(), data.len() as u32, out.as_mut_ptr(), 32) };
    (st == 0).then_some(out)
}

fn parse_hex32(s: &str) -> Option<[u8; 32]> {
    let s = s.trim();
    if s.len() != 64 { return None; }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// `name.dll:hash` entries of the cfg line; names must be plain `*.dll` file names.
pub fn parse_list(line: &str) -> Vec<(String, [u8; 32])> {
    line.split(',')
        .filter_map(|e| {
            let (name, hash) = e.trim().split_once(':')?;
            let name = name.trim();
            let plain = !name.is_empty()
                && name.len() <= 64
                && name.to_ascii_lowercase().ends_with(".dll")
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
                && !name.contains("..");
            if !plain { return None; }
            Some((name.to_string(), parse_hex32(hash)?))
        })
        .collect()
}

/// Called once from bootstrap, after the script extender's own patches and before the Lua hook.
pub fn install(base: usize, size: usize) {
    let Some(line) = crate::build::config_value("companions") else { return };
    let list = parse_list(&line);
    if list.is_empty() {
        log!("companions: cfg line present but no valid name:sha256 entry; nothing loaded");
        return;
    }
    let Some(dir) = crate::process::self_dir() else { return };
    let Some(a) = lua::api() else { return };
    let fns = LUA_FNS.get_or_init(|| LuaFns {
        gettop: a.gettop, settop: a.settop, type_: a.type_, pushnil: a.pushnil, pushboolean: a.pushboolean,
        pushinteger: a.pushinteger, pushnumber: a.pushnumber, pushlstring: a.pushlstring, toboolean: a.toboolean,
        tointeger: a.tointeger, tonumber: a.tonumber, tolstring: a.tolstring, touserdata: a.touserdata,
    });
    for (name, want) in list {
        *lock(&CURRENT) = name.clone();
        let path = dir.join(&name);
        let Ok(bytes) = std::fs::read(&path) else {
            log!("companion {name}: file not found next to the script extender; skipped");
            continue;
        };
        if sha256(&bytes) != Some(want) {
            log!("companion {name}: SHA-256 does not match the cfg; skipped");
            continue;
        }
        let wide: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain(Some(0)).collect();
        let h = unsafe { LoadLibraryW(wide.as_ptr()) };
        if h.is_null() {
            log!("companion {name}: LoadLibrary failed; skipped");
            continue;
        }
        let init = unsafe { GetProcAddress(h, b"se_companion_init\0".as_ptr()) };
        if init.is_null() {
            log!("companion {name}: no se_companion_init export; unloaded");
            unsafe { FreeLibrary(h) };
            continue;
        }
        let api = SeApi {
            version: API_VERSION,
            size: core::mem::size_of::<SeApi>() as u32,
            exe_base: base,
            exe_size: size,
            log: api_log,
            cfg_get: api_cfg_get,
            freeze_patch: api_freeze_patch,
            note_patch: api_note_patch,
            sync_feed: api_sync_feed,
            register_lua: api_register_lua,
            lua: fns as *const LuaFns,
            register_lua_battle: api_register_lua_battle,
        };
        let (sync_before, natives_before) = (lock(&SYNC).len(), lock(&NATIVES).len());
        INIT_OPEN.store(true, Ordering::Release);
        let _g = crate::crash::enter("companion_init");
        let rc = unsafe { core::mem::transmute::<*mut c_void, InitFn>(init)(&api) };
        INIT_OPEN.store(false, Ordering::Release);
        if rc != 0 {
            // a refused companion contributes nothing; its patches (if any) are its own business to undo
            lock(&SYNC).truncate(sync_before);
            lock(&NATIVES).truncate(natives_before);
            log!("companion {name}: init returned {rc}; its sync keys and natives were dropped");
            continue;
        }
        // never unloaded: its code may be patched into the game
        let mut pinned = core::ptr::null_mut();
        unsafe { GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_PIN, wide.as_ptr(), &mut pinned) };
        log!("companion {name}: loaded ({} sync keys, {} natives)", lock(&SYNC).len() - sync_before, lock(&NATIVES).len() - natives_before);
    }
    lock(&CURRENT).clear();
}

/// Feed every companion key into the sync tag, sorted so the order never depends on load order.
pub fn feed_sync(feed: &mut dyn FnMut(&str)) {
    let mut keys = lock(&SYNC).clone();
    keys.sort();
    for (k, v) in keys {
        feed("companion:");
        feed(&k);
        feed(&v);
    }
}

/// Register the companions' natives into one Lua VM (called from hook.rs with the others).
pub unsafe fn register(l: *mut LuaState) {
    let natives = lock(&NATIVES).clone();
    for (name, f) in natives {
        lua::set_global_fn(l, name, f);
    }
}

/// Register the companions' battle-safe natives into one globals table (hook.rs calls this once
/// per globals table, battle scripts included).
pub unsafe fn register_battle(l: *mut LuaState) -> usize {
    let natives = lock(&BATTLE_NATIVES).clone();
    for (name, f) in &natives {
        lua::set_global_fn(l, name, *f);
    }
    natives.len()
}

/// Any battle-safe companion natives at all (hook.rs skips the per-table work when none).
pub fn has_battle_natives() -> bool { !lock(&BATTLE_NATIVES).is_empty() }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_parsing() {
        let h = "ab".repeat(32);
        let got = parse_list(&format!(" se_ext_a.dll:{h} , ../evil.dll:{h}, b.exe:{h}, c.dll:12, dir\\d.dll:{h}, e.dll : {h}"));
        let names: Vec<_> = got.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["se_ext_a.dll", "e.dll"]);
        assert_eq!(got[0].1, [0xab; 32]);
    }

    #[test]
    fn hex_rejects_bad_input() {
        assert!(parse_hex32(&"zz".repeat(32)).is_none());
        assert!(parse_hex32(&"00".repeat(31)).is_none());
        assert_eq!(parse_hex32(&"0f".repeat(32)), Some([0x0f; 32]));
    }
}
