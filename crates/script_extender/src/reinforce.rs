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
//! Side switching (12 Dec, user bug "reinforcements stuck on the border"): the engine places the arriving
//! units from E+0x18 along the vector E+0x20 (x,z), up to E+0x3C metres (exe 0x142306EEB..0x142306F02; the
//! spawn heading is atan2 of the same vector, exe 0x1430621B1). Probe 12 Dec 8:30 PM (engine values of two
//! entries): E+0x20 runs ALONG the edge ((0,-1) on the west side, (-1,0) on the north side); the zone record
//! E+0x30 (0x24 bytes, copied by exe 0x142337C60) holds a point 15 m outside and 80 m along, then at +0x44 the
//! same along-edge vector and at +0x4C the side's INWARD normal. Moving only E+0x18 to ANOTHER side left all
//! of them on the old side: the units came in 8 m and stood strung along the new edge (what the user saw).
//! place() turns E+0x20 and, with mode bit 2, the zone point and both zone vectors by the same quarter turn
//! that takes the old side's inward normal to the new side's; turned west values equal the engine's own
//! north values. Mode 3 is the one to use (mode 1 alone still left the units on the edge in the probe).
//! Same-side moves keep the engine's own vector (written back unchanged), as before.
//! Offsets are our own probe/RE notes (190E PROBES_1210.md + this file); nothing from private engine docs.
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
const ENTRY_LINE: usize = 0x20;   // (x,z) unit queue direction from E+0x18, along the edge (probe 12 Dec)
const ZONE_XZ: usize = 0x30;      // zone record: x,z ...
const ZONE_VECS: [usize; 2] = [0x44, 0x4C]; // two (x,z) slots in the zone record, turned only if unit length
const MATCH_DIST: f32 = 2.0;
const MAX_OWNERS: usize = 64;
/// se_reinf_sides(mode): 0 = old behaviour (position only), 1 = turn the line on a side switch (default
/// once a script asks), 3 = also move/turn the zone record (tested 12 Dec: what the 190E script asks for).
static SIDES_MODE: AtomicUsize = AtomicUsize::new(0);

static ORIG_BUILD: AtomicUsize = AtomicUsize::new(0);
static ORIG_UPDATE: AtomicUsize = AtomicUsize::new(0);
static ORIG_QUEUE: AtomicUsize = AtomicUsize::new(0);
static QUEUES: Mutex<Vec<usize>> = Mutex::new(Vec::new());
static DETOURS: OnceLock<Vec<RawDetour>> = OnceLock::new();
static INSTALLED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
struct Plan { ox: f32, oz: f32, nx: f32, nz: f32, delay: f32 }

/// The engine's own values of an entry, taken before our first write (so every move is computed from them
/// and a move back restores them exactly).
#[derive(Clone, Copy)]
struct Orig { e: usize, p: [f32; 2], line: [f32; 2], line_ok: bool, zone: [f32; 2], vecs: [[f32; 2]; 2], vec_ok: [bool; 2], zone_moved: bool }

struct State {
    origs: Vec<Orig>,
    mods: Vec<(u32, f32, f32)>,       // (force cqi, percent, flat seconds)
    plans: Vec<Plan>,
    owners: Vec<(usize, usize)>,       // (owner, entry) seen by the update hook this battle
    bound: Vec<usize>,                 // entries found from the battle UI's marker ids (deployment)
}
static STATE: Mutex<State> = Mutex::new(State { origs: Vec::new(), mods: Vec::new(), plans: Vec::new(), owners: Vec::new(), bound: Vec::new() });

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

// ------------------------------------------------------------------------------------------------
// side switching (pure math: unit-tested below)
// ------------------------------------------------------------------------------------------------

/// side of the map square a point sits on: 0 = -x, 1 = +x, 2 = -z, 3 = +z
fn side(x: f32, z: f32) -> u8 { if x.abs() >= z.abs() { if x < 0.0 { 0 } else { 1 } } else if z < 0.0 { 2 } else { 3 } }
/// inward normal of a side
fn inward(s: u8) -> [f32; 2] { match s { 0 => [1.0, 0.0], 1 => [-1.0, 0.0], 2 => [0.0, 1.0], _ => [0.0, -1.0] } }
/// the turn (cos, sin) that takes unit vector a onto unit vector b
fn turn_between(a: [f32; 2], b: [f32; 2]) -> (f32, f32) { (a[0] * b[0] + a[1] * b[1], a[0] * b[1] - a[1] * b[0]) }
fn turn(v: [f32; 2], (c, s): (f32, f32)) -> [f32; 2] { [c * v[0] - s * v[1], s * v[0] + c * v[1]] }
fn unit(v: [f32; 2]) -> bool { let l = (v[0] * v[0] + v[1] * v[1]).sqrt(); l.is_finite() && (l - 1.0).abs() < 0.05 }
/// the values an entry should get when moved from its original spot to (nx, nz)
fn moved_values(o: &Orig, nx: f32, nz: f32, mode: usize) -> (Option<[f32; 2]>, Option<([f32; 2], [Option<[f32; 2]>; 2])>) {
    let (s0, s1) = (side(o.p[0], o.p[1]), side(nx, nz));
    let t = turn_between(inward(s0), inward(s1));
    let line = if mode & 1 != 0 && o.line_ok { Some(turn(o.line, t)) } else { None };
    let zone = if mode & 2 != 0 && s0 != s1 {
        let d = turn([o.zone[0] - o.p[0], o.zone[1] - o.p[1]], t);
        Some(([nx + d[0], nz + d[1]], [0, 1].map(|k| if o.vec_ok[k] { Some(turn(o.vecs[k], t)) } else { None })))
    } else { None };
    (line, zone)
}

unsafe fn rf2(a: usize) -> [f32; 2] { [rf(a), rf(a + 4)] }
unsafe fn wf2(a: usize, v: [f32; 2]) { wf(a, v[0]); wf(a + 4, v[1]); }

/// Move entry e to (nx, nz). Takes the engine's values first time; with SIDES_MODE on, a move to another
/// side also turns the unit line (and, mode 3, the zone); a move back restores the engine's values.
unsafe fn place(e: usize, nx: f32, nz: f32) {
    if !readable(e, 0x60) { return; }
    let mode = SIDES_MODE.load(Ordering::Relaxed);
    let o = {
        let mut st = state();
        match st.origs.iter().find(|o| o.e == e) {
            Some(o) => *o,
            None => {
                let vecs = [rf2(e + ZONE_VECS[0]), rf2(e + ZONE_VECS[1])];
                let o = Orig { e, p: rf2(e + ENTRY_XZ), line: rf2(e + ENTRY_LINE), line_ok: unit(rf2(e + ENTRY_LINE)),
                    zone: rf2(e + ZONE_XZ), vecs, vec_ok: [unit(vecs[0]), unit(vecs[1])], zone_moved: false };
                let dump: Vec<String> = (0..24).map(|i| format!("{:.3}", rf(e + i * 4))).collect();
                log!("reinforce: entry 0x{e:x} engine values (floats +0..+0x5c): {}", dump.join(" "));
                if st.origs.len() < MAX_OWNERS { st.origs.push(o); }
                o
            }
        }
    };
    wf2(e + ENTRY_XZ, [nx, nz]);
    if mode == 0 { return; }
    let (line, zone) = moved_values(&o, nx, nz, mode);
    if let Some(l) = line { wf2(e + ENTRY_LINE, l); }
    match zone {
        Some((zp, vs)) => {
            wf2(e + ZONE_XZ, zp);
            for k in 0..2 { if let Some(v) = vs[k] { wf2(e + ZONE_VECS[k], v); } }
            let mut st = state();
            if let Some(m) = st.origs.iter_mut().find(|m| m.e == e) { m.zone_moved = true; }
        }
        None if o.zone_moved => {
            wf2(e + ZONE_XZ, o.zone);
            for k in 0..2 { if o.vec_ok[k] { wf2(e + ZONE_VECS[k], o.vecs[k]); } }
            let mut st = state();
            if let Some(m) = st.origs.iter_mut().find(|m| m.e == e) { m.zone_moved = false; }
        }
        None => {}
    }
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
            let (x, z) = (rf(e + ENTRY_XZ), rf(e + ENTRY_XZ + 4));
            let plan = {
                let mut st = state();
                if !st.owners.iter().any(|&(w, _)| w == o) && st.owners.len() < MAX_OWNERS { st.owners.push((o, e)); }
                st.plans.iter().find(|p| near(x, z, p.ox, p.oz) || near(x, z, p.nx, p.nz)).copied()
            };
            if let Some(p) = plan {
                if !near(x, z, p.nx, p.nz) { place(e, p.nx, p.nz); }
                if p.delay >= 0.0 && rf(o + OWNER_DELAY) != p.delay { wf(o + OWNER_DELAY, p.delay); }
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
            place(e, p.nx, p.nz);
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
    st.origs.clear();
    0
}

/// se_reinf_sides(mode) -> 1: set the side-switch mode (0 off, 1 turn the unit line, 3 also the zone).
/// Its presence tells the battle UI that a drop on another side is safe.
unsafe extern "C" fn se_reinf_sides(l: *mut LuaState) -> c_int {
    let m = arg_f(l, 1);
    let m = if m.is_finite() && m >= 0.0 { (m as usize) & 3 } else { 1 };
    SIDES_MODE.store(m, Ordering::Relaxed);
    if let Some(api) = lua::api() { (api.pushinteger)(l, 1); }
    1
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
            place(e, nx, nz);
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

/// Returns false (and registers nothing) when the hooks are not installed (cfg off or install failed).
pub unsafe fn register(l: *mut LuaState) -> bool {
    if !INSTALLED.load(Ordering::SeqCst) { return false; } // not installed: no natives, the scripts fall back
    lua::set_global_fn(l, "se_reinf_set_force_mods", se_reinf_set_force_mods);
    lua::set_global_fn(l, "se_reinf_clear_mods", se_reinf_clear_mods);
    lua::set_global_fn(l, "se_reinf_plan", se_reinf_plan);
    lua::set_global_fn(l, "se_reinf_reset", se_reinf_reset);
    lua::set_global_fn(l, "se_reinf_entries", se_reinf_entries);
    lua::set_global_fn(l, "se_reinf_bind", se_reinf_bind);
    lua::set_global_fn(l, "se_reinf_move", se_reinf_move);
    lua::set_global_fn(l, "se_reinf_queues", se_reinf_queues);
    lua::set_global_fn(l, "se_reinf_sides", se_reinf_sides);
    true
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

#[cfg(test)]
mod tests {
    use super::*;
    fn o(p: [f32; 2], line: [f32; 2], zone: [f32; 2]) -> Orig {
        Orig { e: 1, p, line, line_ok: unit(line), zone, vecs: [line, [0.0, 0.0]], vec_ok: [unit(line), false], zone_moved: false }
    }
    fn close(a: [f32; 2], b: [f32; 2]) -> bool { (a[0] - b[0]).abs() < 1e-4 && (a[1] - b[1]).abs() < 1e-4 }
    #[test]
    fn sides() {
        assert_eq!(side(-626.0, -185.0), 0); assert_eq!(side(626.0, 10.0), 1);
        assert_eq!(side(100.0, -700.0), 2); assert_eq!(side(-50.0, 700.0), 3);
    }
    #[test]
    fn same_side_keeps_line() {
        let w = o([-626.0, -185.0], [0.0, 1.0], [-640.0, -265.0]);
        let (l, z) = moved_values(&w, -626.0, 215.0, 3);
        assert!(close(l.unwrap(), [0.0, 1.0])); assert!(z.is_none());
    }
    #[test]
    fn west_dump_turns_into_the_engines_north_values() {
        // probe 12 Dec: west entry (-625.6,-185.3) line (0,-1), zone (-640.6,-265.3), +0x44 (0,-1), +0x4C (1,0);
        // the engine's own north entry (-185.3,625.6): line (-1,0), zone = entry + (-80,15), +0x44 (-1,0), +0x4C (0,-1)
        let w = Orig { e: 1, p: [-625.573, -185.334], line: [0.0, -1.0], line_ok: true, zone: [-640.573, -265.334],
            vecs: [[0.0, -1.0], [1.0, 0.0]], vec_ok: [true, true], zone_moved: false };
        let (l, z) = moved_values(&w, -185.334, 625.573, 3);
        assert!(close(l.unwrap(), [-1.0, 0.0]), "{l:?}");
        let (zp, vs) = z.unwrap();
        assert!((zp[0] - (-265.334)).abs() < 1e-3 && (zp[1] - 640.573).abs() < 1e-3, "{zp:?}");
        assert!(close(vs[0].unwrap(), [-1.0, 0.0]) && close(vs[1].unwrap(), [0.0, -1.0]), "{vs:?}");
        let (l1, z1) = moved_values(&w, -185.334, 625.573, 1);    // mode 1: line only, zone stays
        assert!(close(l1.unwrap(), [-1.0, 0.0])); assert!(z1.is_none());
    }
    #[test]
    fn every_side_pair_keeps_the_vector_along_the_edge() {
        for s0 in 0..4u8 { for s1 in 0..4u8 {
            let p0 = inward(s0).map(|v| -626.0 * v);            // a point on side s0
            let p1 = inward(s1).map(|v| -626.0 * v);
            let n0 = inward(s0);
            let along0 = [-n0[1], n0[0]];                         // a vector along side s0
            let w = o(p0, along0, p0);
            let (l, _) = moved_values(&w, p1[0], p1[1], 1);
            let (l, n1) = (l.unwrap(), inward(s1));
            assert!((l[0] * n1[0] + l[1] * n1[1]).abs() < 1e-4, "{s0}->{s1} not along: {l:?}");
            assert!(close(l, [-n1[1], n1[0]]), "{s0}->{s1} same handedness");
        } }
    }
    #[test]
    fn opposite_side_reverses() {
        let w = o([-626.0, 0.0], [0.0, 1.0], [-640.0, 0.0]);
        let (l, z) = moved_values(&w, 626.0, 0.0, 3);
        assert!(close(l.unwrap(), [0.0, -1.0]));
        assert!(close(z.unwrap().0, [640.0, 0.0]));
    }
    #[test]
    fn inward_normal_maps_to_inward_normal() {
        for s0 in 0..4u8 { for s1 in 0..4u8 {
            let t = turn_between(inward(s0), inward(s1));
            assert!(close(turn(inward(s0), t), inward(s1)), "{s0}->{s1}");
        } }
    }
    #[test]
    fn mode_0_and_bad_line() {
        let w = o([-626.0, -185.0], [0.0, 1.0], [-640.0, -265.0]);
        let (l, z) = moved_values(&w, 0.0, 626.0, 0); assert!(l.is_none() && z.is_none());
        let bad = o([-626.0, -185.0], [3.0, 0.0], [-640.0, -265.0]);
        let (l, _) = moved_values(&bad, 0.0, 626.0, 1); assert!(l.is_none());
        let (_, z) = moved_values(&w, 0.0, 626.0, 1); assert!(z.is_none(), "zone only with mode bit 2");
    }
}
