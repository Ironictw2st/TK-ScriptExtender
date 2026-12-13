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
//! 3. **Oathbound** (cfg `attr_oathbound`, bit 58, default ON since 11 Dec): the five engine
//!    "unbreakable" tests in battle unit code (calls to 0xa57340 with bit 40) are redirected to
//!    oath_test, which answers yes for an Oathbound unit while its own retinue general is present
//!    and was never lost (retinue table at [unit+0x80]+0x238, see retinue_general_ok). Writes nothing
//!    (the engine rewrites the unit's "has B" mask all the time; 11 Dec proof battle).
//! 4. **Forest Born** (cfg `attr_forest_born`, bit 59, replaces Mountain Born 11 Dec): a soldier in
//!    forest gains no fatigue (hook at exe+0x22da692, see install_forest). Old Mountain Born note:
//!    the fatigue tick (0x22da460) skips the
//!    uphill multiplier (kv fatigue gradient_shallow / steep / very_steep). 8-byte movss at
//!    exe+0x22da610 -> jmp to a stub + 3 nops; the stub returns to +0x22da618 or skips to
//!    +0x22da692 (where esi, the fatigue amount, is used unchanged).
//! 5. **Force grants** (campaign natives, for skill effects such as Oathbound; segate's Lua):
//!    `se_attr_force_grant(force_cqi, key, side, pos)` -> bool, `se_attr_force_clear()` -> true.
//!    In battle a bound army's granted bits are looked up (army_grant_bits), never written.
//!    OPEN: the automatic battle army -> (side, pos) bind (no campaign cqi exists in battle memory,
//!    11 Dec probe); se_attr_bind_ptr is a test-only stand-in. se_attr_ready stays false until then.
//!
//! MP: every feature changes the battle simulation; the three cfg keys are in build::sync_tag.
//! Grants refuse in MP for now (false), until the apply path is deterministic and tested.

use crate::addrs::Table;
use crate::log;
use crate::lua::{self, LuaState};
use core::ffi::{c_int, c_void};
use core::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

type P = *mut c_void;

pub const F_STEADY: usize = 0;
pub const F_OATH: usize = 1;
pub const F_MOUNTAIN: usize = 2;
pub const F_EXPENDABLE: usize = 3;
pub const N_FEATURES: usize = 4;
pub const KEYS: [&str; N_FEATURES] = ["attr_steady_ranks", "attr_oathbound", "attr_forest_born", "attr_expendable"];
/// DB keys (unit_attributes_tables) and their bits, same order as the features. Expendable is
/// Alex Zhao's (ported with permission): his reused key `mounted_fire` (native bit 29, unused by
/// vanilla and 190E units, no native test) moves to his bit 56, exactly as his DLL does.
pub const ATTR_KEYS: [&str; N_FEATURES] = ["190e_steady_ranks", "190e_oathbound", "190e_forest_born", "mounted_fire"];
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
/// Default per feature when the cfg has no line for it. Steady Ranks and Expendable PASS (proof
/// battle 11 Dec 6:25 PM); Oathbound PASS in its retinue-general form (6:48 PM: on while the unit's
/// own general lives, off once he is lost), ON by the user's call (8 PM). Forest Born (bit 59, replaced
/// Mountain Born) PASS 12 Dec 6:04 AM (granted unit stays fresh running in forest, control tires);
/// ON by the user's call (default on once the game test passes). cfg `=0` / `=1` still override.
const DEFAULT_ON: [bool; N_FEATURES] = [true, true, true, true];
/// The cfg value of every feature, read once (install and the sync tag agree for the session).
pub fn cfg_enabled() -> [bool; N_FEATURES] {
    *CFG.get_or_init(|| core::array::from_fn(|i| {
        if DEFAULT_ON[i] { crate::build::hook_enabled(KEYS[i]) } else { crate::build::config_value(KEYS[i]).as_deref() == Some("1") }
    }))
}
/// battlefix asks this before installing its morale_contribution detour.
pub fn wants_morale() -> bool {
    let c = cfg_enabled();
    c[F_STEADY]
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
/// Fatigue test ledger (armed only, se_attr_probe_arm): every unit that reaches the gradient block
/// of the fatigue tick writes { entity, details, gradient f32 bits | esi << 32, 0 } (32 bytes).
/// esi = the tick's fatigue amount before the gradient multiplier. 131072 records.
const FT_RING: usize = 1 << 17;
static SE_ATTR_FT_ARMED: AtomicUsize = AtomicUsize::new(0);
static SE_ATTR_FT_IDX: AtomicU64 = AtomicU64::new(0);
static SE_ATTR_FT_RING: [AtomicU64; FT_RING * 4] = [const { AtomicU64::new(0) }; FT_RING * 4];
/// Test-only marker keys (never in shipped data): they get spare bits 49-51 so a test battle can
/// tell its control units apart. No code reads these bits.
const MARK_KEYS: [&str; 3] = ["190e_test_mark_a", "190e_test_mark_b", "190e_test_mark_c"];
const MARK_BITS: [u32; 3] = [49, 50, 51];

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
enum Filter { All, Retinue, RetinueAt(u8), Class(String), Unit(String) }
/// "retinue:<n>" = the retinue of the army's n-th general (0-based, in the army's retinue table
/// order, which should match the campaign force's character order: checked in game, see
/// se_attr_unit_bits' ridx). User 12 Dec: a general's own career reaches his own retinue even
/// when he does not command. "retinue" alone stays the commander's retinue.
const RETINUE_AT_MAX: u8 = 7;
/// "unit:<unit key>" = only the battle units of that land/main unit key (user 13 Dec: Forest Born
/// for 3 Shanyue units by script, not by land_units data). Matched at bind by the unit's type().
const UNIT_KEY_MAX: usize = 64;
fn parse_filter(s: &str) -> Option<Filter> {
    if let Some(k) = s.strip_prefix("unit:") {
        let ok = !k.is_empty() && k.len() <= UNIT_KEY_MAX && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        return ok.then(|| Filter::Unit(k.to_string()));
    }
    if let Some(n) = s.strip_prefix("retinue:") {
        let ok = !n.is_empty() && n.len() <= 2 && n.bytes().all(|b| b.is_ascii_digit()) && (n.len() == 1 || !n.starts_with('0'));
        return n.parse::<u8>().ok().filter(|&v| ok && v <= RETINUE_AT_MAX).map(Filter::RetinueAt);
    }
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
    let key = core::slice::from_raw_parts(p, n);
    if got == BIT_UNKNOWN {
        if let Some(i) = MARK_KEYS.iter().position(|k| k.as_bytes() == key) {
            core::ptr::write_unaligned(bit_p, MARK_BITS[i]);
            return r;
        }
    }
    if let Some(i) = bit_for_key(key) {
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
    let r = morale_filter_inner(unit, st, kind, value);
    if PROBE_ARMED.load(Ordering::Relaxed) { ledger_note(unit, st, kind, value, r.is_some()); }
    r
}

// ---- morale test ledger (armed only): per unit, every contribution kind the detour saw ----
const LEDGER_UNITS: usize = 96;
const LEDGER_KINDS: usize = 64;
#[derive(Clone)]
struct Led {
    unit: usize, det: usize, mask0: u64, mask: u64,
    n: [u32; LEDGER_KINDS], sum: [i64; LEDGER_KINDS], min: [i32; LEDGER_KINDS],
    drop_n: u32, drop_sum: i64,
}
static LEDGER: Mutex<Vec<Led>> = Mutex::new(Vec::new());

unsafe fn ledger_note(unit: usize, st: usize, kind: u32, value: i32, dropped: bool) {
    let mask = unit_bits(unit, st) | (core::ptr::read_unaligned(cell_b(st)) & (MARKERS | (1u64 << BIT_UNBREAKABLE)));
    let mut g = LEDGER.lock().unwrap_or_else(|p| p.into_inner());
    let i = match g.iter().position(|e| e.unit == unit) {
        Some(i) => i,
        None => {
            if g.len() >= LEDGER_UNITS { return; }
            g.push(Led { unit, det: rq(unit + MORALE_OWNER_DETAILS), mask0: mask, mask, n: [0; LEDGER_KINDS], sum: [0; LEDGER_KINDS],
                         min: [0; LEDGER_KINDS], drop_n: 0, drop_sum: 0 });
            g.len() - 1
        }
    };
    let e = &mut g[i];
    let k = (kind as usize).min(LEDGER_KINDS - 1);
    e.n[k] = e.n[k].saturating_add(1);
    e.sum[k] += value as i64;
    e.min[k] = e.min[k].min(value);
    e.mask = mask;
    if dropped { e.drop_n += 1; e.drop_sum += value as i64; }
}

unsafe fn morale_filter_inner(unit: usize, st: usize, kind: u32, value: i32) -> Option<usize> {
    // No writes into the unit (11 Dec proof battle: the engine rewrites the "has B" mask all the
    // time, so written bits and markers kept vanishing). Granted bits are looked up per army instead.
    probe_unit(unit, attrs(st)); // armed only; once per unit
    let m = unit_bits(unit, st);
    if ON[F_STEADY].load(Ordering::Relaxed) && kind == MORALE_FRIENDS_ROUTING && value < 0 && has(m, ATTR_BITS[F_STEADY]) {
        bump(&STEADY_IGNORED);
        return Some(1);
    }
    None
}

/// The unit's attribute bits as our features see them: its own masks plus bits granted to its army.
unsafe fn unit_bits(unit: usize, st: usize) -> u64 {
    let own = attrs(st);
    let army = if readable(unit + 0x80, 8) { rq(unit + 0x80) } else { 0 };
    if army != 0 && !GRANTS_EMPTY.load(Ordering::Relaxed) && BIND_TRIES.load(Ordering::Relaxed) < BIND_TRY_CAP && !is_bound(army) {
        NEED_BIND.store(true, Ordering::Relaxed);
    }
    let mut g = if army != 0 { army_grant_bits(army, unit) } else { 0 };
    g |= unit_key_grant_bits(unit);
    if has(own, BIT_EXPENDABLE) { g &= !(1u64 << ATTR_BITS[F_STEADY]); }
    own | g
}

// ---- Oathbound: retinue general state (exe 0x238b4c0, read 11 Dec) ----
// retinue id = [[unit+0x58]+0x574] (-1 = none). Army [unit+0x80]: retinue table at +0x238 (ptr),
// count at +0x234, entries 0x18 bytes: +0 general's unit, +8 retinue id, +0xc "general lost"
// count (> 0 -> the engine sends kind 22), +0x10 "in range" count, +0x14 general present (byte).
// Without a retinue the army-wide copies are used: +0x1a0 present, +0x1a4 lost, +0x1a8 in range.
const RET_TABLE: usize = 0x238;
const RET_COUNT: usize = 0x234;
const RET_ENTRY: usize = 0x18;

/// Some(true) when the unit's own general is present and was never lost; None when unreadable.
unsafe fn retinue_general_ok(unit: usize) -> Option<bool> {
    if !readable(unit + 0x80, 8) || !readable(unit + 0x58, 8) { return None; }
    let army = rq(unit + 0x80);
    let rr = rq(unit + 0x58);
    if army < 0x10000 || rr < 0x10000 || !readable(rr + 0x574, 4) || !readable(army + RET_TABLE, 8) { return None; }
    let rid = core::ptr::read_unaligned((rr + 0x574) as *const i32);
    if rid == -1 {
        if !readable(army + 0x1a0, 8) { return None; }
        let present = *((army + 0x1a0) as *const u8) != 0;
        let lost = core::ptr::read_unaligned((army + 0x1a4) as *const u32) > 0;
        return Some(present && !lost);
    }
    let tab = rq(army + RET_TABLE);
    let n = core::ptr::read_unaligned((army + RET_COUNT) as *const u32) as usize;
    if tab < 0x10000 || n == 0 || n > 64 || !readable(tab, n * RET_ENTRY) { return None; }
    for i in 0..n {
        let e = tab + i * RET_ENTRY;
        if core::ptr::read_unaligned((e + 8) as *const i32) == rid {
            let lost = core::ptr::read_unaligned((e + 0xc) as *const u32) > 0;
            let present = *((e + 0x14) as *const u8) != 0;
            return Some(present && !lost);
        }
    }
    Some(false)
}

/// Engine "unbreakable" tests (bit 40) in battle unit code: `add rcx,0x36f8; mov edx,0x28;
/// call 0xa57340` at these five calls (read 11 Dec; a sixth, exe 0x2e25d03, takes another object
/// and is left alone). They are redirected to oath_test.
const RVA_UNBREAKABLE_CALLS: [usize; 5] = [0x2377fbb, 0x23a7b6a, 0x23af812, 0x23c6b64, 0x23c89b7];
const RVA_ATTR_TEST: usize = 0xa57340;
static ORIG_ATTR_TEST: AtomicUsize = AtomicUsize::new(0);

/// Stands in for 0xa57340(struct, bit) at the unbreakable calls: the engine's own answer, or true
/// for an Oathbound unit whose retinue general is present. Writes nothing.
unsafe extern "C" fn oath_test(st: P, bit: u32) -> u8 {
    let orig: unsafe extern "C" fn(P, u32) -> u8 = core::mem::transmute(ORIG_ATTR_TEST.load(Ordering::Relaxed));
    let r = orig(st, bit);
    if r != 0 || bit != BIT_UNBREAKABLE || !ON[F_OATH].load(Ordering::Relaxed) { return r; }
    let unit = (st as usize).wrapping_sub(ATTR_STRUCT);
    // type check: this unit object keeps a pointer to itself at +0x3a60 (11 Dec probe)
    if unit < 0x10000 || unit & 7 != 0 || !readable(unit + MORALE_OWNER_DETAILS, 8) || rq(unit + MORALE_OWNER_DETAILS) != unit { return r; }
    if !has(unit_bits(unit, st as usize), ATTR_BITS[F_OATH]) { return r; }
    if retinue_general_ok(unit) == Some(true) { bump(&OATH_SET); 1 } else { bump(&OATH_CLEARED); r }
}

unsafe fn install_oath(b: usize) -> Result<(), String> {
    use crate::engineguard::{alloc_near, bytes_at, make_executable, write_code_for};
    ORIG_ATTR_TEST.store(b + RVA_ATTR_TEST, Ordering::SeqCst);
    // check every site first (all or nothing)
    let mut sites = Vec::new();
    for &rva in RVA_UNBREAKABLE_CALLS.iter() {
        let site = b + rva;
        let Some(x) = bytes_at::<17>(site - 12) else { return Err(format!("exe+{rva:#x} not readable")) };
        if x[..12] != [0x48, 0x81, 0xc1, 0xf8, 0x36, 0x00, 0x00, 0xba, 0x28, 0x00, 0x00, 0x00] || x[12] != 0xe8 {
            return Err(format!("exe+{rva:#x} differs ({:02x?})", x));
        }
        let tgt = (site as i64 + 5 + i32::from_le_bytes([x[13], x[14], x[15], x[16]]) as i64) as usize;
        if tgt != b + RVA_ATTR_TEST { return Err(format!("exe+{rva:#x} already redirected (to {tgt:#x})")); }
        sites.push(site);
    }
    for site in sites {
        let page = alloc_near(site).ok_or("no free page within rel32 reach")?;
        let mut code = vec![0x48, 0xb8];
        code.extend_from_slice(&(oath_test as *const () as u64).to_le_bytes());
        code.extend_from_slice(&[0xff, 0xe0]); // mov rax, imm64; jmp rax
        core::ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len());
        make_executable(page, code.len());
        let rel = page as i64 - (site as i64 + 5);
        if rel < i32::MIN as i64 || rel > i32::MAX as i64 { return Err("stub out of rel32 reach".into()); }
        let mut patch = [0xe8u8, 0, 0, 0, 0];
        patch[1..].copy_from_slice(&(rel as i32).to_le_bytes());
        write_code_for("attr_oathbound", KEYS[F_OATH], site, &patch)?;
    }
    Ok(())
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

/// Unit / details byte snapshots for the link search (armed only): the unit object up to its
/// details pointer, and the details object up to the end of the attribute struct.
const UNIT_SNAP: usize = MORALE_OWNER_DETAILS + 8;
const DET_SNAP: usize = ATTR_STRUCT + 0x38;
struct UnitSnap { unit: usize, army: usize, bytes: Vec<u8>, det: Vec<u8> }
static UNIT_SNAPS: Mutex<Vec<UnitSnap>> = Mutex::new(Vec::new());

unsafe fn snap(p: usize, n: usize) -> Vec<u8> {
    if readable(p, n) { core::slice::from_raw_parts(p as *const u8, n).to_vec() } else { Vec::new() }
}

unsafe fn probe_unit(unit: usize, mask: u64) {
    if !PROBE_ARMED.load(Ordering::Relaxed) { return; }
    {
        let mut u = PROBE_UNITS.lock().unwrap_or_else(|p| p.into_inner());
        if u.len() < 512 && !u.iter().any(|&(x, _, _)| x == unit) { u.push((unit, rq(unit + MORALE_OWNER_DETAILS), mask)); }
    }
    {
        let mut s = UNIT_SNAPS.lock().unwrap_or_else(|p| p.into_inner());
        if s.len() < 64 && !s.iter().any(|x| x.unit == unit) {
            let army = if readable(unit + 0x80, 8) { rq(unit + 0x80) } else { 0 };
            s.push(UnitSnap { unit, army, bytes: snap(unit, UNIT_SNAP), det: snap(rq(unit + MORALE_OWNER_DETAILS), DET_SNAP) });
        }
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
    // several needles: search every snapshot (armies, their one-level derefs, units, details)
    let top = (api.gettop)(l);
    if top >= 2 {
        let s = UNIT_SNAPS.lock().unwrap_or_else(|p| p.into_inner());
        let find = |b: &[u8], v: u32| -> Vec<usize> {
            (0..b.len().saturating_sub(3)).step_by(4).filter(|&o| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) == v).collect()
        };
        let mut out = String::new();
        for i in 1..=top.min(16) {
            let v = (api.tointeger)(l, i) as u32;
            let mut hits = Vec::new();
            for (ai, a) in g.iter().enumerate() {
                for o in find(&a.bytes, v) { hits.push(format!("A{ai}+{o:#x}")); }
                for (q, d) in a.deref.iter().enumerate() { for o in find(d, v) { hits.push(format!("A{ai}[+{:#x}]+{o:#x}", q * 8)); } }
            }
            for (ui, u) in s.iter().enumerate() {
                let ai = g.iter().position(|a| a.army == u.army).map(|x| x as i64).unwrap_or(-1);
                let gen = g.iter().any(|a| a.general == u.unit);
                for o in find(&u.bytes, v) { hits.push(format!("U{ui}(A{ai}{})+{o:#x}", if gen { ",gen" } else { "" })); }
                for o in find(&u.det, v) { hits.push(format!("D{ui}(A{ai})+{o:#x}", )); }
            }
            let n = hits.len();
            hits.truncate(40);
            out.push_str(&format!("{v}:n={n}:{}|", hits.join(",")));
        }
        lua::push_str(l, &out);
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

/// se_attr_probe_arm(on) -> on : arm/disarm the read-only unit + army probe (default off).
unsafe extern "C" fn se_attr_probe_arm(l: *mut LuaState) -> c_int {
    let Some(api) = lua::api() else { return 0 };
    let on = (api.toboolean)(l, 1) != 0;
    PROBE_ARMED.store(on, Ordering::SeqCst);
    SE_ATTR_FT_ARMED.store(on as usize, Ordering::SeqCst);
    (api.pushboolean)(l, on as c_int);
    1
}

/// Test bits of a mask as letters: S steady, O oath, M mountain, E expendable, a/b/c markers,
/// U unbreakable (40), g grants done (61), L general lost (62), u SE set unbreakable (63).
fn tags(m: u64) -> String {
    let mut s = String::new();
    for (bit, c) in [(57, 'S'), (58, 'O'), (59, 'M'), (56, 'E'), (49, 'a'), (50, 'b'), (51, 'c'), (40, 'U'),
                     (MARK_GRANTS_DONE, 'g'), (MARK_GENERAL_LOST, 'L'), (MARK_SE_UNBREAKABLE, 'u')] {
        if has(m, bit) { s.push(c); }
    }
    if s.is_empty() { s.push('-'); }
    s
}

/// se_attr_ledger([kind]) -> one line per unit the morale detour saw while armed:
/// "<i>:<det>:<tags0>><tags>:k<kind>=n/sum/min;drop=n/sum;k22-24=n|". kind (default 42) selects the
/// detailed kind; the line also counts kinds 4 and 22-24. Read-only; battle-safe.
unsafe extern "C" fn se_attr_ledger(l: *mut LuaState) -> c_int {
    let Some(api) = lua::api() else { return 0 };
    let k = if (api.type_)(l, 1) == 3 { ((api.tointeger)(l, 1) as usize).min(LEDGER_KINDS - 1) } else { MORALE_FRIENDS_ROUTING as usize };
    let g = LEDGER.lock().unwrap_or_else(|p| p.into_inner());
    let mut out = String::new();
    for (i, e) in g.iter().enumerate() {
        let lost: u32 = MORALE_GENERAL_LOST.iter().map(|&x| e.n[x as usize]).sum();
        let kinds: Vec<String> = (0..LEDGER_KINDS).filter(|&x| e.n[x] > 0).map(|x| x.to_string()).collect();
        out.push_str(&format!("{i}:{:#x}:{}>{}:k{k}={}/{}/{};drop={}/{};k4={};k22-24={};kinds={}|",
            e.det, tags(e.mask0), tags(e.mask), e.n[k], e.sum[k], e.min[k], e.drop_n, e.drop_sum,
            e.n[MORALE_GENERAL_ALIVE as usize], lost, kinds.join(".")));
    }
    lua::push_str(l, &out);
    1
}

/// The kv rules object of a fatigue entity, read the way exe 0x1422da621.. does (0x142004d40 then
/// 0x14092f9f0), as plain reads: [[[e+0x60]+0x3f0]+0x20] = x; kv = [x+0x150a8] when byte
/// [x+0x161ea] != 0 (the getter's cached path). None when anything is unreadable or not cached.
unsafe fn kv_rules(entity: usize) -> Option<usize> {
    let rd = |p: usize| if readable(p, 8) { Some(rq(p)) } else { None };
    let a = rd(entity + 0x58 + 8)?;
    let b = rd(a + 0x3f0)?;
    let x = rd(b + 0x20)?;
    if !readable(x + 0x161ea, 1) || *((x + 0x161ea) as *const u8) == 0 { return None; }
    let kv = rd(x + 0x150a8)?;
    if readable(kv + 0x9c8, 4) { Some(kv) } else { None }
}
const KV_GRADIENT: [usize; 3] = [0x8f8, 0x960, 0x9c8]; // used for gradient > 0.05 / > 0.1 / > 0.2
const GRAD_STEPS: [f32; 3] = [0.05, 0.1, 0.2];

/// se_attr_fatigue() -> "kv=<p50>,<p75>,<p100>;records=N|<det>:<tags>:ticks=..;band=n0/n1/n2/n3;
/// neg=..;esi=..;g_mean=..;delta=..|..." per details pointer. band k = gradient above step k
/// (0 = none); neg = ticks with gradient < -0.05; delta = sum over gradient ticks of
/// esi * (pct - 100) / 100, i.e. the fatigue the gradient block changes (applied for most units,
/// avoided for a Mountain Born unit, whose ticks skip the block). Read-only; battle-safe.
unsafe extern "C" fn se_attr_fatigue(l: *mut LuaState) -> c_int {
    let total = SE_ATTR_FT_IDX.load(Ordering::Relaxed) as usize;
    let n = total.min(FT_RING);
    struct Agg { det: usize, ent: usize, ticks: u32, band: [u32; 4], neg: u32, esi: i64, gsum: f64, dband: [i64; 4] }
    let mut aggs: Vec<Agg> = Vec::new();
    for i in 0..n {
        let ent = SE_ATTR_FT_RING[i * 4].load(Ordering::Relaxed) as usize;
        let det = SE_ATTR_FT_RING[i * 4 + 1].load(Ordering::Relaxed) as usize;
        let w = SE_ATTR_FT_RING[i * 4 + 2].load(Ordering::Relaxed);
        let g = f32::from_bits(w as u32);
        let esi = (w >> 32) as u32 as i32;
        let j = match aggs.iter().position(|a| a.det == det) {
            Some(j) => j,
            None => { if aggs.len() >= 64 { continue; } aggs.push(Agg { det, ent, ticks: 0, band: [0; 4], neg: 0, esi: 0, gsum: 0.0, dband: [0; 4] }); aggs.len() - 1 }
        };
        let a = &mut aggs[j];
        let b = GRAD_STEPS.iter().rposition(|&s| g > s).map(|x| x + 1).unwrap_or(0);
        a.ticks += 1; a.band[b] += 1; a.esi += esi as i64; a.gsum += g as f64; a.dband[b] += esi as i64;
        if g < -0.05 { a.neg += 1; }
    }
    let kv = aggs.iter().find_map(|a| kv_rules(a.ent));
    let pct: Option<[i32; 3]> = kv.map(|k| core::array::from_fn(|i| core::ptr::read_unaligned((k + KV_GRADIENT[i]) as *const i32)));
    let masks = PROBE_UNITS.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let mut out = match pct { Some(p) => format!("kv={},{},{};records={total}|", p[0], p[1], p[2]), None => format!("kv=?;records={total}|") };
    for a in aggs.iter() {
        let m = masks.iter().find(|&&(_, d, _)| d == a.det).map(|&(_, _, m)| tags(m)).unwrap_or_else(|| "?".into());
        let delta: i64 = match pct { Some(p) => (1..4).map(|b| a.dband[b] * (p[b - 1] as i64 - 100) / 100).sum(), None => 0 };
        out.push_str(&format!("{:#x}:{m}:ticks={};band={}/{}/{}/{};neg={};esi={};g_mean={:.3};delta={}|",
            a.det, a.ticks, a.band[0], a.band[1], a.band[2], a.band[3], a.neg, a.esi, a.gsum / a.ticks.max(1) as f64, delta));
    }
    lua::push_str(l, &out);
    1
}

/// se_attr_ud(obj) -> where the engine army / unit pointers sit inside a battle script object
/// (e.g. bm:alliances():item(1):armies():item(1), or a script unit's .unit): "ud=<p>;hits=..."
/// with hits "A<i>@+off" (ud+off holds army i of the probe) or "A<i>@[+off]+off2" (one deref),
/// same for "U<k>" (unit k of the unit snapshots). Read-only; armed probe snapshots needed.
unsafe extern "C" fn se_attr_ud(l: *mut LuaState) -> c_int {
    let Some(api) = lua::api() else { return 0 };
    let ud = (api.touserdata)(l, 1) as usize;
    let armies: Vec<usize> = PROBE.lock().unwrap_or_else(|p| p.into_inner()).iter().map(|a| a.army).collect();
    let units: Vec<usize> = UNIT_SNAPS.lock().unwrap_or_else(|p| p.into_inner()).iter().map(|u| u.unit).collect();
    let name = |v: usize| -> Option<String> {
        if v == 0 { return None; }
        if let Some(i) = armies.iter().position(|&a| a == v) { return Some(format!("A{i}")); }
        units.iter().position(|&u| u == v).map(|k| format!("U{k}"))
    };
    let mut hits = Vec::new();
    let mut raw = Vec::new();
    if readable(ud, 0x40) {
        for o in (0..0x40).step_by(8) {
            let v = rq(ud + o);
            raw.push(format!("{v:#x}"));
            if let Some(n) = name(v) { hits.push(format!("{n}@+{o:#x}")); }
            if v >= 0x10000 && v & 7 == 0 && readable(v, 0x100) {
                for o2 in (0..0x100).step_by(8) {
                    if let Some(n) = name(rq(v + o2)) { hits.push(format!("{n}@[+{o:#x}]+{o2:#x}")); }
                }
            }
        }
    }
    lua::push_str(l, &format!("ud={ud:#x};armies={};units={};hits={};raw={}", armies.len(), units.len(), hits.join(","), raw.join(",")));
    1
}

fn parse_hex(s: &str) -> Option<usize> { usize::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok() }

/// se_attr_peek("0x<addr>", len) -> "q0,q1,..." (hex qwords, len <= 0x800, rounded to 8). Read-only;
/// "" when unreadable. Test RE only (armed probe required).
unsafe extern "C" fn se_attr_peek(l: *mut LuaState) -> c_int {
    let Some(api) = lua::api() else { return 0 };
    let a = parse_hex(&lua::to_str(l, 1)).unwrap_or(0);
    let n = ((api.tointeger)(l, 2) as usize).min(0x800) & !7;
    let s = if PROBE_ARMED.load(Ordering::Relaxed) && a & 7 == 0 && n > 0 && readable(a, n) {
        (0..n).step_by(8).map(|o| format!("{:x}", rq(a + o))).collect::<Vec<_>>().join(",")
    } else { String::new() };
    lua::push_str(l, &s);
    1
}

/// se_attr_find("0x<addr>", len, "0x<value>") -> "+off,..." where the qword (or, for values below
/// 2^32, the dword at 4-byte steps) equals value. len <= 0x4000. Read-only; armed probe required.
unsafe extern "C" fn se_attr_find(l: *mut LuaState) -> c_int {
    let Some(api) = lua::api() else { return 0 };
    let a = parse_hex(&lua::to_str(l, 1)).unwrap_or(0);
    let n = ((api.tointeger)(l, 2) as usize).min(0x4000) & !7;
    let v = parse_hex(&lua::to_str(l, 3)).unwrap_or(usize::MAX);
    let mut out = Vec::new();
    if PROBE_ARMED.load(Ordering::Relaxed) && a & 3 == 0 && n > 0 && readable(a, n) {
        if v >> 32 == 0 {
            for o in (0..n - 3).step_by(4) { if core::ptr::read_unaligned((a + o) as *const u32) as usize == v { out.push(format!("+{o:#x}")); } }
        } else {
            for o in (0..n - 7).step_by(8) { if rq(a + o) == v { out.push(format!("+{o:#x}")); } }
        }
    }
    out.truncate(64);
    lua::push_str(l, &out.join(","));
    1
}

/// se_attr_armies() -> "<army>:<units seen>:<general>|..." the engine army pointers the probe saw.
unsafe extern "C" fn se_attr_armies(l: *mut LuaState) -> c_int {
    let g = PROBE.lock().unwrap_or_else(|p| p.into_inner());
    let s: Vec<String> = g.iter().map(|a| format!("{:#x}:{}:{:#x}", a.army, a.units_seen, a.general)).collect();
    let u = UNIT_SNAPS.lock().unwrap_or_else(|p| p.into_inner());
    let us: Vec<String> = u.iter().map(|x| format!("{:#x}@{:#x}", x.unit, x.army)).collect();
    lua::push_str(l, &format!("{}#{}", s.join("|"), us.join(",")));
    1
}

/// Side argument: "attacker" -> 0, "defender" -> 1 (segate's Lua passes strings), or a number
/// 0/1. Anything else -> -1 (refused).
unsafe fn side_arg(l: *mut LuaState, idx: c_int) -> i32 {
    let Some(api) = lua::api() else { return -1 };
    match (api.type_)(l, idx) {
        4 => match lua::to_str(l, idx).as_str() { "attacker" => 0, "defender" => 1, _ => -1 },
        3 => { let v = (api.tointeger)(l, idx) as i32; if v == 0 || v == 1 { v } else { -1 } }
        _ => -1,
    }
}

/// Engine object behind a battle script userdata: [[ud+0]+8] (11 Dec battle probe: alliance,
/// army and unit userdata all hold it this way). 0 when unreadable.
unsafe fn ud_engine(ud: usize) -> usize {
    if ud < 0x10000 || ud & 7 != 0 || !readable(ud, 8) { return 0; }
    let w = rq(ud);
    if w < 0x10000 || w & 7 != 0 || !readable(w + 8, 8) { return 0; }
    let e = rq(w + 8);
    if e < 0x10000 || e & 7 != 0 || !readable(e, 0x300) { return 0; }
    e
}

/// se_attr_bind(army_userdata, "attacker"|"defender", pos) -> granted bits as hex ("" = refused).
/// Called by the SE's own battle chunk (BIND_SRC) for every army; no 190E Lua.
unsafe extern "C" fn se_attr_bind(l: *mut LuaState) -> c_int {
    let Some(api) = lua::api() else { return 0 };
    let army = if (api.type_)(l, 1) == 7 { ud_engine((api.touserdata)(l, 1) as usize) } else { 0 }; // 7 = LUA_TUSERDATA
    let side = side_arg(l, 2);
    let pos = (api.tointeger)(l, 3) as i32;
    let s = if army != 0 && side >= 0 && (0..16).contains(&pos) {
        BOUND_ARMIES.fetch_add(1, Ordering::Relaxed);
        format!("{:x}", bind_army(army, side, pos))
    } else { String::new() };
    lua::push_str(l, &s);
    1
}

/// se_attr_unbind() -> true: forget every battle army (new battle).
unsafe extern "C" fn se_attr_unbind(l: *mut LuaState) -> c_int {
    let Some(api) = lua::api() else { return 0 };
    unbind_all();
    (api.pushboolean)(l, 1);
    1
}

static BOUND_ARMIES: AtomicUsize = AtomicUsize::new(0);

/// se_attr_unit_keys(side, pos) -> "key1,key2" for the "unit:<key>" grants of that army ("" = none,
/// so BIND_SRC skips the unit walk). Used by the SE's own battle chunk.
unsafe extern "C" fn se_attr_unit_keys(l: *mut LuaState) -> c_int {
    let Some(api) = lua::api() else { return 0 };
    let side = side_arg(l, 1);
    let pos = (api.tointeger)(l, 2) as i32;
    let g = GRANTS.lock().unwrap_or_else(|p| p.into_inner());
    lua::push_str(l, &unit_keys_for(&g, side, pos).join(","));
    1
}

fn unit_keys_for(g: &[Grant], side: i32, pos: i32) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for e in g.iter().filter(|e| e.side == side && e.pos == pos) {
        if let Filter::Unit(k) = &e.filter { if !v.contains(k) { v.push(k.clone()); } }
    }
    v
}

/// Bits of the "unit:<key>" grants for (side, pos, key).
fn unit_key_bits(g: &[Grant], side: i32, pos: i32, key: &str) -> u64 {
    g.iter().filter(|e| e.side == side && e.pos == pos && matches!(&e.filter, Filter::Unit(k) if k == key))
        .fold(0u64, |m, e| m | (1u64 << e.bit))
}

/// se_attr_bind_unit(unit_userdata, side, pos, unit_key) -> bits as hex ("" = none or refused).
/// Called by BIND_SRC for each unit whose type() has a "unit:<key>" grant in that army.
unsafe extern "C" fn se_attr_bind_unit(l: *mut LuaState) -> c_int {
    let Some(api) = lua::api() else { return 0 };
    let unit = if (api.type_)(l, 1) == 7 { ud_engine((api.touserdata)(l, 1) as usize) } else { 0 };
    let side = side_arg(l, 2);
    let pos = (api.tointeger)(l, 3) as i32;
    let key = lua::to_str(l, 4);
    let bits = if unit != 0 && side >= 0 {
        let g = GRANTS.lock().unwrap_or_else(|p| p.into_inner());
        unit_key_bits(&g, side, pos, &key)
    } else { 0 };
    let s = if bits != 0 && bind_unit(unit, bits) { bump(&GRANT_UNITS); format!("{bits:x}") } else { String::new() };
    lua::push_str(l, &s);
    1
}

/// Battle bind, run by the SE itself (no 190E Lua, no metatables): when a morale contribution comes
/// from an army that is not bound, unit_bits raises a request; hook.rs's lua_gettop detour then
/// runs this chunk on the Lua thread (take_bind_request, capped). It does nothing until CA's lib has
/// made `bm`. Attacker alliance from the setup context; pos = army order in the alliance (main army
/// first, as in the pending battle). Re-binds when the phase becomes Deployed. All in pcall.
pub const BIND_SRC: &str = r#"
-- Plain lookups only: in CA's battle environment the base library and `_G` sit behind the
-- environment's metatable, so rawget(_G, ...) reads the wrong table (11 Dec 8 PM slot).
local bm = bm
if not bm or not se_attr_bind then return end
local function bind_all()
	pcall(function()
		se_attr_unbind()
		local pa = bm:local_alliance()
		if type(pa) ~= "number" then return end -- never guess a side
		local patk = effect.get_context_value("CcoBattleRoot", "", "SetupContext.IsPlayerAttacker") and true or false
		local al = bm:alliances()
		for i = 1, 2 do
			local side = ((i == pa) == patk) and "attacker" or "defender"
			local armies = al:item(i):armies()
			for j = 1, 16 do
				local ok, a = pcall(function() return armies:item(j) end)
				if not ok or not a then break end
				se_attr_bind(a, side, j - 1)
				local keys = se_attr_unit_keys and se_attr_unit_keys(side, j - 1) or ""
				if keys ~= "" then
					local want = {}
					for k in string.gmatch(keys, "[^,]+") do want[k] = true end
					local us = a:units()
					for k = 1, us:count() do
						local u = us:item(k)
						local t = u and u:type()
						if t and want[t] then se_attr_bind_unit(u, side, j - 1, t) end
					end
				end
			end
		end
	end)
end
bind_all()
if not __se_attr_bind_set then
	__se_attr_bind_set = true
	pcall(function() bm:register_phase_change_callback("Deployed", bind_all) end)
end
"#;

static NEED_BIND: AtomicBool = AtomicBool::new(false);
/// No grants stored: nothing to bind, so no requests (and no Lua runs) at all.
static GRANTS_EMPTY: AtomicBool = AtomicBool::new(true);
static BIND_TRIES: AtomicUsize = AtomicUsize::new(0);
const BIND_TRY_CAP: usize = 64;

#[inline]
fn is_bound(army: usize) -> bool { (0..BIND_SLOTS).any(|i| BIND_ARMY[i].load(Ordering::Relaxed) == army) }

/// hook.rs: true once per raised request (capped per battle) -> run BIND_SRC in this state.
/// Hot path (every lua_gettop): one relaxed load when nothing is pending.
#[inline(always)]
pub fn bind_pending() -> bool { NEED_BIND.load(Ordering::Relaxed) }

/// Consume the request (only after hook.rs saw `bm` in this state's globals: the gettop detour
/// also fires on Lua threads whose globals are not CA's battle environment; 11 Dec slot).
#[inline(always)]
pub fn take_bind_request() -> bool {
    NEED_BIND.load(Ordering::Relaxed) && NEED_BIND.swap(false, Ordering::AcqRel) && BIND_TRIES.fetch_add(1, Ordering::Relaxed) < BIND_TRY_CAP
}

/// TEST RE: se_attr_classfind(unit_ud_1, class_1, unit_ud_2, class_2, ...) -> offsets where every
/// given unit holds its class enum (dword): "+off" in the unit (0..0x3a68) and "[+p]+off" one pointer
/// deep (pointers at unit+0..0x400, 0..0x400 into the target). Armed probe required. Read-only.
unsafe extern "C" fn se_attr_classfind(l: *mut LuaState) -> c_int {
    let Some(api) = lua::api() else { return 0 };
    let n = (api.gettop)(l);
    let mut us: Vec<(usize, u32)> = Vec::new();
    let mut i = 1;
    while i + 1 <= n {
        let u = if (api.type_)(l, i) == 7 { ud_engine((api.touserdata)(l, i) as usize) } else { 0 };
        let c = (api.tointeger)(l, i + 1) as u32;
        if u != 0 { us.push((u, c)); }
        i += 2;
    }
    let mut out = Vec::new();
    if PROBE_ARMED.load(Ordering::Relaxed) && us.len() >= 2 && us.iter().all(|&(u, _)| readable(u, 0x3a68)) {
        let rd = |a: usize| core::ptr::read_unaligned(a as *const u32);
        for o in (0..0x3a68usize).step_by(4) {
            if us.iter().all(|&(u, c)| rd(u + o) == c) { out.push(format!("+{o:#x}")); }
        }
        for po in (0..0x400usize).step_by(8) {
            let ps: Vec<usize> = us.iter().map(|&(u, _)| rq(u + po)).collect();
            if !ps.iter().all(|&p| p >= 0x10000 && p & 7 == 0 && readable(p, 0x400)) { continue; }
            for o in (0..0x400usize).step_by(4) {
                if us.iter().zip(&ps).all(|(&(_, c), &p)| rd(p + o) == c) { out.push(format!("[+{po:#x}]+{o:#x}")); }
            }
        }
    }
    out.truncate(80);
    lua::push_str(l, &format!("units={};{}", us.len(), out.join(",")));
    1
}

/// TEST RE: se_attr_classscan(ud_1, class_1, ud_2, class_2, ...) -> locations (up to two pointers
/// deep: unit -> [+a] -> [+b] -> +o, a/b/o in 0..0x400) whose value (dword "d" or byte "b") is equal
/// for units of one class and different between classes. Armed probe required. Read-only.
unsafe extern "C" fn se_attr_classscan(l: *mut LuaState) -> c_int {
    let Some(api) = lua::api() else { return 0 };
    let n = (api.gettop)(l);
    let mut us: Vec<(usize, u32)> = Vec::new();
    let mut i = 1;
    while i + 1 <= n {
        let u = if (api.type_)(l, i) == 7 { ud_engine((api.touserdata)(l, i) as usize) } else { 0 };
        if u != 0 { us.push((u, (api.tointeger)(l, i + 1) as u32)); }
        i += 2;
    }
    const W: usize = 0x400;
    let ok_ptr = |p: usize| p >= 0x10000 && p & 7 == 0 && p < 0x7fff_ffff_0000 && readable(p, W);
    // a location's values must split exactly like the classes
    let fits = |vals: &[u32]| {
        for x in 0..us.len() { for y in x + 1..us.len() {
            if (us[x].1 == us[y].1) != (vals[x] == vals[y]) { return false; }
        } }
        true
    };
    let mut out: Vec<String> = Vec::new();
    let mut check = |bases: &[usize], tag: &str, out: &mut Vec<String>| {
        for o in (0..W).step_by(4) {
            let d: Vec<u32> = bases.iter().map(|&b| core::ptr::read_unaligned((b + o) as *const u32)).collect();
            if fits(&d) { out.push(format!("{tag}+{o:#x}d={}", d.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("/"))); }
            for k in 0..4 {
                let bv: Vec<u32> = bases.iter().map(|&b| *((b + o + k) as *const u8) as u32).collect();
                if fits(&bv) && !fits(&d) { out.push(format!("{tag}+{:#x}b={}", o + k, bv.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("/"))); }
            }
        }
    };
    if PROBE_ARMED.load(Ordering::Relaxed) && us.len() >= 3 && us.iter().all(|&(u, _)| readable(u, 0x3a68)) {
        // direct fields over the whole unit
        for o in (0..0x3a68usize - 4).step_by(4) {
            let d: Vec<u32> = us.iter().map(|&(u, _)| core::ptr::read_unaligned((u + o) as *const u32)).collect();
            if fits(&d) { out.push(format!("+{o:#x}d")); }
        }
        for a in (0..W).step_by(8) {
            let p1: Vec<usize> = us.iter().map(|&(u, _)| rq(u + a)).collect();
            if !p1.iter().all(|&p| ok_ptr(p)) { continue; }
            check(&p1, &format!("[+{a:#x}]"), &mut out);
            for b in (0..W).step_by(8) {
                let p2: Vec<usize> = p1.iter().map(|&p| rq(p + b)).collect();
                if !p2.iter().all(|&p| ok_ptr(p)) { continue; }
                check(&p2, &format!("[[+{a:#x}]+{b:#x}]"), &mut out);
                if out.len() > 120 { break; }
            }
            if out.len() > 120 { break; }
        }
    }
    out.truncate(120);
    lua::push_str(l, &format!("units={};{}", us.len(), out.join(",")));
    1
}

/// Battle-side read-only natives (registered into battle globals too, see hook.rs).
pub unsafe fn register_battle(l: *mut LuaState) {
    lua::set_global_fn(l, "se_attr_ud", se_attr_ud);
    lua::set_global_fn(l, "se_attr_peek", se_attr_peek);
    lua::set_global_fn(l, "se_attr_find", se_attr_find);
    lua::set_global_fn(l, "se_attr_armies", se_attr_armies);
    lua::set_global_fn(l, "se_attr_bind_ptr", se_attr_bind_ptr);
    lua::set_global_fn(l, "se_attr_bind", se_attr_bind);
    lua::set_global_fn(l, "se_attr_unbind", se_attr_unbind);
    lua::set_global_fn(l, "se_attr_unit_keys", se_attr_unit_keys);
    lua::set_global_fn(l, "se_attr_bind_unit", se_attr_bind_unit);
    lua::set_global_fn(l, "se_attr_classfind", se_attr_classfind);
    lua::set_global_fn(l, "se_attr_classscan", se_attr_classscan);
    lua::set_global_fn(l, "se_attr_unit_bits", se_attr_unit_bits);
    lua::set_global_fn(l, "se_attr_info", se_attr_info);
    lua::set_global_fn(l, "se_attr_units", se_attr_units);
    lua::set_global_fn(l, "se_attr_ledger", se_attr_ledger);
    lua::set_global_fn(l, "se_attr_fatigue", se_attr_fatigue);
    lua::set_global_fn(l, "se_attr_probe", se_attr_probe);
    lua::set_global_fn(l, "se_attr_probe_arm", se_attr_probe_arm);
}

// ---- "unit:<key>" grants in battle: unit pointer -> bits (lock-free, read on hot paths) ----
const UNIT_SLOTS: usize = 64;
static UNIT_N: AtomicUsize = AtomicUsize::new(0);
static UNIT_PTR: [AtomicUsize; UNIT_SLOTS] = [const { AtomicUsize::new(0) }; UNIT_SLOTS];
static UNIT_BITS: [AtomicU64; UNIT_SLOTS] = [const { AtomicU64::new(0) }; UNIT_SLOTS];

/// Store (or OR into) a unit's bits; false when the table is full.
fn bind_unit(unit: usize, bits: u64) -> bool {
    let n = UNIT_N.load(Ordering::Acquire);
    if let Some(i) = (0..n).find(|&i| UNIT_PTR[i].load(Ordering::Relaxed) == unit) {
        UNIT_BITS[i].fetch_or(bits, Ordering::Relaxed);
        return true;
    }
    if n >= UNIT_SLOTS { return false; }
    UNIT_BITS[n].store(bits, Ordering::Relaxed);
    UNIT_PTR[n].store(unit, Ordering::Relaxed);
    UNIT_N.store(n + 1, Ordering::Release);
    true
}

/// Bits of a unit from "unit:<key>" grants (0 when none; one load when the table is empty).
#[inline]
fn unit_key_grant_bits(unit: usize) -> u64 {
    let n = UNIT_N.load(Ordering::Acquire);
    (0..n).find(|&i| UNIT_PTR[i].load(Ordering::Relaxed) == unit).map(|i| UNIT_BITS[i].load(Ordering::Relaxed)).unwrap_or(0)
}

fn unbind_units() {
    UNIT_N.store(0, Ordering::Release);
    for i in 0..UNIT_SLOTS { UNIT_PTR[i].store(0, Ordering::Relaxed); UNIT_BITS[i].store(0, Ordering::Relaxed); }
}

// ---- force grants in battle: army pointer -> granted bits (lock-free, read on hot paths) ----
const BIND_SLOTS: usize = 16;
static BIND_ARMY: [AtomicUsize; BIND_SLOTS] = [const { AtomicUsize::new(0) }; BIND_SLOTS];
static BIND_BITS: [AtomicU64; BIND_SLOTS] = [const { AtomicU64::new(0) }; BIND_SLOTS];
/// Per army: up to 4 (retinue id, bits) pairs from "retinue" / "retinue:<n>" grants, packed from
/// index 0 (bits 0 = unused pair). Only units whose retinue id matches get the bits. An id that
/// can't be read at bind time is not stored (those grants reach nobody).
const BIND_RET_N: usize = 4;
static BIND_RET_BITS: [[AtomicU64; BIND_RET_N]; BIND_SLOTS] = [const { [const { AtomicU64::new(0) }; BIND_RET_N] }; BIND_SLOTS];
static BIND_RET_ID: [[AtomicI64; BIND_RET_N]; BIND_SLOTS] = [const { [const { AtomicI64::new(i64::MIN) }; BIND_RET_N] }; BIND_SLOTS];

/// Unit class names in the engine's enum order (exe 0x140b502xx parser: inf_mel = 0 ... cav_shk = 5).
/// 0..8 read from the parser's returns (11 Dec 8:40 PM): inf_mel is its default 0, chariot 8.
const CLASS_NAMES: [&str; 9] = ["inf_mel", "inf_spr", "inf_pik", "inf_mis", "com", "cav_shk", "cav_mel", "cav_mis", "chariot"];
fn class_id(name: &str) -> Option<u32> { CLASS_NAMES.iter().position(|&c| c == name).map(|i| i as u32) }
/// A battle unit's class enum: dword at [[unit+0x60]+0x30]+0x20 (se_attr_classscan, 11 Dec 9:17 PM:
/// Cao Cao's 10 units read 4/5/6/0/3/4/1/1/0/0, the exact class of each). None when unreadable.
unsafe fn unit_class(unit: usize) -> Option<u32> {
    let ok = |p: usize| p >= 0x10000 && p & 7 == 0;
    if !ok(unit) || !readable(unit + 0x60, 8) { return None; }
    let p1 = rq(unit + 0x60);
    if !ok(p1) || !readable(p1 + 0x30, 8) { return None; }
    let p2 = rq(p1 + 0x30);
    if !ok(p2) || !readable(p2 + 0x20, 4) { return None; }
    let c = core::ptr::read_unaligned((p2 + 0x20) as *const u32);
    (c < CLASS_NAMES.len() as u32).then_some(c)
}
/// Per army: up to 4 (class, bits) pairs from class-filtered grants.
const BIND_CLS_N: usize = 4;
static BIND_CLS_ID: [[AtomicU64; BIND_CLS_N]; 16] = [const { [const { AtomicU64::new(u64::MAX) }; BIND_CLS_N] }; 16];
static BIND_CLS_BITS: [[AtomicU64; BIND_CLS_N]; 16] = [const { [const { AtomicU64::new(0) }; BIND_CLS_N] }; 16];

/// A battle unit's retinue id ([[unit+0x58]+0x574], -1 = none); None when unreadable.
unsafe fn unit_retinue_id(unit: usize) -> Option<i32> {
    if unit < 0x10000 || !readable(unit + 0x58, 8) { return None; }
    let rr = rq(unit + 0x58);
    if rr < 0x10000 || !readable(rr + 0x574, 4) { return None; }
    Some(core::ptr::read_unaligned((rr + 0x574) as *const i32))
}

/// The army's commanding general unit is [army+0x240] (6:48 PM probe: Cao Cao); his retinue id,
/// or None when there is no commander or he has no retinue (-1).
unsafe fn commander_retinue_id(army: usize) -> Option<i32> {
    if !readable(army + 0x240, 8) { return None; }
    let cmd = rq(army + 0x240);
    if cmd < 0x10000 || cmd & 7 != 0 { return None; }
    unit_retinue_id(cmd).filter(|&r| r != -1)
}

/// The retinue id of the army's n-th general: entry n of the retinue table ([army+0x238], count
/// [army+0x234], 0x18-byte entries, id at +8). None when unreadable, out of range or -1.
unsafe fn retinue_id_at(army: usize, n: usize) -> Option<i32> {
    if !readable(army + RET_COUNT, 4) || !readable(army + RET_TABLE, 8) { return None; }
    let tab = rq(army + RET_TABLE);
    let cnt = core::ptr::read_unaligned((army + RET_COUNT) as *const u32) as usize;
    if tab < 0x10000 || n >= cnt || cnt > 64 || !readable(tab + n * RET_ENTRY + 8, 4) { return None; }
    Some(core::ptr::read_unaligned((tab + n * RET_ENTRY + 8) as *const i32)).filter(|&r| r != -1)
}

/// The index of a retinue id in the army's retinue table (test readout).
unsafe fn retinue_index(army: usize, rid: i32) -> Option<usize> {
    (0..8).find(|&n| retinue_id_at(army, n) == Some(rid))
}

/// Pack (retinue id, bits) pairs for one army: ids that couldn't be read (None) are dropped, the
/// same id twice is merged, at most BIND_RET_N pairs are kept (in first-seen order).
fn pack_ret_pairs(src: &[(Option<i64>, u64)]) -> Vec<(i64, u64)> {
    let mut out: Vec<(i64, u64)> = Vec::new();
    for &(id, bits) in src {
        let Some(id) = id else { continue };
        if bits == 0 { continue; }
        match out.iter_mut().find(|x| x.0 == id) { Some(x) => x.1 |= bits, None => out.push((id, bits)) }
    }
    out.truncate(BIND_RET_N);
    out
}

/// Bits granted to this unit through its battle army: "all" grants, plus "retinue" /
/// "retinue:<n>" grants when the unit is in that general's own retinue (0 when the army is not
/// bound or has no grant).
#[inline]
unsafe fn army_grant_bits(army: usize, unit: usize) -> u64 {
    for i in 0..BIND_SLOTS {
        if BIND_ARMY[i].load(Ordering::Relaxed) == army {
            let mut b = BIND_BITS[i].load(Ordering::Relaxed);
            if BIND_RET_BITS[i][0].load(Ordering::Relaxed) != 0 {
                if let Some(r) = unit_retinue_id(unit).filter(|&r| r != -1) {
                    for k in 0..BIND_RET_N {
                        if BIND_RET_ID[i][k].load(Ordering::Relaxed) == r as i64 { b |= BIND_RET_BITS[i][k].load(Ordering::Relaxed); }
                    }
                }
            }
            if BIND_CLS_BITS[i][0].load(Ordering::Relaxed) != 0 {
                if let Some(c) = unit_class(unit) {
                    for k in 0..BIND_CLS_N {
                        if BIND_CLS_ID[i][k].load(Ordering::Relaxed) == c as u64 { b |= BIND_CLS_BITS[i][k].load(Ordering::Relaxed); }
                    }
                }
            }
            return b;
        }
    }
    0
}

/// Bind a battle army to (side, pos) of the campaign battle: its bits are every stored grant with
/// that side/pos, filter "all" for every unit, "retinue" for the commander's retinue,
/// "retinue:<n>" for the n-th general's retinue, a class name for that class. Returns all bits.
unsafe fn bind_army(army: usize, side: i32, pos: i32) -> u64 {
    let g = GRANTS.lock().unwrap_or_else(|p| p.into_inner());
    let mine = |f: &Filter| g.iter().filter(|e| e.side == side && e.pos == pos && e.filter == *f).fold(0u64, |m, e| m | (1u64 << e.bit));
    let bits = mine(&Filter::All);
    let ret_cmd = mine(&Filter::Retinue);
    let ret_at: Vec<(u8, u64)> = (0..=RETINUE_AT_MAX).map(|n| (n, mine(&Filter::RetinueAt(n)))).filter(|x| x.1 != 0).collect();
    let mut cls: Vec<(u32, u64)> = Vec::new();
    for e in g.iter().filter(|e| e.side == side && e.pos == pos) {
        if let Filter::Class(name) = &e.filter {
            if let Some(c) = class_id(name) {
                match cls.iter_mut().find(|x| x.0 == c) { Some(x) => x.1 |= 1u64 << e.bit, None => cls.push((c, 1u64 << e.bit)) }
            }
        }
    }
    cls.truncate(BIND_CLS_N);
    let cls_bits = cls.iter().fold(0u64, |m, x| m | x.1);
    drop(g);
    let mut src: Vec<(Option<i64>, u64)> = Vec::new();
    if ret_cmd != 0 { src.push((commander_retinue_id(army).map(|r| r as i64), ret_cmd)); }
    for &(n, bb) in &ret_at { src.push((retinue_id_at(army, n as usize).map(|r| r as i64), bb)); }
    let ret = pack_ret_pairs(&src);
    let ret_bits = ret.iter().fold(0u64, |m, x| m | x.1);
    let slot = (0..BIND_SLOTS).find(|&i| BIND_ARMY[i].load(Ordering::Relaxed) == army)
        .or_else(|| (0..BIND_SLOTS).find(|&i| BIND_ARMY[i].load(Ordering::Relaxed) == 0));
    if let Some(i) = slot {
        BIND_BITS[i].store(bits, Ordering::Relaxed);
        for k in 0..BIND_RET_N {
            let (id, bb) = ret.get(k).copied().unwrap_or((i64::MIN, 0));
            BIND_RET_ID[i][k].store(id, Ordering::Relaxed);
            BIND_RET_BITS[i][k].store(bb, Ordering::Relaxed);
        }
        for k in 0..BIND_CLS_N {
            let (c, b) = cls.get(k).map(|x| (x.0 as u64, x.1)).unwrap_or((u64::MAX, 0));
            BIND_CLS_ID[i][k].store(c, Ordering::Relaxed);
            BIND_CLS_BITS[i][k].store(b, Ordering::Relaxed);
        }
        // index 0 doubles as the "any class / retinue grant" flag read on the hot path: keep the pairs packed
        BIND_ARMY[i].store(army, Ordering::Release);
        if bits | ret_bits | cls_bits != 0 { bump(&GRANT_UNITS); }
    } else { bump(&GRANT_NO_LINK); }
    bits | ret_bits | cls_bits
}

fn unbind_all() {
    unbind_units();
    for i in 0..BIND_SLOTS {
        BIND_ARMY[i].store(0, Ordering::Relaxed); BIND_BITS[i].store(0, Ordering::Relaxed);
        for k in 0..BIND_RET_N { BIND_RET_BITS[i][k].store(0, Ordering::Relaxed); BIND_RET_ID[i][k].store(i64::MIN, Ordering::Relaxed); }
        for k in 0..BIND_CLS_N { BIND_CLS_ID[i][k].store(u64::MAX, Ordering::Relaxed); BIND_CLS_BITS[i][k].store(0, Ordering::Relaxed); }
    }
}

/// TEST ONLY until the automatic army -> side/pos mapping exists: se_attr_bind_ptr("0x<army>", side, pos)
/// -> bits as hex. Armed probe required; the army must be one the probe saw.
unsafe extern "C" fn se_attr_bind_ptr(l: *mut LuaState) -> c_int {
    let Some(api) = lua::api() else { return 0 };
    let army = parse_hex(&lua::to_str(l, 1)).unwrap_or(0);
    let side = (api.tointeger)(l, 2) as i32;
    let pos = (api.tointeger)(l, 3) as i32;
    let known = PROBE.lock().unwrap_or_else(|p| p.into_inner()).iter().any(|a| a.army == army);
    let s = if PROBE_ARMED.load(Ordering::Relaxed) && known { format!("{:#x}", bind_army(army, side, pos)) } else { "refused".into() };
    lua::push_str(l, &s);
    1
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
    // test ledger (armed only): rec[(idx++) & mask] = { entity rdi, details, gradient bits, esi }
    "cmp qword ptr [rip + {ftarm}], 0",
    "je 3f",
    "mov edx, 1",
    "lock xadd qword ptr [rip + {ftidx}], rdx",
    "and edx, {ftmask}",
    "shl rdx, 5",
    "lea rax, [rip + {ftring}]",
    "add rax, rdx",
    "mov qword ptr [rax], rdi",
    "mov rcx, qword ptr [rdi + 0x328]",
    "mov qword ptr [rax + 8], rcx",
    "mov ecx, dword ptr [rdi + 0x278]",
    "mov dword ptr [rax + 16], ecx",
    "mov dword ptr [rax + 20], esi",
    "3:",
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
    ftarm = sym SE_ATTR_FT_ARMED,
    ftidx = sym SE_ATTR_FT_IDX,
    ftring = sym SE_ATTR_FT_RING,
    ftmask = const FT_RING - 1,
);

// ---- Forest Born (11 Dec): exe+0x22da692 `test esi,esi; jle 0x22da6d9; mov rax,[rdi]` ----
const RVA_FOREST_SITE: usize = 0x22da692;
const FOREST_SITE: [u8; 7] = [0x85, 0xf6, 0x7e, 0x43, 0x48, 0x8b, 0x07];
const RVA_FOREST_BACK: usize = 0x22da699;
const RVA_FOREST_NOGAIN: usize = 0x22da6d9;
static SE_ATTR_FB_BACK: AtomicUsize = AtomicUsize::new(0);
static SE_ATTR_FB_NOGAIN: AtomicUsize = AtomicUsize::new(0);
static SE_ATTR_FB_ZEROED: AtomicU64 = AtomicU64::new(0);

/// Called from the stub (volatile registers saved there): 1 when the soldier entity's unit carries
/// Forest Born (own data bit or army grant).
extern "C" fn se_attr_fb_has(entity: usize) -> u32 {
    unsafe {
        if entity < 0x10000 || !readable(entity + 0x328, 8) { return 0; }
        let unit = rq(entity + 0x328);
        if unit < 0x10000 || unit & 7 != 0 || !readable(unit + 0x36f8, 0x30) { return 0; }
        if has(unit_bits(unit, unit + 0x36f8), ATTR_BITS[F_MOUNTAIN]) {
            SE_ATTR_FB_ZEROED.fetch_add(1, Ordering::Relaxed);
            1
        } else { 0 }
    }
}

extern "C" {
    fn se_attr_fb_entry();
}
core::arch::global_asm!(
    ".globl se_attr_fb_entry",
    "se_attr_fb_entry:",
    "cmp qword ptr [rip + {on}], 0",
    "je 1f",
    "test esi, esi",
    "jle 1f",
    "cmp dword ptr [rdi + 0x274], 0",
    "jne 1f",
    // rsp is 16-aligned here (function body: push rdi; sub rsp, 0x40). 7 pushes + 0xa8 = 0xe0.
    "push rax",
    "push rcx",
    "push rdx",
    "push r8",
    "push r9",
    "push r10",
    "push r11",
    "sub rsp, 0xa8",
    "movups xmmword ptr [rsp + 0x20], xmm0",
    "movups xmmword ptr [rsp + 0x30], xmm1",
    "movups xmmword ptr [rsp + 0x40], xmm2",
    "movups xmmword ptr [rsp + 0x50], xmm3",
    "movups xmmword ptr [rsp + 0x60], xmm4",
    "movups xmmword ptr [rsp + 0x70], xmm5",
    "mov rcx, rdi",
    "call {has}",
    "mov dword ptr [rsp + 0x80], eax",
    "movups xmm0, xmmword ptr [rsp + 0x20]",
    "movups xmm1, xmmword ptr [rsp + 0x30]",
    "movups xmm2, xmmword ptr [rsp + 0x40]",
    "movups xmm3, xmmword ptr [rsp + 0x50]",
    "movups xmm4, xmmword ptr [rsp + 0x60]",
    "movups xmm5, xmmword ptr [rsp + 0x70]",
    "cmp dword ptr [rsp + 0x80], 0",
    "lea rsp, [rsp + 0xa8]",
    "pop r11",
    "pop r10",
    "pop r9",
    "pop r8",
    "pop rdx",
    "pop rcx",
    "pop rax",
    "je 1f",
    "xor esi, esi",
    "1:",
    "test esi, esi",
    "jle 2f",
    "mov rax, qword ptr [rdi]",
    "jmp qword ptr [rip + {back}]",
    "2:",
    "jmp qword ptr [rip + {nogain}]",
    on = sym SE_ATTR_MB_ON,
    has = sym se_attr_fb_has,
    back = sym SE_ATTR_FB_BACK,
    nogain = sym SE_ATTR_FB_NOGAIN,
);

unsafe fn install_forest(b: usize) -> Result<(), String> {
    use crate::engineguard::{alloc_near, bytes_at, make_executable, write_code_for};
    let site = b + RVA_FOREST_SITE;
    match bytes_at::<7>(site) {
        Some(x) if x == FOREST_SITE => {}
        Some(x) if x[0] == 0xe9 => return Err(format!("exe+{RVA_FOREST_SITE:#x} is already a jmp: another native mod patched it")),
        Some(x) => return Err(format!("exe+{RVA_FOREST_SITE:#x} differs ({:02x?})", x)),
        None => return Err(format!("exe+{RVA_FOREST_SITE:#x} not readable")),
    }
    SE_ATTR_FB_BACK.store(b + RVA_FOREST_BACK, Ordering::SeqCst);
    SE_ATTR_FB_NOGAIN.store(b + RVA_FOREST_NOGAIN, Ordering::SeqCst);
    let page = alloc_near(site).ok_or("no free page within rel32 reach")?;
    let mut code = vec![0xff, 0x25, 0, 0, 0, 0]; // jmp [rip+0]
    code.extend_from_slice(&(se_attr_fb_entry as *const () as u64).to_le_bytes());
    core::ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len());
    make_executable(page, code.len());
    let rel = page as i64 - (site as i64 + 5);
    if rel < i32::MIN as i64 || rel > i32::MAX as i64 { return Err("stub out of rel32 reach".into()); }
    let mut patch = [0xe9u8, 0, 0, 0, 0, 0x90, 0x90];
    patch[1..5].copy_from_slice(&(rel as i32).to_le_bytes());
    write_code_for("attr_forest_born", KEYS[F_MOUNTAIN], site, &patch)
}

/// TEST: se_attr_unit_bits(unit_ud) -> "own=0x..;all=0x.." (the unit's data bits and data | grant
/// bits as the hooks see them) or "none". Read-only, no probe arming needed.
unsafe extern "C" fn se_attr_unit_bits(l: *mut LuaState) -> c_int {
    let Some(api) = lua::api() else { return 0 };
    let u = if (api.type_)(l, 1) == 7 { ud_engine((api.touserdata)(l, 1) as usize) } else { 0 };
    let s = if u >= 0x10000 && readable(u + 0x36f8, 0x30) {
        let rid = unit_retinue_id(u).unwrap_or(-2);
        let army = if readable(u + 0x80, 8) { rq(u + 0x80) } else { 0 };
        let ridx = if army >= 0x10000 && rid >= 0 { retinue_index(army, rid).map(|n| n as i64).unwrap_or(-1) } else { -1 };
        format!("own={:#x};all={:#x};rid={rid};ridx={ridx}", attrs(u + 0x36f8), unit_bits(u, u + 0x36f8))
    } else { "none".into() };
    lua::push_str(l, &s);
    1
}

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
            match unsafe { install_forest(b) } { Ok(()) => "installed".into(), Err(e) => format!("inert: {e}") }
        } else if f == F_EXPENDABLE {
            // SAFETY: site bytes verified first.
            match unsafe { install_expendable(b) } { Ok(()) => "installed".into(), Err(e) => format!("inert: {e}") }
        } else if f == F_OATH {
            // SAFETY: all five call sites and their target verified before any write.
            match unsafe { install_oath(b) } { Ok(()) => "installed (unbreakable test calls)".into(), Err(e) => format!("inert: {e}") }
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
/// installed. filter: "all" (default), "retinue" (the commander's own units), "retinue:<n>" (the n-th general's own units, 0-7), "unit:<unit key>" (only units of that
/// key) or a unit class key such as "cav_shk". Steady Ranks is never applied to an Expendable unit (bit 56).
unsafe extern "C" fn se_attr_force_grant(l: *mut LuaState) -> c_int {
    let Some(api) = lua::api() else { return 0 };
    let cqi = (api.tointeger)(l, 1) as u32;
    let key = lua::to_str(l, 2);
    let side = side_arg(l, 3);
    let pos = (api.tointeger)(l, 4) as i32;
    let filter = if (api.type_)(l, 5) == 4 { parse_filter(&lua::to_str(l, 5)) } else { Some(Filter::All) }; // 4 = LUA_TSTRING
    let ok = (|| {
        if !NAMES_ON.load(Ordering::Relaxed) { return false; }
        let Some(i) = bit_for_key(key.as_bytes()) else { return false };
        if !GRANTABLE[i] || !ON[i].load(Ordering::Relaxed) { return false; }
        let Some(filter) = filter else { return false };
        if side < 0 { return false; }
        if campaign_is_mp(l) { return false; }
        let mut g = GRANTS.lock().unwrap_or_else(|p| p.into_inner());
        let bit = ATTR_BITS[i];
        // the same grant twice (two generals in one army) is stored once
        if g.iter().any(|e| e.cqi == cqi && e.bit == bit && e.side == side && e.pos == pos && e.filter == filter) { return true; }
        if g.len() >= GRANT_CAP { return false; }
        g.push(Grant { cqi, bit, side, pos, filter });
        GRANTS_EMPTY.store(false, Ordering::Relaxed);
        true
    })();
    bump(if ok { &GRANTS_STORED } else { &GRANTS_REFUSED });
    (api.pushboolean)(l, ok as c_int);
    1
}

/// Set when the battle-side reads exist (all false until that RE is done and tested).
const LINK_READY: bool = true; // unit -> force: auto-bind PASS 11 Dec 8:20 PM (7879618)
const RETINUE_READY: bool = true; // 11 Dec: retinue grants resolved per army at bind
const CLASS_READY: bool = true; // 11 Dec: class at [[unit+0x60]+0x30]+0x20
const UNIT_READY: bool = true; // 13 Dec: "unit:<key>" matched on the battle unit's type() at bind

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
        Some(Filter::Retinue) | Some(Filter::RetinueAt(_)) => RETINUE_READY,
        Some(Filter::Class(_)) => CLASS_READY,
        Some(Filter::Unit(_)) => UNIT_READY,
        None => false,
    };
    (api.pushboolean)(l, ok as c_int);
    1
}

/// se_attr_force_clear() -> true
unsafe extern "C" fn se_attr_force_clear(l: *mut LuaState) -> c_int {
    let Some(api) = lua::api() else { return 0 };
    GRANTS.lock().unwrap_or_else(|p| p.into_inner()).clear();
    GRANTS_EMPTY.store(true, Ordering::Relaxed);
    BIND_TRIES.store(0, Ordering::Relaxed);
    NEED_BIND.store(false, Ordering::Relaxed);
    PROBE.lock().unwrap_or_else(|p| p.into_inner()).clear();
    PROBE_UNITS.lock().unwrap_or_else(|p| p.into_inner()).clear();
    for x in SE_ATTR_MB_RING.iter().chain(SE_ATTR_EXP_RING.iter()) { x.store(0, Ordering::Relaxed); }
    LEDGER.lock().unwrap_or_else(|p| p.into_inner()).clear();
    unbind_all();
    UNIT_SNAPS.lock().unwrap_or_else(|p| p.into_inner()).clear();
    SE_ATTR_FT_IDX.store(0, Ordering::Relaxed);
    (api.pushboolean)(l, 1);
    1
}

fn info() -> String {
    let c = |a: &AtomicU64| a.load(Ordering::Relaxed);
    let mut s = format!("names={};", NAMES_ON.load(Ordering::Relaxed) as u8);
    for f in 0..N_FEATURES { s.push_str(&format!("{}={};", ATTR_KEYS[f], ON[f].load(Ordering::Relaxed) as u8)); }
    s.push_str(&format!(
        "fb_zeroed={};exp_skips={};parsed={};remapped={};steady_ignored={};oath_set={};oath_cleared={};grants={};grants_stored={};grants_refused={};grant_units={};grant_no_link={};bound={};bind_tries={}",
        c(&SE_ATTR_FB_ZEROED), c(&SE_ATTR_EXP_SKIPS), c(&PARSED), c(&REMAPPED), c(&STEADY_IGNORED), c(&OATH_SET), c(&OATH_CLEARED),
        GRANTS.lock().map(|g| g.len()).unwrap_or(0), c(&GRANTS_STORED), c(&GRANTS_REFUSED), c(&GRANT_UNITS), c(&GRANT_NO_LINK), BOUND_ARMIES.load(Ordering::Relaxed), BIND_TRIES.load(Ordering::Relaxed),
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
    register_battle(l);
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
        // "retinue:<n>": the n-th general's own retinue (user 12 Dec); bad forms are refused
        assert!(parse_filter("retinue:0") == Some(Filter::RetinueAt(0)) && parse_filter("retinue:2") == Some(Filter::RetinueAt(2)));
        assert!(parse_filter("retinue:7") == Some(Filter::RetinueAt(7)));
        for bad in ["retinue:", "retinue:8", "retinue:01", "retinue:-1", "retinue:x", "retinue: 1", "retinue:100"] {
            assert!(parse_filter(bad).is_none(), "{bad}");
        }
        // steady, oathbound, forest, expendable: all four ship on
        assert_eq!(DEFAULT_ON, [true, true, true, true]);
        assert_eq!(MARK_BITS, [49, 50, 51]);
    }

    #[test]
    fn ret_pairs_pack() {
        // unreadable ids dropped, same id merged, zero bits skipped, at most BIND_RET_N kept
        let p = pack_ret_pairs(&[(Some(1), 1 << 58), (None, 1 << 57), (Some(3), 1 << 58), (Some(1), 1 << 57), (Some(5), 0)]);
        assert_eq!(p, vec![(1, (1 << 58) | (1 << 57)), (3, 1 << 58)]);
        let many: Vec<(Option<i64>, u64)> = (0..6).map(|i| (Some(i), 1u64 << 58)).collect();
        assert_eq!(pack_ret_pairs(&many).len(), BIND_RET_N);
        assert!(pack_ret_pairs(&[]).is_empty());
    }

    #[test]
    fn unit_key_filter() {
        // "unit:<key>" (user 13 Dec: Forest Born for 3 Shanyue units by unit key)
        assert!(parse_filter("unit:unit_metal_zu_lang_shanyue_bandits") == Some(Filter::Unit("unit_metal_zu_lang_shanyue_bandits".into())));
        let long = format!("unit:{}", "a".repeat(UNIT_KEY_MAX));
        assert!(parse_filter(&long).is_some());
        for bad in ["unit:".to_string(), format!("unit:{}", "a".repeat(UNIT_KEY_MAX + 1)), "unit:a b".into(), "unit:a,b".into(), "unit:a:b".into()] {
            assert!(parse_filter(&bad).is_none(), "{bad}");
        }
        let fb = ATTR_BITS[F_MOUNTAIN];
        let g = vec![
            Grant { cqi: 1, bit: fb, side: 0, pos: 0, filter: Filter::Unit("k1".into()) },
            Grant { cqi: 1, bit: fb, side: 0, pos: 0, filter: Filter::Unit("k2".into()) },
            Grant { cqi: 2, bit: fb, side: 0, pos: 0, filter: Filter::Unit("k1".into()) },
            Grant { cqi: 3, bit: fb, side: 1, pos: 0, filter: Filter::Unit("k3".into()) },
            Grant { cqi: 1, bit: ATTR_BITS[F_STEADY], side: 0, pos: 0, filter: Filter::All },
        ];
        assert_eq!(unit_keys_for(&g, 0, 0), vec!["k1".to_string(), "k2".to_string()]);
        assert_eq!(unit_keys_for(&g, 1, 0), vec!["k3".to_string()]);
        assert!(unit_keys_for(&g, 0, 1).is_empty());
        assert_eq!(unit_key_bits(&g, 0, 0, "k1"), 1u64 << fb);
        assert_eq!(unit_key_bits(&g, 0, 0, "k3"), 0);
        assert_eq!(unit_key_bits(&g, 1, 0, "k3"), 1u64 << fb);
        // the unit table: store, OR, look up, full, clear
        unbind_units();
        assert_eq!(unit_key_grant_bits(0x1000), 0);
        assert!(bind_unit(0x1000, 1 << 59) && bind_unit(0x1000, 1 << 57) && bind_unit(0x2000, 1 << 59));
        assert_eq!(unit_key_grant_bits(0x1000), (1 << 59) | (1 << 57));
        assert_eq!(unit_key_grant_bits(0x2000), 1 << 59);
        assert_eq!(unit_key_grant_bits(0x3000), 0);
        for i in 0..UNIT_SLOTS { bind_unit(0x10000 + i * 8, 1); }
        assert!(!bind_unit(0x900000, 1));
        unbind_units();
        assert_eq!(unit_key_grant_bits(0x1000), 0);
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
