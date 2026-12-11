//! Victory points on minor settlements (feat/victory-points, worker victorypoints, Dec 2026).
//! Notes: 190Expanded Beta\Output\Batch1210\VictoryPoints\VP_PLAN.md section 8.
//!
//! H1 (this file, TEST stage): the campaign battle setup FUN_141853410 gives the attacker a
//! "capture settlement" victory condition and the defender its victory-point tickets only when
//! the settlement is walled: `FUN_141b22f10(settlement)` = bonus value 0xa8 / 0xa7 > 0 on the
//! settlement's region. FUN_141b22f10 has 25 callers, so only the call at exe+0x185366a (inside
//! FUN_141853410) is redirected to `walled_for_vp`, which returns the original answer, or true
//! when the cfg switch is on. The battle type is decided elsewhere and stays unfortified.
//!
//! cfg `victory_points` (default 1 = installed; 0 = not installed, vanilla). Changes the battle
//! simulation, so the key is in build::sync_tag.

use crate::log;
use core::ffi::c_void;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

type P = *mut c_void;

pub const KEY: &str = "victory_points";

const ANCHOR_RVA: usize = 0x185365e; // cmp byte [rcx+0x11d],0 ; jne ; mov rcx,rbx ; call FUN_141b22f10 ; test al,al ...
const ANCHOR: [u8; 32] = [
    0x80, 0xb9, 0x1d, 0x01, 0x00, 0x00, 0x00, 0x75, 0x11, 0x48, 0x8b, 0xcb, 0xe8, 0xa1, 0xf8, 0x2c, 0x00, 0x84, 0xc0, 0x74,
    0x05, 0x40, 0xb7, 0x01, 0xeb, 0x03, 0x40, 0x32, 0xff, 0x49, 0x8b, 0x44,
];
const SITE_RVA: usize = 0x185366a; // the `call FUN_141b22f10` (anchor offset 12)
const WALLED_RVA: usize = 0x1b22f10;

static ORIG: AtomicUsize = AtomicUsize::new(0);
static CALLS: AtomicU64 = AtomicU64::new(0);
static FORCED: AtomicU64 = AtomicU64::new(0);
/// last campaign setup check forced an unwalled settlement (consumed by the first tick of the next battle)
static PENDING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static STATE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// cfg read once: installed this session? (default on; "0" = off)
pub fn cfg_enabled() -> bool {
    static C: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *C.get_or_init(|| crate::build::config_value(KEY).as_deref() != Some("0"))
}

unsafe extern "C" fn walled_for_vp(settlement: P) -> u8 {
    let n = CALLS.fetch_add(1, Ordering::Relaxed);
    let orig: unsafe extern "C" fn(P) -> u8 = core::mem::transmute(ORIG.load(Ordering::Relaxed));
    let r = orig(settlement);
    if n < 32 { log!("victory: setup walled check settlement={:p} walled={}", settlement, r); }
    PENDING.store(r == 0, Ordering::Relaxed);
    if r != 0 { return 1; }
    FORCED.fetch_add(1, Ordering::Relaxed);
    1
}

unsafe fn install_h1(b: usize) -> Result<(), String> {
    use crate::engineguard::{alloc_near, bytes_at, make_executable, write_code_for};
    match bytes_at::<32>(b + ANCHOR_RVA) {
        Some(x) if x == ANCHOR => {}
        Some(x) => return Err(format!("anchor bytes at exe+{ANCHOR_RVA:#x} differ ({:02x?})", &x[..])),
        None => return Err(format!("exe+{ANCHOR_RVA:#x} not readable")),
    }
    let site = b + SITE_RVA;
    ORIG.store(b + WALLED_RVA, Ordering::Relaxed);
    let page = alloc_near(site).ok_or("no free page within rel32 reach")?;
    // mov rax, imm64 ; jmp rax   (rax is free at a call target)
    let mut code = vec![0x48, 0xb8];
    code.extend_from_slice(&(walled_for_vp as *const () as u64).to_le_bytes());
    code.extend_from_slice(&[0xff, 0xe0]);
    core::ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len());
    make_executable(page, code.len());
    let rel = page as i64 - (site as i64 + 5);
    if rel < i32::MIN as i64 || rel > i32::MAX as i64 { return Err("stub out of rel32 reach".into()); }
    let mut patch = [0xe8u8, 0, 0, 0, 0];
    patch[1..].copy_from_slice(&(rel as i32).to_le_bytes());
    write_code_for("victory_points_h1", KEY, site, &patch)
}

// --------------------------------------------------------------------------------------------
// DIAG (test only, cfg victory_points_diag=1): the battle tick calls the per-alliance ticket drain
// FUN_14202a4c0(alliance) at exe+0x2181b2a. The wrapper runs it, then every DIAG_EVERY calls logs
// read-only: battle B = [[alliance+8]+0x400]+0x150 (state +0x28, alliances +0x150/+0x14c, manager
// +0x1ad0.., victory slot +0x1ae8, counts ptr +0x1b08), timer [B+0x10] +0xdc/+0xe0, tickets +0xb4.
// --------------------------------------------------------------------------------------------

const DRAIN_ANCHOR_RVA: usize = 0x2181b1e;
const DRAIN_ANCHOR: [u8; 24] = [
    0x48, 0x8d, 0x1c, 0xfe, 0x48, 0x3b, 0xf3, 0x74, 0x1e, 0x48, 0x8b, 0x0e, 0xe8, 0x91, 0x89, 0xea, 0xff, 0x48, 0x83, 0xc6,
    0x08, 0x48, 0x3b, 0xf3,
];
const DRAIN_SITE_RVA: usize = 0x2181b2a;
const DRAIN_RVA: usize = 0x202a4c0;
const DIAG_EVERY: u64 = 200;
static ORIG_DRAIN: AtomicUsize = AtomicUsize::new(0);
static DRAIN_CALLS: AtomicU64 = AtomicU64::new(0);
static BASE: AtomicUsize = AtomicUsize::new(0);
static LAST_SCAN_B: AtomicUsize = AtomicUsize::new(0);

pub fn diag_enabled() -> bool {
    static C: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *C.get_or_init(|| crate::build::config_value("victory_points_diag").as_deref() == Some("1"))
}

unsafe fn rq(p: usize) -> Option<usize> { crate::engineguard::bytes_at::<8>(p).map(usize::from_le_bytes) }
unsafe fn rd(p: usize) -> Option<u32> { crate::engineguard::bytes_at::<4>(p).map(u32::from_le_bytes) }

/// "rva" for a pointer into the exe image, else the raw value
fn rel(v: usize) -> String {
    let b = BASE.load(Ordering::Relaxed);
    if v >= b && v < b + 0x600_0000 { format!("exe+{:#x}", v - b) } else { format!("{v:#x}") }
}

unsafe fn diag_dump(alliance: usize, n: u64) {
    let Some(b) = rq(alliance + 8).and_then(|x| rq(x + 0x400)).and_then(|x| rq(x + 0x150)) else { return };
    let n_all = rd(b + 0x14c).unwrap_or(0);
    let mut s = format!("victory diag: B={b:#x} state={:?} alliances={n_all} clock[+0x38]={:?}", rd(b + 0x28), rd(b + 0x38).map(f32::from_bits));
    if let Some(t) = rq(b + 0x10) {
        s += &format!(" timer[+0xdc]={:?} timeout_winner={:?}",
            rd(t + 0xdc).map(f32::from_bits), rd(t + 0xe0).map(|v| v as i32));
    }
    if let Some(arr) = rq(b + 0x150) {
        for i in 0..n_all.min(4) as usize {
            if let Some(a) = rq(arr + i * 8) {
                s += &format!(" | A{i}={a:#x} idx={:?} tickets={:?}", rd(a + 0x28), rd(a + 0xb4));
            }
        }
    }
    if let Some(c) = rq(b + 0x1b08) { s += &format!(" | vp_counts={:?},{:?}", rd(c), rd(c + 4)); }
    crate::log!("{s}");
    // capture-location manager B+0x1ad0: raw qwords, and for pointer fields the first qword (vtable?)
    let mut m = String::from("victory diag: mgr");
    for off in (0x1ad0..0x1b40usize).step_by(8) {
        let Some(v) = rq(b + off) else { continue };
        m += &format!(" +{off:#x}={}", rel(v));
        if v > 0x10000 && v < 0x7fff_ffff_ffff {
            if let Some(f) = rq(v) { m += &format!("(->{})", rel(f)); }
        }
    }
    crate::log!("{m}");
    // vectors {u32 cap, u32 count, ptr} anywhere in B[0..0x1c00] with 2..=200 entries whose first element is
    // an object with an exe vtable: log once per battle (count, first 3 element vtables, their +0x5c/+0x60)
    if LAST_SCAN_B.swap(b, Ordering::Relaxed) != b || n % (DIAG_EVERY * 10) == 0 {
        let img = BASE.load(Ordering::Relaxed);
        let in_img = |v: usize| v >= img && v < img + 0x600_0000;
        for off in (0..0x1c00usize).step_by(8) {
            let (Some(cc), Some(p)) = (rq(b + off), rq(b + off + 8)) else { continue };
            let (cap, cnt) = ((cc & 0xffff_ffff) as u32, (cc >> 32) as u32);
            if !(2..=200).contains(&cnt) || cap < cnt || p < 0x10000 || p > 0x7fff_ffff_ffff { continue }
            let Some(e0) = rq(p) else { continue };
            if !rq(e0).is_some_and(in_img) { continue }
            let mut l = format!("victory diag: vec B+{off:#x} n={cnt}");
            for i in 0..cnt.min(3) as usize {
                let Some(e) = rq(p + i * 8) else { break };
                l += &format!(" [{i}] vt={} 5c={:?} 60={:?} a8={}", rel(rq(e).unwrap_or(0)),
                    rd(e + 0x5c).map(|x| x as i32), rd(e + 0x60).map(|x| x as i32), rel(rq(e + 0xa8).unwrap_or(0)));
            }
            crate::log!("{l}");
        }
    }
    // capture-location list B+0x1b10 (found 11 Dec): every element's owner/holder each dump
    if let (Some(cc), Some(p)) = (rq(b + 0x1b10), rq(b + 0x1b18)) {
        let cnt = ((cc >> 32) as u32).min(64) as usize;
        let mut l = format!("victory diag: locs n={cnt}");
        for i in 0..cnt {
            let Some(e) = rq(p + i * 8) else { break };
            l += &format!(" {i}:{:?}/{:?}", rd(e + 0x5c).map(|x| x as i32), rd(e + 0x60).map(|x| x as i32));
        }
        crate::log!("{l}");
        if n % (DIAG_EVERY * 10) == 0 {
            let mut k = String::from("victory diag: loc types");
            for i in 0..cnt.min(40) {
                let Some(e) = rq(p + i * 8) else { break };
                let key = rq(e + 0xa8).and_then(|r| rec_key(r)).unwrap_or_default();
                let fl = crate::engineguard::bytes_at::<16>(e + 0x50).map(|x| format!("{:02x?}", x)).unwrap_or_default();
                k += &format!(" | {i}:{key} {fl}");
            }
            crate::log!("{k}");
        }
        // type records (+0xa8) of the first two: qwords, and any pointed-to text (utf8 / utf16 guess)
        if n % (DIAG_EVERY * 10) == 0 {
            for i in 0..cnt.min(2) {
                let Some(r) = rq(p + i * 8).and_then(|e| rq(e + 0xa8)) else { continue };
                let mut t = format!("victory diag: loc{i} rec={r:#x}");
                for off in (0..0x40usize).step_by(8) {
                    let Some(v) = rq(r + off) else { break };
                    t += &format!(" +{off:#x}={}", rel(v));
                    if v > 0x10000 && v < 0x7fff_ffff_ffff {
                        if let Some(bytes) = crate::engineguard::bytes_at::<32>(v) {
                            let a: String = bytes.iter().take_while(|&&c| c != 0).map(|&c| if (0x20..0x7f).contains(&c) { c as char } else { '.' }).collect();
                            let w: String = bytes.chunks(2).take_while(|c| c[0] != 0).map(|c| if c[1] == 0 && (0x20..0x7f).contains(&c[0]) { c[0] as char } else { '.' }).collect();
                            t += &format!("(\"{a}\"|\"{w}\")");
                        }
                    }
                }
                crate::log!("{t}");
            }
        }
    }
    // victory slot: the location's own fields (holder +0x5c/+0x60, type record +0xa8)
    if let Some(v) = rq(b + 0x1ae8).filter(|&v| v != 0) {
        crate::log!("victory diag: vslot={v:#x} vt={} +0x5c={:?} +0x60={:?} +0xa8={}",
            rel(rq(v).unwrap_or(0)), rd(v + 0x5c).map(|x| x as i32), rd(v + 0x60).map(|x| x as i32), rel(rq(v + 0xa8).unwrap_or(0)));
    }
}

unsafe extern "C" fn drain_wrap(alliance: P) {
    let orig: unsafe extern "C" fn(P) = core::mem::transmute(ORIG_DRAIN.load(Ordering::Relaxed));
    orig(alliance);
    if cfg_enabled() && !alliance.is_null() { vp_tick(alliance as usize); }
    let n = DRAIN_CALLS.fetch_add(1, Ordering::Relaxed);
    if diag_enabled() && n % DIAG_EVERY == 0 && !alliance.is_null() { diag_dump(alliance as usize, n); }
}

unsafe fn install_diag(b: usize) -> Result<(), String> {
    use crate::engineguard::{alloc_near, bytes_at, make_executable, write_code_for};
    match bytes_at::<24>(b + DRAIN_ANCHOR_RVA) {
        Some(x) if x == DRAIN_ANCHOR => {}
        Some(x) => return Err(format!("anchor bytes at exe+{DRAIN_ANCHOR_RVA:#x} differ ({:02x?})", &x[..])),
        None => return Err(format!("exe+{DRAIN_ANCHOR_RVA:#x} not readable")),
    }
    let site = b + DRAIN_SITE_RVA;
    ORIG_DRAIN.store(b + DRAIN_RVA, Ordering::Relaxed);
    let page = alloc_near(site).ok_or("no free page within rel32 reach")?;
    let mut code = vec![0x48, 0xb8];
    code.extend_from_slice(&(drain_wrap as *const () as u64).to_le_bytes());
    code.extend_from_slice(&[0xff, 0xe0]);
    core::ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len());
    make_executable(page, code.len());
    let rel = page as i64 - (site as i64 + 5);
    if rel < i32::MIN as i64 || rel > i32::MAX as i64 { return Err("stub out of rel32 reach".into()); }
    let mut patch = [0xe8u8, 0, 0, 0, 0];
    patch[1..].copy_from_slice(&(rel as i32).to_le_bytes());
    write_code_for("victory_points_diag", "victory_points_diag", site, &patch)
}


// --------------------------------------------------------------------------------------------
// Bar: the HUD's VictoryCapturePointContext getter (exe+0x30c4490) asks exe+0x1ffa870 for the capture-location list
// and returns the first entry with +0x59 set. The HUD resolves it once, at battle load, before the first battle tick,
// so the flag is set here: wrap that one call and mark the town point while an H1-forced battle is pending.
// --------------------------------------------------------------------------------------------

const BAR_ANCHOR_RVA: usize = 0x30c44a0;
const BAR_ANCHOR: [u8; 24] = [0x48, 0x83, 0xc1, 0x08, 0xe8, 0xe7, 0x20, 0xf3, 0xfe, 0x48, 0x8b, 0xc8, 0xe8, 0xbf, 0x63, 0xf3, 0xfe, 0x48, 0x8b, 0x48, 0x08, 0x8b, 0x40, 0x04];
const BAR_SITE_RVA: usize = 0x30c44ac;
const BAR_LIST_RVA: usize = 0x1ffa870;
static ORIG_LIST: AtomicUsize = AtomicUsize::new(0);
static BAR_LAST: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn list_wrap(x: P) -> usize {
    let orig: unsafe extern "C" fn(P) -> usize = core::mem::transmute(ORIG_LIST.load(Ordering::Relaxed));
    let list = orig(x);
    if list != 0 && PENDING.load(Ordering::Relaxed) { mark_in_list(list); }
    list
}

unsafe fn mark_in_list(list: usize) {
    let Some(cnt) = rd(list + 4) else { return };
    let Some(arr) = rq(list + 8) else { return };
    let mut town = None;
    for i in 0..(cnt as usize).min(256) {
        let Some(e) = rq(arr + i * 8) else { return };
        let flag = crate::engineguard::bytes_at::<1>(e + VICTORY_FLAG).map(|v| v[0]).unwrap_or(0);
        if flag != 0 { return; } // a victory point already exists (walled map): leave it
        if town.is_none() && rq(e + 0xa8).and_then(|r| rec_key(r)).as_deref() == Some("capture_point") { town = Some(e); }
    }
    if let Some(e) = town {
        if BAR_LAST.swap(e, Ordering::Relaxed) != e { mark_victory_point(e); }
    }
}

unsafe fn install_bar(b: usize) -> Result<(), String> {
    use crate::engineguard::{alloc_near, bytes_at, make_executable, write_code_for};
    match bytes_at::<24>(b + BAR_ANCHOR_RVA) {
        Some(x) if x == BAR_ANCHOR => {}
        Some(x) => return Err(format!("anchor bytes at exe+{BAR_ANCHOR_RVA:#x} differ ({:02x?})", &x[..])),
        None => return Err(format!("exe+{BAR_ANCHOR_RVA:#x} not readable")),
    }
    let site = b + BAR_SITE_RVA;
    ORIG_LIST.store(b + BAR_LIST_RVA, Ordering::Relaxed);
    let page = alloc_near(site).ok_or("no free page within rel32 reach")?;
    let mut code = vec![0x48, 0xb8];
    code.extend_from_slice(&(list_wrap as *const () as u64).to_le_bytes());
    code.extend_from_slice(&[0xff, 0xe0]);
    core::ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len());
    make_executable(page, code.len());
    let rel = page as i64 - (site as i64 + 5);
    if rel < i32::MIN as i64 || rel > i32::MAX as i64 { return Err("stub out of rel32 reach".into()); }
    let mut patch = [0xe8u8, 0, 0, 0, 0];
    patch[1..].copy_from_slice(&(rel as i32).to_le_bytes());
    write_code_for("victory_points_bar", KEY, site, &patch)
}

pub fn install(t: &crate::addrs::Table) {
    BASE.store(t.base(), Ordering::Relaxed);
    if diag_enabled() || cfg_enabled() {
        // SAFETY: anchor verified first; written with the other threads frozen.
        let d = match unsafe { install_diag(t.base()) } { Ok(()) => "installed".to_string(), Err(e) => format!("inert: {e}") };
        log!("victory points tick hook: {d}");
    }
    if cfg_enabled() && bar_enabled() {
        // SAFETY: anchor verified first; one call site, written with the other threads frozen.
        let d = match unsafe { install_bar(t.base()) } { Ok(()) => "installed".to_string(), Err(e) => format!("inert: {e}") };
        log!("victory points bar hook: {d}");
    }
    let state = if !cfg_enabled() {
        format!("off ({KEY} =0)")
    } else {
        // SAFETY: anchor verified first; written with the other threads frozen.
        match unsafe { install_h1(t.base()) } {
            Ok(()) => format!("H1 installed at exe+{SITE_RVA:#x}"),
            Err(e) => format!("inert: {e}"),
        }
    };
    log!("victory points: {state}");
    let _ = STATE.set(state);
}

/// "state|calls=N|forced=N" for se diagnostics / the probe.
pub fn info() -> String {
    format!("{}|calls={}|forced={}", STATE.get().map(String::as_str).unwrap_or("not run"),
        CALLS.load(Ordering::Relaxed), FORCED.load(Ordering::Relaxed))
}

// --------------------------------------------------------------------------------------------
// H2/H3 live: runs after the engine's per-alliance drain, once per battle tick.
// --------------------------------------------------------------------------------------------

/// elapsed battle time in ms from the float seconds at B+0x38 (FUN_142181ae0 compares it to the limit [B+0x10]+0xdc)
unsafe fn clock_ms(b: usize) -> Option<u32> {
    let s = f32::from_bits(rd(b + 0x38)?);
    (s.is_finite() && s >= 0.0 && s < 1.0e6).then(|| (s * 1000.0) as u32)
}
const HOLD_MS: u32 = 300_000;

struct Live {
    b: usize, active: bool, loc: usize, attacker: i32, defender: i32, orig_tw: i32,
    start_tickets: u32, last_ms: u32, contested: bool, last_holder: i32, timer: HoldTimer, won: bool,
}
static LIVE: std::sync::Mutex<Option<Live>> = std::sync::Mutex::new(None);

/// CA short string: 16 inline bytes, last byte 0x80 | len when inline.
pub fn short_key(raw: &[u8; 16]) -> Option<&str> {
    let tag = raw[15];
    if tag & 0x80 == 0 { return None; }
    let len = (tag & 0x7f) as usize;
    if len > 15 { return None; }
    core::str::from_utf8(&raw[..len]).ok()
}

/// Defender tickets shown as the countdown: the starting value scaled by the time left (rounded up).
pub fn scaled_tickets(start: u32, t: &HoldTimer) -> u32 {
    let left = (t.need_ms - t.held_ms) as u64;
    ((start as u64 * left).div_ceil(t.need_ms as u64)) as u32
}


/// cfg victory_points_bar (default on; "0" = off): show the engine's own victory-point bar. The HUD's
/// CcoBattleRoot.VictoryCapturePointContext getter (exe+0x30c4490) returns the first capture location with byte +0x59
/// set; unwalled towns have none, so the town point gets that flag.
pub fn bar_enabled() -> bool {
    static C: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *C.get_or_init(|| crate::build::config_value("victory_points_bar").as_deref() != Some("0"))
}

const VICTORY_FLAG: usize = 0x59;

unsafe fn rec_key(rec: usize) -> Option<String> {
    let raw = crate::engineguard::bytes_at::<16>(rec + 8)?;
    short_key(&raw).map(str::to_string)
}

unsafe fn mark_victory_point(loc: usize) {
    if crate::engineguard::bytes_at::<1>(loc + VICTORY_FLAG).is_none() { return; }
    let was = core::ptr::read_volatile((loc + VICTORY_FLAG) as *const u8);
    core::ptr::write_volatile((loc + VICTORY_FLAG) as *mut u8, 1);
    log!("victory: town point {loc:#x} marked as the victory point (+0x59 {was} -> 1)");
}


/// The engine's own IsContested (CcoBattleCapturePoint.IsContested calls location vtable +0x78).
unsafe fn is_contested(loc: usize) -> bool {
    let base = BASE.load(Ordering::Relaxed);
    let Some(f) = rq(loc).and_then(|vt| rq(vt + 0x78)) else { return false };
    if f < base || f >= base + 0x0500_0000 { return false; }
    let f: unsafe extern "C" fn(usize) -> u8 = core::mem::transmute(f);
    f(loc) != 0
}

unsafe fn town_point(b: usize) -> Option<usize> {
    let cnt = (rq(b + 0x1b10)? >> 32) as usize;
    let arr = rq(b + 0x1b18)?;
    for i in 0..cnt.min(256) {
        let e = rq(arr + i * 8)?;
        let rec = rq(e + 0xa8)?;
        let raw = crate::engineguard::bytes_at::<16>(rec + 8)?;
        if short_key(&raw) == Some("capture_point") { return Some(e); }
    }
    None
}

unsafe fn wd(p: usize, v: u32) {
    if crate::engineguard::bytes_at::<4>(p).is_some() { core::ptr::write_volatile(p as *mut u32, v); }
}

unsafe fn vp_tick(alliance: usize) {
    let Some(ctx) = rq(alliance + 8).and_then(|x| rq(x + 0x400)) else { return };
    let Some(b) = rq(ctx + 0x150) else { return };
    let Ok(mut g) = LIVE.lock() else { return };
    if g.as_ref().map(|l| l.b) != Some(b) {
        let pending = PENDING.swap(false, Ordering::Relaxed);
        let timer = rq(b + 0x10);
        let orig_tw = timer.and_then(|t| rd(t + 0xe0)).map(|v| v as i32).unwrap_or(-1);
        let loc = if pending { town_point(b) } else { None };
        let defender = orig_tw;
        let attacker = if defender == 1 { 0 } else { 1 };
        let start = rq(b + 0x150).and_then(|arr| rq(arr + defender.max(0) as usize * 8)).and_then(|a| rd(a + 0xb4)).unwrap_or(0);
        let active = pending && loc.is_some() && (0..=1).contains(&defender) && start > 0;
        if active && bar_enabled() { if let Some(l) = loc { mark_victory_point(l); } }
        log!("victory: battle {b:#x} active={active} (unwalled setup={pending}, town point={:?}, defender={defender}, tickets={start})", loc.map(|l| l as *const u8));
        *g = Some(Live { b, active, loc: loc.unwrap_or(0), attacker, defender, orig_tw, start_tickets: start,
            last_ms: clock_ms(b).unwrap_or(0), contested: false, last_holder: -2, timer: HoldTimer::new(HOLD_MS), won: false });
    }
    let Some(l) = g.as_mut() else { return };
    if !l.active || l.won || rd(b + 0x28) != Some(7) { return; }
    // the engine's own battle clock (B+0x38, seconds; the tick ends the battle when it passes the limit)
    let Some(now) = clock_ms(b) else { return };
    if now <= l.last_ms { return; }
    let dt = (now - l.last_ms).min(1000);
    l.last_ms = now;
    let tick = now;
    let Some(h) = rd(l.loc + 0x60).map(|v| v as i32) else { return };
    let holder = if is_contested(l.loc) { Holder::Contested }
        else if h == l.attacker { Holder::Attacker } else if h == l.defender { Holder::Defender } else { Holder::Nobody };
    if (holder == Holder::Contested) != l.contested {
        l.contested = holder == Holder::Contested;
        log!("victory: town point {} (battle ms {now})", if l.contested { "contested: countdown paused" } else { "no longer contested" });
    }
    if h != l.last_holder { log!("victory: town point holder {} -> {h} (battle ms {tick})", l.last_holder); l.last_holder = h; }
    let verdict = l.timer.step(holder, dt);
    let Some(def) = rq(b + 0x150).and_then(|arr| rq(arr + l.defender as usize * 8)) else { return };
    // countdown = defender ticket bar (engine HUD), 0 = the engine's own ticket defeat
    wd(def + 0xb4, if verdict == Verdict::AttackerWins { 0 } else { scaled_tickets(l.start_tickets, &l.timer) });
    // H3: the holder wins at timeout; nobody holding = the vanilla winner
    // (only near the limit: the HUD's DefendingAllianceContext follows this index, so writing it early would hide the bar)
    if let Some(t) = rq(b + 0x10) {
        let limit_ms = rd(t + 0xdc).map(f32::from_bits).filter(|v| v.is_finite() && *v > 0.0).map(|v| (v * 1000.0) as u32);
        if let Some(lim) = limit_ms {
            if now + 3000 >= lim {
                let tw = match timeout_winner(holder) { Some(Holder::Attacker) => l.attacker, Some(Holder::Defender) => l.defender, _ => l.orig_tw };
                wd(t + 0xe0, tw as u32);
            }
        }
    }
    if verdict == Verdict::AttackerWins { l.won = true; log!("victory: attacker held the town point {} s: defender tickets -> 0 (battle ms {now})", HOLD_MS / 1000); }
}

// --------------------------------------------------------------------------------------------
// H2 hold timer: pure logic on battle time (fed from the tick hook; no wall clock, so MP lockstep).
// --------------------------------------------------------------------------------------------

/// Who holds the town point this tick.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Holder { Nobody, Attacker, Defender, Contested }

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Verdict { Running, AttackerWins }

/// Continuous-hold countdown. `need_ms` = hold time to win (300 000 = 5 min).
#[derive(Clone, Copy, Debug)]
pub struct HoldTimer { pub need_ms: u32, pub held_ms: u32 }

impl HoldTimer {
    pub const fn new(need_ms: u32) -> Self { Self { need_ms, held_ms: 0 } }
    /// One battle step of `dt_ms`. Only an uncontested attacker hold counts; anything else resets.
    pub fn step(&mut self, holder: Holder, dt_ms: u32) -> Verdict {
        match holder {
            Holder::Attacker => self.held_ms = self.held_ms.saturating_add(dt_ms).min(self.need_ms),
            // both sides on the point: the clock pauses (a defender touching the point must not restart it)
            Holder::Contested => {}
            Holder::Nobody | Holder::Defender => self.held_ms = 0,
        }
        if self.held_ms >= self.need_ms { Verdict::AttackerWins } else { Verdict::Running }
    }
    /// Defender ticket value shown as the countdown: whole seconds left (rounded up), 0 = attacker won.
    pub fn tickets_left(&self) -> u32 { (self.need_ms - self.held_ms).div_ceil(1000) }
}

/// H3 at timeout: who wins. None = keep the vanilla rule (defender wins on timeout).
pub fn timeout_winner(holder: Holder) -> Option<Holder> {
    match holder { Holder::Attacker => Some(Holder::Attacker), Holder::Defender => Some(Holder::Defender), _ => None }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hold_counts_and_wins_at_300s() {
        let mut t = HoldTimer::new(300_000);
        assert_eq!(t.tickets_left(), 300);
        for _ in 0..2999 { assert_eq!(t.step(Holder::Attacker, 100), Verdict::Running); }
        assert_eq!(t.tickets_left(), 1);
        assert_eq!(t.step(Holder::Attacker, 100), Verdict::AttackerWins);
        assert_eq!(t.tickets_left(), 0);
    }
    #[test]
    fn contest_pauses() {
        let mut t = HoldTimer::new(300_000);
        for _ in 0..1000 { t.step(Holder::Attacker, 100); }
        for _ in 0..500 { t.step(Holder::Contested, 100); }
        assert_eq!(t.tickets_left(), 200, "contest must pause, not reset");
        for _ in 0..1000 { t.step(Holder::Attacker, 100); }
        assert_eq!(t.tickets_left(), 100);
    }
    #[test]
    fn loss_resets() {
        for h in [Holder::Nobody, Holder::Defender] {
            let mut t = HoldTimer::new(300_000);
            for _ in 0..1000 { t.step(Holder::Attacker, 100); }
            assert_eq!(t.tickets_left(), 200);
            t.step(h, 100);
            assert_eq!(t.tickets_left(), 300, "{h:?} must reset");
        }
    }
    #[test]
    fn bar_anchor_covers_site() {
        assert!(BAR_SITE_RVA >= BAR_ANCHOR_RVA && BAR_SITE_RVA + 5 <= BAR_ANCHOR_RVA + BAR_ANCHOR.len());
        let off = BAR_SITE_RVA - BAR_ANCHOR_RVA;
        assert_eq!(BAR_ANCHOR[off], 0xe8);
        let rel = i32::from_le_bytes(BAR_ANCHOR[off + 1..off + 5].try_into().unwrap()) as i64;
        assert_eq!((BAR_SITE_RVA as i64 + 5 + rel) as usize, BAR_LIST_RVA);
    }
    #[test]
    fn short_key_parses_inline() {
        let mut r = [0u8; 16];
        r[..13].copy_from_slice(b"capture_point"); r[15] = 0x8d;
        assert_eq!(short_key(&r), Some("capture_point"));
        let mut t = [0u8; 16];
        t[..5].copy_from_slice(b"tower"); t[15] = 0x85;
        assert_eq!(short_key(&t), Some("tower"));
        assert_eq!(short_key(&[0u8; 16]), None);
    }
    #[test]
    fn countdown_scales_tickets() {
        let mut t = HoldTimer::new(300_000);
        assert_eq!(scaled_tickets(200, &t), 200);
        for _ in 0..1500 { t.step(Holder::Attacker, 100); }
        assert_eq!(scaled_tickets(200, &t), 100);
        t.step(Holder::Nobody, 100);
        assert_eq!(scaled_tickets(200, &t), 200);
    }
    #[test]
    fn timeout_rule() {
        assert_eq!(timeout_winner(Holder::Attacker), Some(Holder::Attacker));
        assert_eq!(timeout_winner(Holder::Defender), Some(Holder::Defender));
        assert_eq!(timeout_winner(Holder::Nobody), None);
        assert_eq!(timeout_winner(Holder::Contested), None);
    }
    #[test]
    fn anchor_covers_site() {
        assert_eq!(SITE_RVA - ANCHOR_RVA, 12);
        assert_eq!(ANCHOR[12], 0xe8);
        // rel32 of the original call targets FUN_141b22f10
        let rel = i32::from_le_bytes([ANCHOR[13], ANCHOR[14], ANCHOR[15], ANCHOR[16]]) as i64;
        assert_eq!((SITE_RVA as i64 + 5 + rel) as usize, WALLED_RVA);
    }
    #[test]
    fn drain_anchor_covers_site() {
        assert_eq!(DRAIN_SITE_RVA - DRAIN_ANCHOR_RVA, 12);
        let rel = i32::from_le_bytes([DRAIN_ANCHOR[13], DRAIN_ANCHOR[14], DRAIN_ANCHOR[15], DRAIN_ANCHOR[16]]) as i64;
        assert_eq!((DRAIN_SITE_RVA as i64 + 5 + rel) as usize, DRAIN_RVA);
    }
}
