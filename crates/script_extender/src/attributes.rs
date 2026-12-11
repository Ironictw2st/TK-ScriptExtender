//! 190E unit attributes (worker attributes, 10 Dec 2026). Notes and RE:
//! 190Expanded Beta\Output\Batch1210\Attributes\ (RE_NOTES.md, PORT_PLAN.md).
//!
//! The engine keeps a unit's attributes in a struct at `[details]+0x36f8` (details = [unit+0x3a60]
//! for the morale-side unit object, [entity+0x328] for the fatigue-tick object), tested by
//! exe 0xa57340(struct, bit): bit < 48 and !(+0x28 & b) and ((+0x18 | +0x20) & b). +0x18 / +0x20 are
//! "has" masks, +0x28 a "removed" mask; the native test refuses every bit >= 48 (read 11 Dec), so
//! this module never calls it and reads the masks itself. Writes go to +0x20 only. The DB key -> bit parser (0xb4c940, called at 0xb40ac5) gives any
//! key it does not know bit 48, so brand-new keys do nothing without this module (tested in game
//! 10 Dec, no SE: the keys show no icon and change nothing).
//!
//! 1. **Key names** (installed when any feature below is on): the parser call at exe+0xb40ac5 is
//!    redirected; after the original runs, a row whose key is one of ours gets our bit instead
//!    of 48. Bits 57-59 are the three keys, 60 is spare, 61-63 are this module's per-unit markers
//!    (they live in the unit's own mask, so they die with the battle and need no reset).
//!    Alex Zhao's More Unit Attributes DLL hooks the same call (his bits 49-56): if the call is
//!    already redirected, everything here stays inert.
//! 2. **Steady Ranks** (cfg `attr_steady_ranks`, bit 57): negative morale of kind 42
//!    (friends routing) is ignored. Rides on battlefix's D5 morale_contribution detour.
//! 3. **Oathbound** (cfg `attr_oathbound`, bit 58): while the general lives the unit gets the
//!    engine's own unbreakable (bit 40). Set on the unit's first morale contribution when its army
//!    has a general unit ([[unit+0x80]+0x240] != 0; kind 4 "general alive" is config-gated off in 190E);
//!    on "general died / fled" (kinds 22-24) the unit is marked and the bit is cleared again if
//!    this module set it. Same morale detour.
//! 4. **Mountain Born** (cfg `attr_mountain_born`, bit 59): the fatigue tick (0x22da460) skips the
//!    uphill multiplier (kv fatigue gradient_shallow / steep / very_steep). 8-byte movss at
//!    exe+0x22da610 -> jmp to a stub + 3 nops; the stub returns to +0x22da618 or skips to
//!    +0x22da692 (where esi, the fatigue amount, is used unchanged).
//! 5. **Force grants** (campaign natives, for skill effects such as Oathbound; segate's Lua):
//!    `se_attr_force_grant(force_cqi, key, side, pos)` -> bool, `se_attr_force_clear()` -> true.
//!    The list is applied once per unit (marker bit 61) by ORing the key's bit into its mask.
//!    OPEN: the battle unit -> force link is not RE'd yet (`unit_force` returns None), so grants
//!    are stored and counted but not applied. Lead: reinforce's 0x14185447C (cqi at [[rdi]]+0x08).
//!
//! MP: every feature changes the battle simulation; the three cfg keys are in build::sync_tag.
//! Grants refuse in MP for now (false), until the apply path is deterministic and tested.

use crate::addrs::Table;
use crate::log;
use crate::lua::{self, LuaState};
use core::ffi::{c_int, c_void};
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

type P = *mut c_void;

pub const F_STEADY: usize = 0;
pub const F_OATH: usize = 1;
pub const F_MOUNTAIN: usize = 2;
pub const F_EXPENDABLE: usize = 3;
pub const N_FEATURES: usize = 4;
pub const KEYS: [&str; N_FEATURES] = ["attr_steady_ranks", "attr_oathbound", "attr_mountain_born", "attr_expendable"];
/// DB keys (unit_attributes_tables) and their bits, same order as the features. Expendable is
/// Alex Zhao's (ported with permission): his reused key `mounted_fire` (native bit 29, unused by
/// vanilla and 190E units, no native test) moves to his bit 56, exactly as his DLL does.
pub const ATTR_KEYS: [&str; N_FEATURES] = ["190e_steady_ranks", "190e_oathbound", "190e_mountain_born", "mounted_fire"];
pub const ATTR_BITS: [u32; N_FEATURES] = [57, 58, 59, 56];
/// What the parser gives each key natively (48 = unknown; mounted_fire = 29).
const NATIVE_BITS: [u32; N_FEATURES] = [48, 48, 48, 29];
/// Keys se_attr_force_grant accepts (Expendable is a DB-only drawback, never granted).
const GRANTABLE: [bool; N_FEATURES] = [true, true, true, false];

const BIT_UNKNOWN: u32 = 48; // what the parser gives an unknown key
const _: () = assert!(BIT_UNKNOWN == 48);
const BIT_UNBREAKABLE: u32 = 40;
const MARK_GRANTS_DONE: u32 = 61;
const MARK_GENERAL_LOST: u32 = 62;
const MARK_SE_UNBREAKABLE: u32 = 63;
const MARKERS: u64 = (1u64 << MARK_GRANTS_DONE) | (1u64 << MARK_GENERAL_LOST) | (1u64 << MARK_SE_UNBREAKABLE);

const MORALE_GENERAL_ALIVE: u32 = 4;
const MORALE_GENERAL_LOST: [u32; 3] = [22, 23, 24];
const MORALE_FRIENDS_ROUTING: u32 = 42;

const RVA_PARSE_CALL: usize = 0xb40ac5;
const RVA_PARSER: usize = 0xb4c940;
const RVA_STR_PTR: usize = 0x668cd0; // FUN_140668cd0(string) -> const char*
const RVA_STR_LEN: usize = 0x674190; // FUN_140674190(string) -> u32
const RVA_FATIGUE_SITE: usize = 0x22da610;
const FATIGUE_SITE: [u8; 8] = [0xf3, 0x0f, 0x10, 0x87, 0x78, 0x02, 0x00, 0x00]; // movss xmm0,[rdi+0x278]
const FATIGUE_NEXT: [u8; 7] = [0x0f, 0x2f, 0x05, 0x25, 0x8e, 0xf8, 0x00]; // comiss at +0x22da618
const RVA_FATIGUE_BACK: usize = 0x22da618;
const RVA_FATIGUE_SKIP: usize = 0x22da692;
const GRANT_CAP: usize = 256;
const BIT_EXPENDABLE: u32 = 56; // Alex Zhao's Expendable (his remap): no Steady Ranks grant on top

static CFG: OnceLock<[bool; N_FEATURES]> = OnceLock::new();
/// The cfg value of every feature, read once (install and the sync tag agree for the session).
pub fn cfg_enabled() -> [bool; N_FEATURES] {
    *CFG.get_or_init(|| core::array::from_fn(|i| crate::build::hook_enabled(KEYS[i])))
}
/// battlefix asks this before installing its morale_contribution detour.
pub fn wants_morale() -> bool {
    let c = cfg_enabled();
    c[F_STEADY] || c[F_OATH]
}

static NAMES_ON: AtomicBool = AtomicBool::new(false);
/// Remap this key at parse time (its cfg key is on): set before the parser hook goes live.
static CFG_REMAP: [AtomicBool; N_FEATURES] = [const { AtomicBool::new(false) }; N_FEATURES];
static ON: [AtomicBool; N_FEATURES] = [const { AtomicBool::new(false) }; N_FEATURES];
static STATES: OnceLock<[String; N_FEATURES + 1]> = OnceLock::new();
static ORIG_PARSER: AtomicUsize = AtomicUsize::new(0);
static STR_PTR: AtomicUsize = AtomicUsize::new(0);
static STR_LEN: AtomicUsize = AtomicUsize::new(0);
// read by the Mountain Born stub (leaf code: no calls, so no unwind info is needed)
static SE_ATTR_MB_ON: AtomicUsize = AtomicUsize::new(0);
static SE_ATTR_MB_BACK: AtomicUsize = AtomicUsize::new(0);
static SE_ATTR_MB_SKIP: AtomicUsize = AtomicUsize::new(0);
static SE_ATTR_MB_SKIPS: AtomicU64 = AtomicU64::new(0);
/// Skip samples (details pointers), written by the asm stubs: ring[(idx++) & 63].
const RING: usize = 64;
static SE_ATTR_MB_RING_IDX: AtomicU64 = AtomicU64::new(0);
static SE_ATTR_MB_RING: [AtomicUsize; RING] = [const { AtomicUsize::new(0) }; RING];
static SE_ATTR_EXP_RING_IDX: AtomicU64 = AtomicU64::new(0);
static SE_ATTR_EXP_RING: [AtomicUsize; RING] = [const { AtomicUsize::new(0) }; RING];

macro_rules! counters {
    ($($name:ident),*) => { $(static $name: AtomicU64 = AtomicU64::new(0);)* };
}
counters!(PARSED, REMAPPED, STEADY_IGNORED, OATH_SET, OATH_CLEARED, GRANTS_STORED, GRANTS_REFUSED, GRANT_UNITS, GRANT_NO_LINK);
#[inline]
fn bump(c: &AtomicU64) { c.fetch_add(1, Ordering::Relaxed); }

#[inline]
unsafe fn rq(p: usize) -> usize { core::ptr::read_unaligned(p as *const usize) }

/// (force cqi, bit) pairs for the coming battle; side / pos kept for the fallback link.
/// Which units of the force get the grant (optional 5th arg of se_attr_force_grant).
#[derive(Clone, PartialEq, Eq)]
enum Filter { All, Retinue, Class(String) }
fn parse_filter(s: &str) -> Option<Filter> {
    match s {
        "" | "all" => Some(Filter::All),
        "retinue" => Some(Filter::Retinue),
        c if c.len() <= 32 && c.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') => Some(Filter::Class(c.to_string())),
        _ => None,
    }
}
struct Grant { cqi: u32, bit: u32, side: i32, pos: i32, filter: Filter }
static GRANTS: Mutex<Vec<Grant>> = Mutex::new(Vec::new());

fn bit_for_key(key: &[u8]) -> Option<usize> {
    ATTR_KEYS.iter().position(|k| k.as_bytes() == key)
}

// --------------------------------------------------------------------------------------------
// 1. key names
// --------------------------------------------------------------------------------------------

/// Stands in for the parser at the one call site: run it, then give our keys their bits.
unsafe extern "C" fn parse_wrap(rec: P, row: P, a3: P, a4: P) -> P {
    let orig: unsafe extern "C" fn(P, P, P, P) -> P = core::mem::transmute(ORIG_PARSER.load(Ordering::Relaxed));
    let r = orig(rec, row, a3, a4);
    bump(&PARSED);
    if r.is_null() || row.is_null() { return r; }
    let bit_p = (r as usize + 8) as *mut u32;
    let got = core::ptr::read_unaligned(bit_p);
    if got != BIT_UNKNOWN && !NATIVE_BITS.contains(&got) { return r; }
    let s = (row as usize + 8) as P;
    let ptr: unsafe extern "C" fn(P) -> *const u8 = core::mem::transmute(STR_PTR.load(Ordering::Relaxed));
    let len: unsafe extern "C" fn(P) -> u32 = core::mem::transmute(STR_LEN.load(Ordering::Relaxed));
    let (p, n) = (ptr(s), len(s) as usize);
    if p.is_null() || n == 0 || n > 64 { return r; }
    if let Some(i) = bit_for_key(core::slice::from_raw_parts(p, n)) {
        if got != NATIVE_BITS[i] || !CFG_REMAP[i].load(Ordering::Relaxed) { return r; }
        core::ptr::write_unaligned(bit_p, ATTR_BITS[i]);
        bump(&REMAPPED);
    }
    r
}

unsafe fn install_names(b: usize) -> Result<(), String> {
    use crate::engineguard::{alloc_near, bytes_at, make_executable, write_code_for};
    let site = b + RVA_PARSE_CALL;
    let Some(x) = bytes_at::<5>(site) else { return Err(format!("exe+{RVA_PARSE_CALL:#x} not readable")) };
    if x[0] != 0xe8 { return Err(format!("exe+{RVA_PARSE_CALL:#x} is not a call ({:02x?})", x)); }
    let target = (site as i64 + 5 + i32::from_le_bytes([x[1], x[2], x[3], x[4]]) as i64) as usize;
    if target != b + RVA_PARSER {
        return Err(format!("the parser call is already redirected (to {target:#x}): Alex Zhao's More Unit Attributes DLL?"));
    }
    ORIG_PARSER.store(b + RVA_PARSER, Ordering::SeqCst);
    STR_PTR.store(b + RVA_STR_PTR, Ordering::SeqCst);
    STR_LEN.store(b + RVA_STR_LEN, Ordering::SeqCst);
    let page = alloc_near(site).ok_or("no free page within rel32 reach")?;
    let mut code = vec![0x48, 0xb8];
    code.extend_from_slice(&(parse_wrap as *const () as u64).to_le_bytes());
    code.extend_from_slice(&[0xff, 0xe0]); // mov rax, imm64; jmp rax
    core::ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len());
    make_executable(page, code.len());
    let rel = page as i64 - (site as i64 + 5);
    if rel < i32::MIN as i64 || rel > i32::MAX as i64 { return Err("stub out of rel32 reach".into()); }
    let mut patch = [0xe8u8, 0, 0, 0, 0];
    patch[1..].copy_from_slice(&(rel as i32).to_le_bytes());
    write_code_for("attr_key_parser", "attr_key_names", site, &patch)
}

// --------------------------------------------------------------------------------------------
// 2-3, 5. morale (called from battlefix::morale_detour)
// --------------------------------------------------------------------------------------------

/// Attribute struct layout (exe 0xa57340): offsets from details+0x36f8.
pub const ATTR_STRUCT: usize = 0x36f8;
pub const MASK_HAS_A: usize = 0x18;
pub const MASK_HAS_B: usize = 0x20; // the only mask this module writes
pub const MASK_REMOVED: usize = 0x28;

/// Details pointer offset in the MORALE owner ([morale+0x10], the same object type as the
/// friends-routing loop's rbx: exe+0x238c610 reads [rbx+0x3a60]+0x36f8). NOT +0x328: that is the
/// fatigue tick's object (a different type). 11 Dec 3:12 AM crash: [owner+0x328] was garbage.
pub const MORALE_OWNER_DETAILS: usize = 0x3a60;

/// The attribute struct of the morale owner's details, if the pointer looks sane.
unsafe fn attr_struct(unit: usize) -> Option<usize> {
    if unit < 0x10000 || unit & 7 != 0 { return None; }
    let det = rq(unit + MORALE_OWNER_DETAILS);
    if det < 0x10000 || det & 7 != 0 { return None; }
    Some(det + ATTR_STRUCT)
}
/// Effective attributes, as 0xa57340 sees them (without its bit < 48 limit).
#[inline]
fn effective(a: u64, b: u64, removed: u64) -> u64 { (a | b) & !removed }
unsafe fn attrs(st: usize) -> u64 {
    effective(rq(st + MASK_HAS_A) as u64, rq(st + MASK_HAS_B) as u64, rq(st + MASK_REMOVED) as u64)
}
/// The "has B" mask cell: the only place this module writes.
#[inline]
fn cell_b(st: usize) -> *mut u64 { (st + MASK_HAS_B) as *mut u64 }
#[inline]
fn has(m: u64, bit: u32) -> bool { (m >> bit) & 1 != 0 }

/// battlefix::morale_detour calls this first. Some(r) = return r without calling the original.
pub unsafe fn morale_filter(unit: usize, kind: u32, value: i32) -> Option<usize> {
    if !NAMES_ON.load(Ordering::Relaxed) { return None; }
    let st = attr_struct(unit)?;
    let cell = cell_b(st);
    if !has(core::ptr::read_unaligned(cell), MARK_GRANTS_DONE) {
        probe_unit(unit, attrs(st)); // once per unit (the marker below); mask before any grant
        let add = apply_grants(unit, st) | (1u64 << MARK_GRANTS_DONE);
        core::ptr::write_unaligned(cell, core::ptr::read_unaligned(cell) | add);
        // Oathbound start: kind 4 never comes in 190E (exe 0x238b626: only sent when the morale
        // config int at +0x2cb8 > 0), so set it on first sight when the army has a general unit.
        let m0 = attrs(st) | (core::ptr::read_unaligned(cell) & MARKERS);
        if ON[F_OATH].load(Ordering::Relaxed) && has(m0, ATTR_BITS[F_OATH]) && !has(m0, MARK_GENERAL_LOST)
            && !has(m0, BIT_UNBREAKABLE) && army_has_general(unit) {
            let b = core::ptr::read_unaligned(cell);
            core::ptr::write_unaligned(cell, b | (1u64 << BIT_UNBREAKABLE) | (1u64 << MARK_SE_UNBREAKABLE));
            bump(&OATH_SET);
        }
    }
    let m = attrs(st) | (core::ptr::read_unaligned(cell) & MARKERS); // markers are ours, never "removed"
    if ON[F_STEADY].load(Ordering::Relaxed) && kind == MORALE_FRIENDS_ROUTING && value < 0 && has(m, ATTR_BITS[F_STEADY]) {
        bump(&STEADY_IGNORED);
        return Some(1);
    }
    if ON[F_OATH].load(Ordering::Relaxed) && has(m, ATTR_BITS[F_OATH]) {
        if kind == MORALE_GENERAL_ALIVE && !has(m, MARK_GENERAL_LOST) && !has(m, BIT_UNBREAKABLE) {
            let b = core::ptr::read_unaligned(cell);
            core::ptr::write_unaligned(cell, b | (1u64 << BIT_UNBREAKABLE) | (1u64 << MARK_SE_UNBREAKABLE));
            bump(&OATH_SET);
        } else if MORALE_GENERAL_LOST.contains(&kind) && !has(m, MARK_GENERAL_LOST) {
            let mut n = core::ptr::read_unaligned(cell) | (1u64 << MARK_GENERAL_LOST);
            if has(m, MARK_SE_UNBREAKABLE) {
                n &= !((1u64 << BIT_UNBREAKABLE) | (1u64 << MARK_SE_UNBREAKABLE));
                bump(&OATH_CLEARED);
            }
            core::ptr::write_unaligned(cell, n);
        }
    }
    None
}

// ---- link probe (read-only): RE 11 Dec, exe 0x238b4c0 (the general-alive / died morale
// contributions): unit+0x80 = battle army, army+0x240 = the general's battle unit (0 = none),
// army+0x1a0 / +0x1a4 / +0x1a8 = general flags read there. The army snapshot below lets one test
// battle find which army field holds the campaign force cqi (se_attr_probe(cqi)).
const PROBE_ARMIES: usize = 16;
const PROBE_BYTES: usize = 0x800;
/// `deref[i]` = the first DEREF_BYTES at the pointer stored in army qword i (empty if unreadable),
/// for one-level links such as the reinforcement code's [[rdi]]+0x08 = cqi (exe 0x14185447c).
const DEREF_BYTES: usize = 0x40;
struct ArmySnap { army: usize, general: usize, units_seen: u32, bytes: Vec<u8>, deref: Vec<Vec<u8>> }
static PROBE: Mutex<Vec<ArmySnap>> = Mutex::new(Vec::new());
/// (unit, details, effective mask from DATA at first sight) per unit: if units > distinct details,
/// details is shared per unit type. The mask is captured in battle (natives are not visible in the
/// battle Lua VM, so se_attr_units is read on the campaign map afterwards, from these copies).
static PROBE_UNITS: Mutex<Vec<(usize, usize, u64)>> = Mutex::new(Vec::new());
extern "system" { fn IsBadReadPtr(p: *const c_void, n: usize) -> i32; }
unsafe fn readable(p: usize, n: usize) -> bool { p >= 0x10000 && IsBadReadPtr(p as *const c_void, n) == 0 }

/// Diagnostics are OFF unless armed from campaign Lua (se_attr_probe_arm(true)) before a test
/// battle: shipped play never walks army memory.
static PROBE_ARMED: AtomicBool = AtomicBool::new(false);

unsafe fn probe_unit(unit: usize, mask: u64) {
    if !PROBE_ARMED.load(Ordering::Relaxed) { return; }
    {
        let mut u = PROBE_UNITS.lock().unwrap_or_else(|p| p.into_inner());
        if u.len() < 512 && !u.iter().any(|&(x, _, _)| x == unit) { u.push((unit, rq(unit + MORALE_OWNER_DETAILS), mask)); }
    }
    if !readable(unit + 0x80, 8) { return; }
    let army = rq(unit + 0x80);
    if army == 0 { return; }
    let mut g = PROBE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(a) = g.iter_mut().find(|a| a.army == army) { a.units_seen += 1; return; }
    if g.len() >= PROBE_ARMIES || !readable(army, PROBE_BYTES) { return; }
    let bytes = core::slice::from_raw_parts(army as *const u8, PROBE_BYTES).to_vec();
    let deref = (0..PROBE_BYTES / 8).map(|i| {
        let p = usize::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap());
        if p >= 0x10000 && p & 7 == 0 && readable(p, DEREF_BYTES) {
            core::slice::from_raw_parts(p as *const u8, DEREF_BYTES).to_vec()
        } else { Vec::new() }
    }).collect();
    let general = if readable(army + 0x240, 8) { rq(army + 0x240) } else { 0 };
    g.push(ArmySnap { army, general, units_seen: 1, bytes, deref });
}

/// se_attr_probe(cqi) -> "army=<ptr> gen=<ptr> units=<n> hits=+0x..,+0x.. deref_hits=[+0xA]+0xB,..|..." : the u32 offsets
/// in each army snapshot equal to cqi. se_attr_probe() -> snapshot count. Read-only diagnostics.
unsafe extern "C" fn se_attr_probe(l: *mut LuaState) -> c_int {
    let Some(api) = lua::api() else { return 0 };
    let g = PROBE.lock().unwrap_or_else(|p| p.into_inner());
    if (api.type_)(l, 1) != 3 { // LUA_TNUMBER
        let u = PROBE_UNITS.lock().unwrap_or_else(|p| p.into_inner());
        let mut d: Vec<usize> = u.iter().map(|&(_, d, _)| d).collect();
        d.sort_unstable(); d.dedup();
        lua::push_str(l, &format!("armies={};units={};distinct_details={}", g.len(), u.len(), d.len()));
        return 1;
    }
    let cqi = (api.tointeger)(l, 1) as u32;
    let mut out = String::new();
    for a in g.iter() {
        let hits: Vec<String> = (0..PROBE_BYTES - 3).step_by(4)
            .filter(|&o| u32::from_le_bytes([a.bytes[o], a.bytes[o + 1], a.bytes[o + 2], a.bytes[o + 3]]) == cqi)
            .map(|o| format!("+{o:#x}")).collect();
        let mut dh = Vec::new();
        for (i, d) in a.deref.iter().enumerate() {
            for o in (0..d.len().saturating_sub(3)).step_by(4) {
                if u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]]) == cqi { dh.push(format!("[+{:#x}]+{o:#x}", i * 8)); }
            }
        }
        out.push_str(&format!("army={:#x} gen={:#x} units={} hits={} deref_hits={}|", a.army, a.general, a.units_seen, hits.join(","), dh.join(",")));
    }
    lua::push_str(l, &out);
    1
}

/// se_attr_units() -> per-unit check for one test battle (read-only):
/// "units=N;with_steady=a;with_oath=b;with_mountain=c;with_exp=d;mb_samples=distinct/known;exp_samples=distinct/known|
///  <details>:<bits>,..."  where <bits> lists the 56-59 bits set on that unit, and a sample is "known"
/// when its details pointer is one of the probed units (proves both hooks see the same details object).
/// A stock battle must show with_*=0 and no samples.
unsafe extern "C" fn se_attr_units(l: *mut LuaState) -> c_int {
    let u = PROBE_UNITS.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let mut with = [0u32; N_FEATURES];
    let mut rows = Vec::new();
    for &(_, det, m) in u.iter() {
        let mut tags = Vec::new();
        for f in 0..N_FEATURES { if has(m, ATTR_BITS[f]) { with[f] += 1; tags.push(ATTR_BITS[f].to_string()); } }
        if !tags.is_empty() && rows.len() < 64 { rows.push(format!("{det:#x}:{}", tags.join("+"))); }
    }
    let known: Vec<usize> = u.iter().map(|&(_, d, _)| d).collect();
    let ring = |r: &[AtomicUsize; RING]| {
        let mut v: Vec<usize> = r.iter().map(|x| x.load(Ordering::Relaxed)).filter(|&d| d != 0).collect();
        v.sort_unstable(); v.dedup();
        let k = v.iter().filter(|d| known.contains(d)).count();
        format!("{}/{}", v.len(), k)
    };
    lua::push_str(l, &format!(
        "units={};with_steady={};with_oath={};with_mountain={};with_exp={};mb_samples={};exp_samples={}|{}",
        u.len(), with[F_STEADY], with[F_OATH], with[F_MOUNTAIN], with[F_EXPENDABLE],
        ring(&SE_ATTR_MB_RING), ring(&SE_ATTR_EXP_RING), rows.join(",")));
    1
}

/// exe 0x238b5ae: army = [unit+0x80], general's battle unit = [army+0x240] (0 = none).
/// Armies without a general never send the general-lost kinds 22-24, so Oathbound is only
/// started where a general exists (otherwise nothing would ever clear it).
unsafe fn army_has_general(unit: usize) -> bool {
    if !readable(unit + 0x80, 8) { return false; }
    let army = rq(unit + 0x80);
    army != 0 && readable(army + 0x240, 8) && rq(army + 0x240) != 0
}

/// se_attr_probe_arm(on) -> on : arm/disarm the read-only unit + army probe (default off).
unsafe extern "C" fn se_attr_probe_arm(l: *mut LuaState) -> c_int {
    let Some(api) = lua::api() else { return 0 };
    let on = (api.toboolean)(l, 1) != 0;
    PROBE_ARMED.store(on, Ordering::SeqCst);
    (api.pushboolean)(l, on as c_int);
    1
}

/// OPEN RE: battle unit -> (force cqi, side, pos). Until it is found no grant is applied.
unsafe fn unit_force(_unit: usize) -> Option<(u32, i32, i32)> { None }

/// Bits granted to this unit's force (0 when none, or the link is unknown).
unsafe fn apply_grants(unit: usize, st: usize) -> u64 {
    let g = GRANTS.lock().unwrap_or_else(|p| p.into_inner());
    if g.is_empty() { return 0; }
    let Some((cqi, side, pos)) = unit_force(unit) else { bump(&GRANT_NO_LINK); return 0 };
    let mut bits = 0u64;
    for e in g.iter() {
        let force = e.cqi == cqi || (cqi == 0 && e.side == side && e.pos == pos);
        // OPEN RE: retinue membership and unit class in battle; until then only "all" applies
        if force && e.filter == Filter::All { bits |= 1u64 << e.bit; }
    }
    if has(attrs(st), BIT_EXPENDABLE) { bits &= !(1u64 << ATTR_BITS[F_STEADY]); }
    if bits != 0 { bump(&GRANT_UNITS); }
    bits
}

// --------------------------------------------------------------------------------------------
// 4. Mountain Born stub. Entered by the jmp at exe+0x22da610. Flags, rax, rcx and rdx are not live
// there (the next instruction is a comiss; both paths overwrite rax/rcx/rdx before reading them).
// rdi = the unit. The stub reads the attribute masks itself (0xa57340 refuses bits >= 48).
// --------------------------------------------------------------------------------------------

extern "C" {
    fn se_attr_mb_entry();
}
core::arch::global_asm!(
    ".globl se_attr_mb_entry",
    "se_attr_mb_entry:",
    "cmp qword ptr [rip + {on}], 0",
    "je 2f",
    "mov rcx, qword ptr [rdi + 0x328]",
    "test rcx, rcx",
    "jz 2f",
    // effective = (has_a | has_b) & !removed at details+0x36f8+0x18/+0x20/+0x28
    "mov rax, qword ptr [rcx + 0x3710]",
    "or rax, qword ptr [rcx + 0x3718]",
    "mov rdx, qword ptr [rcx + 0x3720]",
    "not rdx",
    "and rax, rdx",
    "bt rax, 59",
    "jnc 2f",
    "lock inc qword ptr [rip + {cnt}]",
    // sample ring: ring[(idx++) & 63] = details (rcx); rax/rdx are free on the skip path
    "mov edx, 1",
    "lock xadd qword ptr [rip + {ridx}], rdx",
    "and edx, 63",
    "lea rax, [rip + {ring}]",
    "mov qword ptr [rax + rdx*8], rcx",
    "jmp qword ptr [rip + {skip}]",
    "2:",
    "movss xmm0, dword ptr [rdi + 0x278]",
    "jmp qword ptr [rip + {back}]",
    on = sym SE_ATTR_MB_ON,
    cnt = sym SE_ATTR_MB_SKIPS,
    ridx = sym SE_ATTR_MB_RING_IDX,
    ring = sym SE_ATTR_MB_RING,
    skip = sym SE_ATTR_MB_SKIP,
    back = sym SE_ATTR_MB_BACK,
);

unsafe fn install_mountain(b: usize) -> Result<(), String> {
    use crate::engineguard::{alloc_near, bytes_at, make_executable, write_code_for};
    let site = b + RVA_FATIGUE_SITE;
    match bytes_at::<8>(site) {
        Some(x) if x == FATIGUE_SITE => {}
        Some(x) if x[0] == 0xe9 => return Err(format!("exe+{RVA_FATIGUE_SITE:#x} is already a jmp: another native mod patched it")),
        Some(x) => return Err(format!("exe+{RVA_FATIGUE_SITE:#x} differs ({:02x?})", x)),
        None => return Err(format!("exe+{RVA_FATIGUE_SITE:#x} not readable")),
    }
    if bytes_at::<7>(b + RVA_FATIGUE_BACK) != Some(FATIGUE_NEXT) { return Err(format!("exe+{RVA_FATIGUE_BACK:#x} differs")); }
    SE_ATTR_MB_BACK.store(b + RVA_FATIGUE_BACK, Ordering::SeqCst);
    SE_ATTR_MB_SKIP.store(b + RVA_FATIGUE_SKIP, Ordering::SeqCst);
    let page = alloc_near(site).ok_or("no free page within rel32 reach")?;
    let mut code = vec![0xff, 0x25, 0, 0, 0, 0]; // jmp [rip+0]
    code.extend_from_slice(&(se_attr_mb_entry as *const () as u64).to_le_bytes());
    core::ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len());
    make_executable(page, code.len());
    let rel = page as i64 - (site as i64 + 5);
    if rel < i32::MIN as i64 || rel > i32::MAX as i64 { return Err("stub out of rel32 reach".into()); }
    let mut patch = [0xe9u8, 0, 0, 0, 0, 0x90, 0x90, 0x90];
    patch[1..5].copy_from_slice(&(rel as i32).to_le_bytes());
    write_code_for("attr_mountain_born", KEYS[F_MOUNTAIN], site, &patch)
}

// --------------------------------------------------------------------------------------------
// Expendable (Alex Zhao's, ported): the friends-routing loop at exe+0x238c600 walks nearby friendly
// units (rbx; its details at +0x3a60) for the morale object rsi (unit at [rsi+0x10], details also
// at +0x3a60: same object type). At exe+0x238c66e (11 bytes: mov rax,[rsi+0x10]; mov rcx,[rax+0x3308]) the unit rbx is
// about to count; Alex's rule (his FUN_2f8862b10): an Expendable friend does not count, unless the
// unit itself is Expendable. Skip = jump to exe+0x238c7cd, the loop's "next unit" path.
// Free there: rax, rcx (both written by the replaced code), rdx (written at +0x238c680), flags.
// --------------------------------------------------------------------------------------------

const RVA_EXP_SITE: usize = 0x238c66e;
const EXP_SITE: [u8; 11] = [0x48, 0x8b, 0x46, 0x10, 0x48, 0x8b, 0x88, 0x08, 0x33, 0x00, 0x00];
const EXP_NEXT: [u8; 7] = [0x48, 0x81, 0xc1, 0x38, 0x0b, 0x00, 0x00];
const RVA_EXP_BACK: usize = 0x238c679;
const RVA_EXP_SKIP: usize = 0x238c7cd;
static SE_ATTR_EXP_ON: AtomicUsize = AtomicUsize::new(0);
static SE_ATTR_EXP_BACK: AtomicUsize = AtomicUsize::new(0);
static SE_ATTR_EXP_SKIP: AtomicUsize = AtomicUsize::new(0);
static SE_ATTR_EXP_SKIPS: AtomicU64 = AtomicU64::new(0);

extern "C" {
    fn se_attr_exp_entry();
}
core::arch::global_asm!(
    ".globl se_attr_exp_entry",
    "se_attr_exp_entry:",
    "cmp qword ptr [rip + {on}], 0",
    "je 1f",
    "mov rax, qword ptr [rbx + 0x3a60]",
    "test rax, rax",
    "jz 1f",
    "mov rcx, qword ptr [rax + 0x3710]",
    "or rcx, qword ptr [rax + 0x3718]",
    "mov rdx, qword ptr [rax + 0x3720]",
    "not rdx",
    "and rcx, rdx",
    "bt rcx, 56",
    "jnc 1f",
    "mov rax, qword ptr [rsi + 0x10]",
    "test rax, rax",
    "jz 2f",
    "mov rax, qword ptr [rax + 0x3a60]",
    "test rax, rax",
    "jz 2f",
    "mov rcx, qword ptr [rax + 0x3710]",
    "or rcx, qword ptr [rax + 0x3718]",
    "mov rdx, qword ptr [rax + 0x3720]",
    "not rdx",
    "and rcx, rdx",
    "bt rcx, 56",
    "jc 1f",
    "2:",
    "lock inc qword ptr [rip + {cnt}]",
    // sample ring: ring[(idx++) & 63] = the skipped friend's details ([rbx+0x3a60], non-zero here)
    "mov rcx, qword ptr [rbx + 0x3a60]",
    "mov edx, 1",
    "lock xadd qword ptr [rip + {ridx}], rdx",
    "and edx, 63",
    "lea rax, [rip + {ring}]",
    "mov qword ptr [rax + rdx*8], rcx",
    "jmp qword ptr [rip + {skip}]",
    "1:",
    "mov rax, qword ptr [rsi + 0x10]",
    "mov rcx, qword ptr [rax + 0x3308]",
    "jmp qword ptr [rip + {back}]",
    on = sym SE_ATTR_EXP_ON,
    cnt = sym SE_ATTR_EXP_SKIPS,
    ridx = sym SE_ATTR_EXP_RING_IDX,
    ring = sym SE_ATTR_EXP_RING,
    skip = sym SE_ATTR_EXP_SKIP,
    back = sym SE_ATTR_EXP_BACK,
);

unsafe fn install_expendable(b: usize) -> Result<(), String> {
    use crate::engineguard::{alloc_near, bytes_at, make_executable, write_code_for};
    let site = b + RVA_EXP_SITE;
    match bytes_at::<11>(site) {
        Some(x) if x == EXP_SITE => {}
        Some(x) if x[0] == 0xe9 || x[0] == 0xe8 => return Err(format!("exe+{RVA_EXP_SITE:#x} is already patched (Alex Zhao's attribute DLL?)")),
        Some(x) => return Err(format!("exe+{RVA_EXP_SITE:#x} differs ({:02x?})", x)),
        None => return Err(format!("exe+{RVA_EXP_SITE:#x} not readable")),
    }
    if bytes_at::<7>(b + RVA_EXP_BACK) != Some(EXP_NEXT) { return Err(format!("exe+{RVA_EXP_BACK:#x} differs")); }
    SE_ATTR_EXP_BACK.store(b + RVA_EXP_BACK, Ordering::SeqCst);
    SE_ATTR_EXP_SKIP.store(b + RVA_EXP_SKIP, Ordering::SeqCst);
    let page = alloc_near(site).ok_or("no free page within rel32 reach")?;
    let mut code = vec![0xff, 0x25, 0, 0, 0, 0]; // jmp [rip+0]
    code.extend_from_slice(&(se_attr_exp_entry as *const () as u64).to_le_bytes());
    core::ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len());
    make_executable(page, code.len());
    let rel = page as i64 - (site as i64 + 5);
    if rel < i32::MIN as i64 || rel > i32::MAX as i64 { return Err("stub out of rel32 reach".into()); }
    let mut patch = [0x90u8; 11];
    patch[0] = 0xe9;
    patch[1..5].copy_from_slice(&(rel as i32).to_le_bytes());
    write_code_for("attr_expendable", KEYS[F_EXPENDABLE], site, &patch)
}

// --------------------------------------------------------------------------------------------
// install
// --------------------------------------------------------------------------------------------

/// After battlefix::install (the morale features need its detour).
pub fn install(t: &Table) {
    let b = t.base();
    let cfg = cfg_enabled();
    let mut states: [String; N_FEATURES + 1] = core::array::from_fn(|f| {
        if f < N_FEATURES && !cfg[f] { format!("off ({}=0)", KEYS[f]) } else { String::new() }
    });
    if !cfg.iter().any(|&c| c) {
        states[N_FEATURES] = "off (no attribute feature on)".into();
        log!("attributes: all off");
        let _ = STATES.set(states);
        return;
    }
    // Behaviours first: a key is only remapped (and so only shows in the UI) when its behaviour
    // is live, so no tooltip promises something that does nothing.
    for f in 0..N_FEATURES {
        if !cfg[f] { continue; }
        states[f] = if f == F_MOUNTAIN {
            // SAFETY: site and the next instruction verified first.
            match unsafe { install_mountain(b) } { Ok(()) => "installed".into(), Err(e) => format!("inert: {e}") }
        } else if f == F_EXPENDABLE {
            // SAFETY: site bytes verified first.
            match unsafe { install_expendable(b) } { Ok(()) => "installed".into(), Err(e) => format!("inert: {e}") }
        } else if crate::battlefix::morale_hooked() {
            "installed (battlefix morale detour)".into()
        } else {
            "inert: battlefix morale_contribution detour not installed".into()
        };
        if states[f].starts_with("installed") { CFG_REMAP[f].store(true, Ordering::SeqCst); }
    }
    if CFG_REMAP.iter().any(|c| c.load(Ordering::SeqCst)) {
        // SAFETY: the call bytes and their target are verified first; written with threads frozen.
        states[N_FEATURES] = match unsafe { install_names(b) } {
            Ok(()) => { NAMES_ON.store(true, Ordering::SeqCst); "installed".into() }
            Err(e) => format!("inert: {e}"),
        };
    } else {
        states[N_FEATURES] = "not installed (no behaviour installed)".into();
    }
    log!("attributes: key names: {}", states[N_FEATURES]);
    let names_on = NAMES_ON.load(Ordering::SeqCst);
    for f in 0..N_FEATURES {
        if cfg[f] && !names_on && states[f].starts_with("installed") {
            states[f] = format!("inert: key names not installed ({})", states[f]);
        }
        if cfg[f] && names_on && CFG_REMAP[f].load(Ordering::SeqCst) {
            ON[f].store(true, Ordering::SeqCst);
            if f == F_MOUNTAIN { SE_ATTR_MB_ON.store(1, Ordering::SeqCst); }
            if f == F_EXPENDABLE { SE_ATTR_EXP_ON.store(1, Ordering::SeqCst); }
        }
        log!("attributes: {}: {}", ATTR_KEYS[f], states[f]);
    }
    let _ = STATES.set(states);
}

// --------------------------------------------------------------------------------------------
// natives
// --------------------------------------------------------------------------------------------

/// true when the running campaign is multiplayer, or when that cannot be read (refuse to be safe).
unsafe fn campaign_is_mp(l: *mut LuaState) -> bool {
    let Some(api) = lua::api() else { return true };
    let top = (api.gettop)(l);
    (api.getfield)(l, lua::LUA_GLOBALSINDEX, c"cm".as_ptr());
    if (api.type_)(l, -1) != 5 { (api.settop)(l, top); return true; } // LUA_TTABLE
    (api.getfield)(l, -1, c"is_multiplayer".as_ptr());
    (api.pushvalue)(l, -2);
    let mp = if (api.pcall)(l, 1, 1, 0) == 0 { (api.toboolean)(l, -1) != 0 } else { true };
    (api.settop)(l, top);
    mp
}

/// se_attr_force_grant(force_cqi, key, side, pos [, filter]) -> true when stored (or already
/// stored); false on an unknown key or filter, a full list (256), multiplayer, or key names not
/// installed. filter: "all" (default), "retinue" (the general's own units) or a unit class key
/// such as "cav_shk". Steady Ranks is never applied to an Expendable unit (bit 56).
unsafe extern "C" fn se_attr_force_grant(l: *mut LuaState) -> c_int {
    let Some(api) = lua::api() else { return 0 };
    let cqi = (api.tointeger)(l, 1) as u32;
    let key = lua::to_str(l, 2);
    let side = (api.tointeger)(l, 3) as i32;
    let pos = (api.tointeger)(l, 4) as i32;
    let filter = if (api.type_)(l, 5) == 4 { parse_filter(&lua::to_str(l, 5)) } else { Some(Filter::All) }; // 4 = LUA_TSTRING
    let ok = (|| {
        if !NAMES_ON.load(Ordering::Relaxed) { return false; }
        let Some(i) = bit_for_key(key.as_bytes()) else { return false };
        if !GRANTABLE[i] || !ON[i].load(Ordering::Relaxed) { return false; }
        let Some(filter) = filter else { return false };
        if campaign_is_mp(l) { return false; }
        let mut g = GRANTS.lock().unwrap_or_else(|p| p.into_inner());
        let bit = ATTR_BITS[i];
        // the same grant twice (two generals in one army) is stored once
        if g.iter().any(|e| e.cqi == cqi && e.bit == bit && e.side == side && e.pos == pos && e.filter == filter) { return true; }
        if g.len() >= GRANT_CAP { return false; }
        g.push(Grant { cqi, bit, side, pos, filter });
        true
    })();
    bump(if ok { &GRANTS_STORED } else { &GRANTS_REFUSED });
    (api.pushboolean)(l, ok as c_int);
    1
}

/// Set when the battle-side reads exist (all false until that RE is done and tested).
const LINK_READY: bool = false; // unit -> force (needed by every grant)
const RETINUE_READY: bool = false;
const CLASS_READY: bool = false;

/// se_attr_ready(filter [, key]) -> true only when a grant with this filter (and key, if given)
/// really applies in battle. segate gates removing a character's old effect on it.
unsafe extern "C" fn se_attr_ready(l: *mut LuaState) -> c_int {
    let Some(api) = lua::api() else { return 0 };
    let f = if (api.type_)(l, 1) == 4 { parse_filter(&lua::to_str(l, 1)) } else { Some(Filter::All) };
    let key_ok = if (api.type_)(l, 2) == 4 {
        bit_for_key(lua::to_str(l, 2).as_bytes()).is_some_and(|i| ON[i].load(Ordering::Relaxed) || i == F_MOUNTAIN && SE_ATTR_MB_ON.load(Ordering::Relaxed) != 0)
    } else { true };
    let ok = NAMES_ON.load(Ordering::Relaxed) && key_ok && LINK_READY && match f {
        Some(Filter::All) => true,
        Some(Filter::Retinue) => RETINUE_READY,
        Some(Filter::Class(_)) => CLASS_READY,
        None => false,
    };
    (api.pushboolean)(l, ok as c_int);
    1
}

/// se_attr_force_clear() -> true
unsafe extern "C" fn se_attr_force_clear(l: *mut LuaState) -> c_int {
    let Some(api) = lua::api() else { return 0 };
    GRANTS.lock().unwrap_or_else(|p| p.into_inner()).clear();
    PROBE.lock().unwrap_or_else(|p| p.into_inner()).clear();
    PROBE_UNITS.lock().unwrap_or_else(|p| p.into_inner()).clear();
    for x in SE_ATTR_MB_RING.iter().chain(SE_ATTR_EXP_RING.iter()) { x.store(0, Ordering::Relaxed); }
    (api.pushboolean)(l, 1);
    1
}

fn info() -> String {
    let c = |a: &AtomicU64| a.load(Ordering::Relaxed);
    let mut s = format!("names={};", NAMES_ON.load(Ordering::Relaxed) as u8);
    for f in 0..N_FEATURES { s.push_str(&format!("{}={};", ATTR_KEYS[f], ON[f].load(Ordering::Relaxed) as u8)); }
    s.push_str(&format!(
        "mb_skips={};exp_skips={};parsed={};remapped={};steady_ignored={};oath_set={};oath_cleared={};grants={};grants_stored={};grants_refused={};grant_units={};grant_no_link={}",
        c(&SE_ATTR_MB_SKIPS), c(&SE_ATTR_EXP_SKIPS), c(&PARSED), c(&REMAPPED), c(&STEADY_IGNORED), c(&OATH_SET), c(&OATH_CLEARED),
        GRANTS.lock().map(|g| g.len()).unwrap_or(0), c(&GRANTS_STORED), c(&GRANTS_REFUSED), c(&GRANT_UNITS), c(&GRANT_NO_LINK),
    ));
    if let Some(st) = STATES.get() {
        for f in 0..N_FEATURES { s.push_str(&format!("|{}_state={}", ATTR_KEYS[f], st[f].replace('|', "/"))); }
        s.push_str(&format!("|names_state={}", st[N_FEATURES].replace('|', "/")));
    }
    s
}

/// se_attr_info() -> "names=1;190e_steady_ranks=1;...;parsed=N;...|..._state=..."
unsafe extern "C" fn se_attr_info(l: *mut LuaState) -> c_int {
    lua::push_str(l, &info());
    1
}

pub unsafe fn register(l: *mut LuaState) {
    lua::set_global_fn(l, "se_attr_force_grant", se_attr_force_grant);
    lua::set_global_fn(l, "se_attr_force_clear", se_attr_force_clear);
    lua::set_global_fn(l, "se_attr_info", se_attr_info);
    lua::set_global_fn(l, "se_attr_units", se_attr_units);
    lua::set_global_fn(l, "se_attr_probe_arm", se_attr_probe_arm);
    lua::set_global_fn(l, "se_attr_ready", se_attr_ready);
    lua::set_global_fn(l, "se_attr_probe", se_attr_probe);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keys() {
        assert_eq!(bit_for_key(b"190e_oathbound"), Some(F_OATH));
        assert_eq!(bit_for_key(b"190e_oath"), None);
        assert!(ATTR_BITS.iter().all(|&b| b >= 49 && b < MARK_GRANTS_DONE)); // 49-56 Alex, 57-60 ours
        assert!(has(1u64 << 63, MARK_SE_UNBREAKABLE));
        assert!(parse_filter("") == Some(Filter::All) && parse_filter("retinue") == Some(Filter::Retinue));
        assert!(parse_filter("cav_shk") == Some(Filter::Class("cav_shk".into())) && parse_filter("a b").is_none());
    }
    /// Pins the attribute struct layout read from exe 0xa57340 (11 Dec): has-masks at +0x18 and
    /// +0x20, removed-mask at +0x28, struct at details+0x36f8; the asm stubs use the summed offsets.
    #[test]
    fn struct_layout() {
        assert_eq!((MASK_HAS_A, MASK_HAS_B, MASK_REMOVED), (0x18, 0x20, 0x28));
        assert_eq!(ATTR_STRUCT, 0x36f8);
        assert_eq!(MORALE_OWNER_DETAILS, 0x3a60);
        assert!(!include_str!("attributes.rs").contains(concat!("[rax + 0x", "328]")), "morale-side asm must use +0x3a60");
        assert_eq!(ATTR_STRUCT + MASK_HAS_A, 0x3710);
        assert_eq!(ATTR_STRUCT + MASK_HAS_B, 0x3718);
        assert_eq!(ATTR_STRUCT + MASK_REMOVED, 0x3720);
        // the stubs hard-code those three offsets
        let src = include_str!("attributes.rs");
        assert!(src.contains("[rcx + 0x3710]") && src.contains("[rcx + 0x3718]") && src.contains("[rcx + 0x3720]"));
        assert!(src.contains("[rax + 0x3710]") && src.contains("[rax + 0x3718]") && src.contains("[rax + 0x3720]"));
        // effective = (a | b) & !removed
        assert_eq!(effective(1 << 57, 0, 0), 1 << 57);
        assert_eq!(effective(0, 1 << 59, 0), 1 << 59);
        assert_eq!(effective(1 << 40, 1 << 40, 1 << 40), 0);
        // markers never collide with attribute bits, and bit 48 (unknown) is never ours
        assert_eq!(MARKERS & ATTR_BITS.iter().fold(0u64, |m, &b| m | (1u64 << b)), 0);
        assert!(!ATTR_BITS.contains(&BIT_UNKNOWN));
        assert_eq!(ATTR_BITS[F_EXPENDABLE], 56);
        assert_eq!(NATIVE_BITS[F_EXPENDABLE], 29);
        assert!(!GRANTABLE[F_EXPENDABLE]);
    }
}
