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
//! cfg `victory_points` (default 0 = not installed; 1 = installed). Changes the battle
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
static STATE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// cfg read once: installed this session? (default off)
pub fn cfg_enabled() -> bool {
    static C: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *C.get_or_init(|| crate::build::config_value(KEY).as_deref() == Some("1"))
}

unsafe extern "C" fn walled_for_vp(settlement: P) -> u8 {
    let n = CALLS.fetch_add(1, Ordering::Relaxed);
    let orig: unsafe extern "C" fn(P) -> u8 = core::mem::transmute(ORIG.load(Ordering::Relaxed));
    let r = orig(settlement);
    if n < 32 { log!("victory: setup walled check settlement={:p} walled={}", settlement, r); }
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

pub fn install(t: &crate::addrs::Table) {
    let state = if !cfg_enabled() {
        format!("off ({KEY} is not 1)")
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn anchor_covers_site() {
        assert_eq!(SITE_RVA - ANCHOR_RVA, 12);
        assert_eq!(ANCHOR[12], 0xe8);
        // rel32 of the original call targets FUN_141b22f10
        let rel = i32::from_le_bytes([ANCHOR[13], ANCHOR[14], ANCHOR[15], ANCHOR[16]]) as i64;
        assert_eq!((SITE_RVA as i64 + 5 + rel) as usize, WALLED_RVA);
    }
}
