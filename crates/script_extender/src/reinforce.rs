//! Reinforcement timing and entry point (190E "drag reinforcements", 10 Dec 2026; RE notes in
//! 190Expanded Batch1210\Reinforcements\SE_PLAN.md + PROBES_1210.md, slots O1-O4, exe 1.7.2.0).
//!
//! Campaign side: FUN_141854180 builds the 0x2a8-byte battle-setup record of one reinforcing army
//! (rcx = army list entry, [entry]+0x08 = military force cqi; returns the record). Record +0x208 =
//! reinforcement delay in seconds (only the ambush path writes a non-zero value: campaign variable
//! 0x33). A post-hook scales that delay with the faction's two effects when the campaign script has
//! told us the force's modifiers (se_reinf_set_force_mods).
//!
//! Battle side: FUN_142306CE0(owner) runs per reinforcement retinue. owner+0x80 -> entry E (shared
//! by the retinues of one army); E+0x18/+0x1C = entry x,z (where the units come in; the CCO
//! Position reads it); owner+0x58 = delay (float seconds since battle start: the real gate, O4).
//! The battle UI script plans a move (se_reinf_plan); the hook applies it before the original runs,
//! so the units come in at the new spot. The engine's countdown text does NOT follow +0x58: the UI
//! script shows its own.
//!
//! Passive unless a script calls the natives (SP only: the 190E scripts never call them in MP).
//! script_extender.cfg `battle_reinforcement_drag` (default 1; 0 = no hooks).

use crate::addrs::Table;
use crate::lua::{self, LuaState};
use crate::log;
use core::ffi::{c_int, c_void};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use retour::RawDetour;
use std::sync::{Mutex, OnceLock};

type P = *mut c_void;
type U = u64;
type Build = unsafe extern "C" fn(P, P, f32, U, U, U, U, U, U, U, U, U, U, U, U, U) -> P;
type Update = unsafe extern "C" fn(P, U, U, U) -> U;
type Queue = unsafe extern "C" fn(P, U, U, U) -> U;

const KEY: &str = "battle_reinforcement_drag";
const RVA_BUILD: usize = 0x1854180;
const RVA_UPDATE: usize = 0x2306ce0;
// FUN_1423265F0(queue): per reinforcement queue, each tick. It picks ONE retinue to update (the one
// part-way through spawning, else the biggest that fits the unit budget FUN_14201A4B0 = cap
// [[[[[a+0x108]+0x400]+0x150]+0x1b90]+0x40] - alliance count [a+0x13c] - queued units, a = [q+0x18]).
// Hooked read-only so se_reinf_queues() can show why a retinue waits (test 11:15 PM: Li Dian never chosen).
const RVA_QUEUE: usize = 0x23265f0;
const ANCHOR_QUEUE: [u8; 16] = [0x48, 0x89, 0x5c, 0x24, 0x10, 0x48, 0x89, 0x6c, 0x24, 0x18, 0x48, 0x89, 0x7c, 0x24, 0x20, 0x41];
const ANCHOR_BUILD: [u8; 16] = [0x48, 0x8b, 0xc4, 0x48, 0x89, 0x58, 0x10, 0x44, 0x89, 0x48, 0x20, 0x55, 0x56, 0x57, 0x41, 0x54];
const ANCHOR_UPDATE: [u8; 16] = [0x40, 0x55, 0x53, 0x41, 0x56, 0x48, 0x8d, 0xac, 0x24, 0x80, 0xf4, 0xff, 0xff, 0x48, 0x81, 0xec];

const REC_DELAY: usize = 0x208;
const REC_ANGLE: usize = 0x210;   // approach angle (radians): sets the edge the army enters from (O2)
const SPREAD_RAD: f32 = 0.35;     // ~20 degrees between armies that would share one entry
const OWNER_DELAY: usize = 0x58;
const OWNER_ENTRY: usize = 0x80;
const ENTRY_XZ: usize = 0x18;
const MATCH_DIST: f32 = 2.0;
const MAX_OWNERS: usize = 64;

static ORIG_BUILD: AtomicUsize = AtomicUsize::new(0);
static ORIG_UPDATE: AtomicUsize = AtomicUsize::new(0);
static ORIG_QUEUE: AtomicUsize = AtomicUsize::new(0);
static QUEUES: Mutex<Vec<usize>> = Mutex::new(Vec::new());
static DETOURS: OnceLock<Vec<RawDetour>> = OnceLock::new();
static INSTALLED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
struct Plan { ox: f32, oz: f32, nx: f32, nz: f32, delay: f32 }

struct State {
    mods: Vec<(u32, f32, f32)>,       // (force cqi, percent, flat seconds)
    plans: Vec<Plan>,
    owners: Vec<(usize, usize)>,       // (owner, entry) seen by the update hook this battle
    bound: Vec<usize>,                 // entries found from the battle UI's marker ids (deployment)
}
static STATE: Mutex<State> = Mutex::new(State { mods: Vec::new(), plans: Vec::new(), owners: Vec::new(), bound: Vec::new() });

fn state() -> std::sync::MutexGuard<'static, State> { STATE.lock().unwrap_or_else(|e| e.into_inner()) }

extern "system" {
    fn IsBadReadPtr(p: *const c_void, n: usize) -> i32;
}
unsafe fn readable(p: usize, n: usize) -> bool { p >= 0x10000 && IsBadReadPtr(p as *const c_void, n) == 0 }
unsafe fn rq(p: usize) -> usize { if readable(p, 8) { core::ptr::read_unaligned(p as *const usize) } else { 0 } }
unsafe fn rd(p: usize) -> u32 { if readable(p, 4) { core::ptr::read_unaligned(p as *const u32) } else { 0 } }
unsafe fn rf(p: usize) -> f32 { if readable(p, 4) { core::ptr::read_unaligned(p as *const f32) } else { f32::NAN } }
unsafe fn wf(p: usize, v: f32) { if readable(p, 4) { core::ptr::write_unaligned(p as *mut f32, v) } }

extern "system" { fn GetTickCount64() -> u64; }

/// One battle setup pass: (record, original angle) of the armies built so far. Two reinforcing
/// armies from the same direction get the same angle and the engine gives them ONE shared entry
/// (test 10 Dec 9:58 PM: both markers -> the same E), so they cannot be dragged apart. Later armies
/// with an angle already taken are turned SPREAD_RAD further each (+, -, +2x, ...).
static SPREAD: Mutex<(u64, Vec<(usize, f32)>)> = Mutex::new((0, Vec::new()));

#[allow(dead_code)]
unsafe fn spread_angle(r: usize) {
    if !readable(r + REC_ANGLE, 4) { return; }
    let a = rf(r + REC_ANGLE);
    if !a.is_finite() { return; }
    let now = GetTickCount64();
    let mut g = SPREAD.lock().unwrap_or_else(|e| e.into_inner());
    if now.saturating_sub(g.0) > 3000 { g.1.clear(); } // a new setup pass
    g.0 = now;
    if g.1.iter().any(|&(rec, _)| rec == r) { return; }
    let same = g.1.iter().filter(|&&(_, o)| {
        let d = (o - a).rem_euclid(core::f32::consts::TAU);
        d < 0.05 || d > core::f32::consts::TAU - 0.05
    }).count();
    g.1.push((r, a));
    if same == 0 { return; }
    let k = ((same + 1) / 2) as f32;
    let n = if same % 2 == 1 { a + k * SPREAD_RAD } else { a - k * SPREAD_RAD };
    wf(r + REC_ANGLE, n);
    log!("reinforce: army record 0x{r:x} shares angle {a:.3} with {same} other(s) -> {n:.3}");
}

fn near(ax: f32, az: f32, bx: f32, bz: f32) -> bool { (ax - bx).abs() <= MATCH_DIST && (az - bz).abs() <= MATCH_DIST }

// ------------------------------------------------------------------------------------------------
// detours
// ------------------------------------------------------------------------------------------------

unsafe extern "C" fn build_detour(ctx: P, rec: P, a3: f32, a4: U, a5: U, a6: U, a7: U, a8: U, a9: U, a10: U, a11: U, a12: U, a13: U, a14: U, a15: U, a16: U) -> P {
    let orig: Build = core::mem::transmute(ORIG_BUILD.load(Ordering::Relaxed));
    let out = orig(ctx, rec, a3, a4, a5, a6, a7, a8, a9, a10, a11, a12, a13, a14, a15, a16);
    let _g = crate::crash::enter_quiet("reinforce_build");
    let r = out as usize;
    // angle spread removed (test 10:40 PM): it turned the second retinue of an army at START, so the plan lost it (Li Qian never arrived)
    let cqi = rd(rq(ctx as usize) + 0x08);
    let Some((_, pct, flat)) = state().mods.iter().find(|m| m.0 == cqi).copied() else { return out };
    let d = rf(r + REC_DELAY);
    if !(d > 0.0) { return out; } // not an ambush: the battle UI adds the drag time instead
    let n = (d * (1.0 + pct / 100.0) + flat).max(0.0);
    wf(r + REC_DELAY, n);
    log!("reinforce: force cqi {cqi} ambush delay {d} -> {n} (pct {pct}, flat {flat})");
    out
}

unsafe extern "C" fn update_detour(owner: P, a2: U, a3: U, a4: U) -> U {
    let orig: Update = core::mem::transmute(ORIG_UPDATE.load(Ordering::Relaxed));
    let o = owner as usize;
    if o != 0 {
        let _g = crate::crash::enter_quiet("reinforce_update");
        let e = rq(o + OWNER_ENTRY);
        if e != 0 && readable(e + ENTRY_XZ, 8) {
            let mut st = state();
            if !st.owners.iter().any(|&(w, _)| w == o) && st.owners.len() < MAX_OWNERS { st.owners.push((o, e)); }
            if !st.plans.is_empty() {
                let (x, z) = (rf(e + ENTRY_XZ), rf(e + ENTRY_XZ + 4));
                if let Some(p) = st.plans.iter().find(|p| near(x, z, p.ox, p.oz) || near(x, z, p.nx, p.nz)).copied() {
                    if !near(x, z, p.nx, p.nz) {
                        wf(e + ENTRY_XZ, p.nx);
                        wf(e + ENTRY_XZ + 4, p.nz);
                    }
                    if p.delay >= 0.0 && rf(o + OWNER_DELAY) != p.delay { wf(o + OWNER_DELAY, p.delay); }
                }
            }
        }
    }
    orig(owner, a2, a3, a4)
}

unsafe extern "C" fn queue_detour(q: P, a2: U, a3: U, a4: U) -> U {
    let orig: Queue = core::mem::transmute(ORIG_QUEUE.load(Ordering::Relaxed));
    let qa = q as usize;
    if qa != 0 {
        if let Ok(mut v) = QUEUES.try_lock() { if !v.contains(&qa) && v.len() < 32 { v.push(qa); } }
    }
    orig(q, a2, a3, a4)
}

/// se_reinf_queues() -> one line per queue: "q=<ptr> a=<alliance> cap=<n> count=<n> | owner:total/spawned/queued/delay/flag88 ..."
unsafe extern "C" fn se_reinf_queues(l: *mut LuaState) -> c_int {
    let qs = QUEUES.lock().map(|v| v.clone()).unwrap_or_default();
    let mut s = String::new();
    for q in qs {
        if !readable(q, 0x38) { continue; }
        let a = rq(q + 0x18);
        let (cap, cnt) = if a != 0 {
            let g = rq(rq(rq(rq(a + 0x108) + 0x400) + 0x150) + 0x1b90);
            (rd(g + 0x40) as i64, rd(a + 0x13c) as i64)
        } else { (-1, -1) };
        let n = rd(q + 0x2c) as usize;
        let arr = rq(q + 0x30);
        s.push_str(&format!("q={q:#x} a={a:#x} cap={cap} count={cnt} n={n} |"));
        for i in 0..n.min(16) {
            let o = arr + i * 0x90;
            if !readable(o, 0x90) { break; }
            s.push_str(&format!(" {o:#x}:{}/{}/{}/{:.1}/{}/E{:#x}", rd(o + 0x1c), rd(o + 0x3c), rd(o + 0x4c), rf(o + OWNER_DELAY), rd(o + 0x88) as i32, rq(o + OWNER_ENTRY)));
        }
        s.push('\n');
    }
    lua::push_str(l, &s);
    1
}

// ------------------------------------------------------------------------------------------------
// natives
// ------------------------------------------------------------------------------------------------

unsafe fn arg_f(l: *mut LuaState, i: c_int) -> f32 {
    let Some(api) = lua::api() else { return 0.0 };
    if (api.gettop)(l) >= i { (api.tonumber)(l, i) } else { 0.0 }
}

/// se_reinf_set_force_mods(cqi, pct, flat): campaign script, at PendingBattle, per force.
unsafe extern "C" fn se_reinf_set_force_mods(l: *mut LuaState) -> c_int {
    let cqi = arg_f(l, 1) as u32;
    let (pct, flat) = (arg_f(l, 2), arg_f(l, 3));
    let mut st = state();
    st.mods.retain(|m| m.0 != cqi);
    if st.mods.len() < 256 { st.mods.push((cqi, pct, flat)); }
    0
}

/// se_reinf_clear_mods(): campaign script, at BattleCompleted.
unsafe extern "C" fn se_reinf_clear_mods(_l: *mut LuaState) -> c_int {
    state().mods.clear();
    0
}

/// se_reinf_plan(orig_x, orig_z, new_x, new_z, delay_secs): battle UI. The entry that is (or was)
/// at orig_x,orig_z comes in at new_x,new_z after delay_secs (seconds since battle start; < 0 =
/// leave the engine's delay). A second call for the same entry replaces the plan.
unsafe extern "C" fn se_reinf_plan(l: *mut LuaState) -> c_int {
    let p = Plan { ox: arg_f(l, 1), oz: arg_f(l, 2), nx: arg_f(l, 3), nz: arg_f(l, 4), delay: arg_f(l, 5) };
    let mut st = state();
    st.plans.retain(|q| !(near(q.ox, q.oz, p.ox, p.oz)));
    st.plans.push(p);
    // apply now as well (deployment / paused): the hook keeps it applied
    let owners = st.owners.clone();
    drop(st);
    let mut hit = 0;
    for (o, e) in owners {
        if !readable(e + ENTRY_XZ, 8) || rq(o + OWNER_ENTRY) != e { continue; }
        let (x, z) = (rf(e + ENTRY_XZ), rf(e + ENTRY_XZ + 4));
        if near(x, z, p.ox, p.oz) || near(x, z, p.nx, p.nz) {
            wf(e + ENTRY_XZ, p.nx);
            wf(e + ENTRY_XZ + 4, p.nz);
            if p.delay >= 0.0 { wf(o + OWNER_DELAY, p.delay); }
            hit += 1;
        }
    }
    if let Some(api) = lua::api() { (api.pushinteger)(l, hit as isize); }
    1
}

/// se_reinf_reset(): battle UI at battle start: forget plans and owners of the last battle.
unsafe extern "C" fn se_reinf_reset(_l: *mut LuaState) -> c_int {
    let mut st = state();
    st.plans.clear();
    st.owners.clear();
    if let Ok(mut v) = QUEUES.lock() { v.clear(); }
    st.bound.clear();
    0
}

fn at(e: usize, x: f32, z: f32) -> bool {
    unsafe {
        if !readable(e + ENTRY_XZ, 8) { return false; }
        let (ex, ez) = (rf(e + ENTRY_XZ), rf(e + ENTRY_XZ + 4));
        (ex - x).abs() < 0.05 && (ez - z).abs() < 0.05
    }
}

/// Find the entry behind a marker: the engine names it "...reinforcement_army_<hex ptr>". Known
/// chains first (the marker reader 0x1430B5400 does [[[cco+8]+0x30]+0x80]), then a bounded search.
/// Every candidate must hold exactly the CCO position (x,z) at +0x18. Reads are guarded.
unsafe fn find_entry(p: usize, x: f32, z: f32) -> Option<(usize, String)> {
    for (name, e) in [
        ("[[p+30]+80]", rq(rq(p + 0x30) + OWNER_ENTRY)),
        ("[[[p+8]+30]+80]", rq(rq(rq(p + 0x08) + 0x30) + OWNER_ENTRY)),
        ("[p+80]", rq(p + OWNER_ENTRY)),
    ] {
        if e != 0 && at(e, x, z) { return Some((e, name.to_string())); }
    }
    for o1 in (0..=0x100usize).step_by(8) {
        let a = rq(p + o1);
        if a == 0 { continue; }
        if at(a, x, z) { return Some((a, format!("[p+{o1:x}]"))); }
        for o2 in (0..=0x100usize).step_by(8) {
            let e = rq(a + o2);
            if e != 0 && at(e, x, z) { return Some((e, format!("[[p+{o1:x}]+{o2:x}]"))); }
        }
    }
    None
}

/// se_reinf_bind(marker_id, x, z) -> 1 if the entry at x,z was found from the marker id, else 0.
unsafe extern "C" fn se_reinf_bind(l: *mut LuaState) -> c_int {
    let Some(api) = lua::api() else { return 0 };
    let id = lua::to_str(l, 1);
    let (x, z) = (arg_f(l, 2), arg_f(l, 3));
    let hex = id.rsplit('_').next().unwrap_or("");
    let p = usize::from_str_radix(hex, 16).unwrap_or(0);
    let mut ok = 0;
    if p >= 0x10000 {
        let _g = crate::crash::enter_quiet("reinforce_bind");
        match find_entry(p, x, z) {
            Some((e, how)) => {
                let mut st = state();
                if !st.bound.contains(&e) && st.bound.len() < MAX_OWNERS { st.bound.push(e); }
                log!("reinforce: marker {id} -> entry 0x{e:x} via {how}");
                ok = 1;
            }
            None => log!("reinforce: marker {id}: no entry at {x},{z}"),
        }
    }
    (api.pushinteger)(l, ok);
    1
}

/// se_reinf_move(x, z, new_x, new_z) -> entries moved: every known entry now at x,z moves to new_x,new_z
/// (the engine marker and the spawn point follow). Used while the player drags the marker.
unsafe extern "C" fn se_reinf_move(l: *mut LuaState) -> c_int {
    let (x, z, nx, nz) = (arg_f(l, 1), arg_f(l, 2), arg_f(l, 3), arg_f(l, 4));
    let mut es: Vec<usize> = { let st = state(); st.bound.iter().copied().chain(st.owners.iter().map(|&(_, e)| e)).collect() };
    es.sort_unstable(); es.dedup();
    let mut hit = 0;
    for e in es {
        if !readable(e + ENTRY_XZ, 8) { continue; }
        if near(rf(e + ENTRY_XZ), rf(e + ENTRY_XZ + 4), x, z) {
            wf(e + ENTRY_XZ, nx);
            wf(e + ENTRY_XZ + 4, nz);
            hit += 1;
        }
    }
    if let Some(api) = lua::api() { (api.pushinteger)(l, hit as isize); }
    1
}

/// se_reinf_entries() -> "x,z,delay;..." one per retinue the hook has seen this battle.
unsafe extern "C" fn se_reinf_entries(l: *mut LuaState) -> c_int {
    let owners = state().owners.clone();
    let mut s = String::new();
    for (o, e) in owners {
        if rq(o + OWNER_ENTRY) != e { continue; }
        s.push_str(&format!("{:.2},{:.2},{:.2};", rf(e + ENTRY_XZ), rf(e + ENTRY_XZ + 4), rf(o + OWNER_DELAY)));
    }
    lua::push_str(l, &s);
    1
}

pub unsafe fn register(l: *mut LuaState) {
    if !INSTALLED.load(Ordering::SeqCst) { return; } // not installed: no natives, the scripts fall back
    lua::set_global_fn(l, "se_reinf_set_force_mods", se_reinf_set_force_mods);
    lua::set_global_fn(l, "se_reinf_clear_mods", se_reinf_clear_mods);
    lua::set_global_fn(l, "se_reinf_plan", se_reinf_plan);
    lua::set_global_fn(l, "se_reinf_reset", se_reinf_reset);
    lua::set_global_fn(l, "se_reinf_entries", se_reinf_entries);
    lua::set_global_fn(l, "se_reinf_bind", se_reinf_bind);
    lua::set_global_fn(l, "se_reinf_move", se_reinf_move);
    lua::set_global_fn(l, "se_reinf_queues", se_reinf_queues);
}

// ------------------------------------------------------------------------------------------------
// install (all or nothing)
// ------------------------------------------------------------------------------------------------

unsafe fn bytes16(a: usize) -> Option<[u8; 16]> { if readable(a, 16) { Some(core::ptr::read_unaligned(a as *const [u8; 16])) } else { None } }

unsafe fn enable(name: &'static str, target: usize, d: &RawDetour) -> Result<(), String> {
    let before = bytes16(target).unwrap_or([0; 16]);
    crate::freeze::with_threads_frozen(target, 16, || d.enable())?.map_err(|e| e.to_string())?;
    crate::status::record_patch(name, KEY, target, before, bytes16(target).unwrap_or([0; 16]));
    crate::crash::hook_installed(name, KEY, target);
    Ok(())
}

unsafe fn install_inner(b: usize) -> Result<(), String> {
    let specs: [(&'static str, usize, [u8; 16], usize, &AtomicUsize); 3] = [
        ("reinforce_setup_build", RVA_BUILD, ANCHOR_BUILD, build_detour as *const () as usize, &ORIG_BUILD),
        ("reinforce_retinue_update", RVA_UPDATE, ANCHOR_UPDATE, update_detour as *const () as usize, &ORIG_UPDATE),
        ("reinforce_queue_tick", RVA_QUEUE, ANCHOR_QUEUE, queue_detour as *const () as usize, &ORIG_QUEUE),
    ];
    for (name, rva, anchor, _, _) in &specs {
        if bytes16(b + rva) != Some(*anchor) { return Err(format!("{name}: anchor mismatch at exe+{rva:#x} (other exe build or another mod hooks it)")); }
    }
    let mut made = Vec::new();
    for (name, rva, _, det, orig) in &specs {
        let d = RawDetour::new((b + rva) as *const (), *det as *const ()).map_err(|e| format!("{name}: {e}"))?;
        orig.store(d.trampoline() as *const () as usize, Ordering::SeqCst);
        made.push(d);
    }
    let ds = DETOURS.get_or_init(|| made);
    for (i, (name, rva, ..)) in specs.iter().enumerate() {
        if let Err(e) = enable(name, b + rva, &ds[i]) {
            for (j, d) in ds.iter().enumerate().take(i) { let _ = crate::freeze::with_threads_frozen(b + specs[j].1, 16, || d.disable()); }
            return Err(format!("enabling {name}: {e}; rolled back"));
        }
    }
    Ok(())
}

pub fn install(t: &Table) {
    if !crate::build::hook_enabled(KEY) {
        log!("reinforcements: off ({KEY}=0 in script_extender.cfg)");
        return;
    }
    // SAFETY: both prologues are anchor-verified (no RIP-relative bytes in the first 16) before
    // anything is written; enabling happens with the other threads frozen; failure rolls back.
    match unsafe { install_inner(t.base()) } {
        Ok(()) => { INSTALLED.store(true, Ordering::SeqCst); log!("reinforcements: installed (setup build exe+{RVA_BUILD:#x}, retinue update exe+{RVA_UPDATE:#x})") }
        Err(e) => log!("reinforcements: inert: {e}"),
    }
}
