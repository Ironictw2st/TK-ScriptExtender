//! Fourth retinue for gated factions: 3 generals + 1 captain group, 28 units (cfg `captain_retinue`,
//! default 1; inert until Lua sets the gate). 190E: Yuan Shao's career replaces his reinforcement
//! range with this (every army of any faction where he is leader or prime minister).
//! Idea from Alex Zhao's "More Generals and Units per Army" (Workshop 3830173981); this is our own
//! re-implementation, none of his code. RE: 190Expanded Beta\Output\Batch1211\YuanShaoRetinue\RE_NOTES.md.
//!
//! The engine caps a force at 3 retinue groups (general-led and captain-led alike: the count is the
//! force's retinue container size, force+0x5e8 -> +0x24) and at 21 units (14 for forces whose
//! +0x938 flag is clear). For a force whose owning faction id is in the gate set the caps become
//! 4 groups / 28 units, and the character-add path refuses a 4th character-led group, so the extra
//! group can only be a captain group. Every other force keeps the vanilla caps.
//!
//! Sites (exe 1.7.2.0 RVAs; all bytes checked before anything is written; one mismatch = nothing):
//! - max_units          0x1462f80  detour (21 -> 28 when gated)
//! - A6 has_free_slot   0x14241d0  replaced (count < cap)
//! - A5 can_add         0x141d8c0  replaced (count < cap, units + n <= ucap)
//! - U1 can_add_unit    0x141d730  replaced (kind flag as vanilla, units < ucap)
//! - U2 has_free_unit   0x14349e0  replaced (units < ucap)
//! - A1 add_char_ret    0x140d660  entry detour (count < cap, character-led < 3) + imm 3 -> 4 at 0x140d688
//! - B1 UI drag/appoint 0x3122e88  mid-function stub (`cmp [rcx+0x24],3 ; jae`)
//! - U3 unit loop       0x14227e8  mid-function stub (14/21 choice + `cmp eax,ecx ; jae`)
//! - B2 UI add-slot     0x3149ede  mid-function stub (`cmp ebp,3 ; mov rbp,[rsp+38h] ; jge`): army panel's
//!   button_add_new_slot visibility (fn 0x143149e50, called from 0x1431226d0 / 0x143141b60 / 0x1431580f0)
//! create_force's group fill (0x1432f40) is untouched: scripted spawns stay at 3 groups.
//!
//! MP: changes the simulation; the key is in build::sync_tag. The gate is refused in MP by se_api.

use crate::addrs::Table;
use crate::log;
use crate::lua::{self, LuaState};
use core::ffi::{c_int, c_void};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use retour::RawDetour;
use std::sync::OnceLock;

pub const KEY: &str = "captain_retinue";

const RVA_MAX_UNITS: usize = 0x1462f80;
const RVA_HAS_FREE_SLOT: usize = 0x14241d0;
const RVA_CAN_ADD: usize = 0x141d8c0;
const RVA_CAN_ADD_UNIT: usize = 0x141d730;
const RVA_HAS_FREE_UNIT: usize = 0x14349e0;
const RVA_ADD_CHAR: usize = 0x140d660;
/// shared "add a character as a new retinue" core: called by A1 (UI appoint), the create fill and the
/// script/model command path (0x141933ad0 / 0x141933cc0); rcx = force, then its own can_add check
const RVA_ADD_CORE: usize = 0x140b610;
/// script/model "add existing character as retinue": (force, character, ...); its 5th arg = 0 means
/// "check can_add" (script add_existing_character_as_retinue: 0x14158fc30 -> 0x141a6ab70 -> 0x141a58e70 -> here)
const RVA_ADD_EXISTING: usize = 0x140b300;
const RVA_ADD_CHAR_IMM: usize = 0x140d688; // the 03 of `83 f8 03` at 0x140d686
const RVA_B1: usize = 0x3122e88;
const RVA_U3: usize = 0x14227e8;
/// vtable of the retinue holder embedded at force+0x780 (its vf48 = container count, +0x788 = force)
const RVA_HOLDER_VT: usize = 0x34601c8;
/// MILITARY_FORCE vtable (siege.rs FORCE_VT_RVA)
const RVA_FORCE_VT: usize = 0x3460298;
// CAI retinue planner (11 Dec): the AI's group cap is a shared `mov eax,3; ret` stub (0x1403ac8e0, folded; many
// unrelated callers, so never patched). Its three AI uses are hooked instead. Sites found by Alex Zhao's
// z_alex_army_limit (Workshop 3830173981); our own hooks, none of his code.
const RVA_CAI_SITE_A: usize = 0x1ce7076; // fn 0x141ce6700: `call ret3; cmp r14d,eax; jae` (planner object = arg5 [rbp+0xf0])
const RVA_CAI_SITE_B: usize = 0x1ce8040; // fn 0x141ce77a0: `call ret3; cmp r15d,eax; jae` (planner object = arg4 [rbp+0xf8])
const RVA_CAI_CAP: usize = 0x1e3df20;    // `cmp qword [rcx+0x1d0],0; jne ret3; xor eax,eax; ret` (5 callers in the planner)
const RVA_RET3: usize = 0x3ac8e0;
// Army-panel CTD fix (11 Dec): the UI context fn 0x14300ae00 follows a unit's leader link to a character and passes
// 0x141a53cd0(ch) (the character's army object) to 0x1417d88f0, which cannot take null. A general killed while his
// 4-group army is selected has no army object yet still a leader link -> null+0x80. The tail 0x14300af21..af57 is
// rewritten to check that object and take the function's own "no value" exit (0x14300aed4) when it is null.
const RVA_UI_ARMY_TAIL: usize = 0x300af21;
const UI_ARMY_TAIL_LEN: usize = 0x37;
// Add-slot button (12 Dec, G6 finding): 0x143149e50(panel, rsi) shows button_add_new_slot only while the force's group
// count ([[[rsi+0x1b0]]+0x5e8]+0x24, in ebp) is below a hard 3, so a gated player at 3 groups could not add the captain.
// B2 swaps the `cmp ebp,3 ; mov rbp,[rsp+0x38] ; jge 0x143149f15` (10 bytes) for a stub asking group_cap().
// UI route split (12 Dec, G7/G8 live caller logs). The captain-only rule must know which UI asked:
// - the Retinue Deployment captain recruit enters the core add 0x14140b610 from 0x141933c02 (return 0x141933c07);
//   it is a captain, so CORE/EXIST must not count it as a 4th general;
// - the Characters tab deploy validity 0x141a77090 asks can_add through the tail-call wrapper 0x14141d7b0 from
//   0x141a77183 (return 0x141a77188); refusing there greys out CONFIRM before any gold or deployment is charged.
const RVA_RET_UI_CAPTAIN_ADD: usize = 0x1933c07;
// swap general (units_panel button_replace -> CharacterReplacementContext): the incoming general is added while
// the outgoing one still counts, so the captain-only rule must let this caller through (live log 12 Dec).
const RVA_RET_SWAP_ADD: usize = 0x1a4338a;
// Swap list (reported 12 Dec on 1 general + 3 captains: "no characters available"): the replacement validity fn 0x141a4f3d0
// builds a retinue CHANGE SET on the stack (class vtable 0x143460220, ctor 0x1413f50c0, +8 = the real force), removes
// the outgoing retinue, then asks can_add(change set, incoming units) (call 0x14140e430 -> 0x14140e490, return
// 0x141a4f5e5) and replays it (0x141422ab0 -> 0x141422590, return 0x141a4f5ee). The change set's vf48 = force groups -
// removed + added, so a gated 4-group army reads 3 and vanilla can_add refused every candidate.
const RVA_CHANGESET_VT: usize = 0x3460220;
const RVA_CHANGESET_CTOR: usize = 0x13f50c0;
const RVA_SWAP_VALIDITY: usize = 0x1a4f3d0;
const RVA_SWAP_VALIDITY_END: usize = 0x1a4f6b8;
const RVA_SWAP_VALIDITY_CANADD: usize = 0x1a4f5e0; // call 0x14140e430 (return 0x141a4f5e5)
const RVA_RET_UI_DEPLOY_CAN_ADD: usize = 0x1a77188;
const RVA_ADDSLOT: usize = 0x3149ede;
const RVA_ADDSLOT_HIDE: usize = 0x3149f15;

const SIGS: [(&str, usize, [u8; 24]); 22] = [
    ("max_units", RVA_MAX_UNITS, hex24("4883ec284881c138090000e81008360084c0b90e000000ba")),
    ("has_free_slot", RVA_HAS_FREE_SLOT, hex24("4883ec28488b01ff504883f8030f92c04883c428c3cccccc")),
    ("can_add", RVA_CAN_ADD, hex24("4889742410574883ec20488b018bf2488bf9ff504883f803")),
    ("can_add_unit", RVA_CAN_ADD_UNIT, hex24("48895c2408574883ec20488bf9488bda488b49084881c138")),
    ("has_free_unit", RVA_HAS_FREE_UNIT, hex24("48895c2408574883ec20488bd9488b49084881c138090000")),
    ("add_char_retinue", RVA_ADD_CHAR, hex24("48896c2418565741564883ec504c8bf1498be94881c18007")),
    ("add_char_cmp", RVA_ADD_CHAR_IMM - 2, hex24("83f8030f8354010000498d8ea000000048895c2478e8a0b1")),
    ("ui_appoint_cmp", RVA_B1, hex24("837924030f8353010000488b80d80000004885c07405488b")),
    ("unit_loop_cap", RVA_U3, hex24("b90e000000ba150000000f45ca3bc10f83a10200008b45ab")),
    ("add_char_core", RVA_ADD_CORE, hex24("48895c240848896c24184889742420574881ec8000000048")),
    ("add_char_existing", RVA_ADD_EXISTING, hex24("48895c240848896c24184889742420574881ec8000000048")),
    ("cai_site_a", RVA_CAI_SITE_A, hex24("e865586cfe443bf00f833e0100004585e40f843501000041")),
    ("cai_site_b", RVA_CAI_SITE_B, hex24("e89b486cfe443bf80f83550100004585f60f844c01000041")),
    ("cai_cap", RVA_CAI_CAP, hex24("4883b9d0010000000f85b2e956fe33c0c3cccccccccccccc")),
    ("ui_army_tail", RVA_UI_ARMY_TAIL, hex24("488b4708488b4840e8329aa2fe488b88d00b00004885c974")),
    ("ui_add_slot", RVA_ADDSLOT, hex24("83fd03488b6c24387d2d80bf2501000000742484d2742048")),
    ("swap_add_call", RVA_RET_SWAP_ADD - 5, hex24("e8767f9cff488b74247884c07408498bcfe8554bddff488b")),
    ("changeset_ctor", RVA_CHANGESET_CTOR, hex24("488d0559b106024889510848890133c04889411048894118")),
    ("swap_validity", RVA_SWAP_VALIDITY, hex24("4889542410555356574154415541564157488d6c24e14881")),
    ("swap_validity_can_add_call", RVA_SWAP_VALIDITY_CANADD, hex24("e84bee9bff488d4d87e8c2349dff84c0750a8b46080fbae8")),
    ("ui_captain_add_call", RVA_RET_UI_CAPTAIN_ADD - 5, hex24("e8097aadff84c0750432dbeb64488b85d80000004885c074")),
    ("ui_deploy_can_add_call", RVA_RET_UI_DEPLOY_CAN_ADD - 5, hex24("e828669aff84c075040fbaeb060fb74567488d4dff664109")),
];

/// The new tail of 0x14300ae00 at `site` (= base + RVA_UI_ARMY_TAIL), 0x37 bytes. On entry rcx = the unit's leader
/// link (checked non-null, [link] non-null by the code before it).
pub(crate) fn build_ui_army_tail(site: usize, b: usize) -> Vec<u8> {
    let mut c: Vec<u8> = Vec::new();
    let rel32 = |at: usize, to: usize| ((to as i64 - (at as i64 + 5)) as i32).to_le_bytes();
    let rel8 = |at: usize, to: usize| { let d = to as i64 - (at as i64 + 2); assert!((-128..=127).contains(&d)); d as i8 as u8 };
    c.extend_from_slice(&[0x48, 0x8b, 0x09]);                                   // mov rcx,[rcx]   ch
    let at = site + c.len(); c.push(0xe8); c.extend_from_slice(&rel32(at, b + 0x1a53cd0)); // call army_of(ch)
    c.extend_from_slice(&[0x48, 0x85, 0xc0]);                                   // test rax,rax
    let at = site + c.len(); c.push(0x74); c.push(rel8(at, b + 0x300aed4));     // je no-value exit
    c.extend_from_slice(&[0x48, 0x8b, 0xc8]);                                   // mov rcx,rax
    let at = site + c.len(); c.push(0xe8); c.extend_from_slice(&rel32(at, b + 0x17d88f0)); // call 0x1417d88f0
    c.extend_from_slice(&[0x4c, 0x8b, 0xc5]);                                   // mov r8,rbp
    c.extend_from_slice(&[0x48, 0x8b, 0xd0]);                                   // mov rdx,rax
    let at = site + c.len(); c.push(0xeb); c.push(rel8(at, b + 0x300aecc));     // jmp 0x14300aecc
    c.resize(UI_ARMY_TAIL_LEN, 0xcc);
    c
}

const fn hex24(s: &str) -> [u8; 24] {
    let b = s.as_bytes();
    let mut out = [0u8; 24];
    let mut i = 0;
    while i < 24 {
        out[i] = (nib(b[2 * i]) << 4) | nib(b[2 * i + 1]);
        i += 1;
    }
    out
}
const fn nib(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        _ => panic!("bad hex"),
    }
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static INSTALLED: AtomicBool = AtomicBool::new(false);
static STATE: OnceLock<String> = OnceLock::new();

/// Gate: owning-faction ids (faction object +8) whose forces get 4 groups / 28 units.
const GATE_MAX: usize = 16;
static GATE: [AtomicU32; GATE_MAX] = [const { AtomicU32::new(0) }; GATE_MAX];
static GATE_N: AtomicUsize = AtomicUsize::new(0);

// counters: calls, and calls where the gate changed the vanilla answer
static C_CALLS: AtomicU64 = AtomicU64::new(0);
static C_WIDENED: AtomicU64 = AtomicU64::new(0);
static C_CHAR_REFUSED: AtomicU64 = AtomicU64::new(0);

static ORIG_MAX_UNITS: AtomicUsize = AtomicUsize::new(0);
static ORIG_HAS_FREE_SLOT: AtomicUsize = AtomicUsize::new(0);
static ORIG_CAN_ADD: AtomicUsize = AtomicUsize::new(0);
static ORIG_CAN_ADD_UNIT: AtomicUsize = AtomicUsize::new(0);
static ORIG_HAS_FREE_UNIT: AtomicUsize = AtomicUsize::new(0);
static ORIG_ADD_CHAR: AtomicUsize = AtomicUsize::new(0);
static ORIG_ADD_CORE: AtomicUsize = AtomicUsize::new(0);
static ORIG_ADD_EXISTING: AtomicUsize = AtomicUsize::new(0);
static DETOURS: OnceLock<Vec<(&'static str, usize, RawDetour)>> = OnceLock::new();

extern "system" {
    fn IsBadReadPtr(lp: *const c_void, ucb: usize) -> i32;
}
unsafe fn readable(p: usize, n: usize) -> bool { p >= 0x10000 && IsBadReadPtr(p as *const _, n) == 0 }
unsafe fn rq(p: usize) -> usize { if readable(p, 8) { core::ptr::read_unaligned(p as *const usize) } else { 0 } }
unsafe fn rd32(p: usize) -> u32 { if readable(p, 4) { core::ptr::read_unaligned(p as *const u32) } else { 0 } }
unsafe fn rd8(p: usize) -> u8 { if readable(p, 1) { core::ptr::read_unaligned(p as *const u8) } else { 0 } }
fn base() -> usize { BASE.load(Ordering::Relaxed) }

pub fn cfg_enabled() -> bool { crate::build::hook_enabled(KEY) }

// --------------------------------------------------------------------------------------------
// force model reads (field meanings: RE_NOTES.md §2-3)
// --------------------------------------------------------------------------------------------

/// Retinue group count = force+0x5e8 -> +0x24 (what the holder's vf48 returns).
unsafe fn group_count(force: usize) -> u32 { rd32(rq(force + 0x5e8) + 0x24) }

/// Owning faction id: [[force+0xd8]] + 8.
unsafe fn faction_id(force: usize) -> u32 {
    let h = rq(force + 0xd8);
    if h == 0 { return 0; }
    let f = rq(h);
    if f == 0 { 0 } else { rd32(f + 8) }
}

/// The engine's 21/14 flag: FUN_1417c37a0(force+0x938) = `test byte [rcx+8],0xfd ; sete al`.
unsafe fn unit_flag(force: usize) -> bool { rd8(force + 0x938 + 8) & 0xfd == 0 }

fn gated_id(id: u32) -> bool {
    if id == 0 { return false; }
    let n = GATE_N.load(Ordering::Acquire).min(GATE_MAX);
    (0..n).any(|i| GATE[i].load(Ordering::Relaxed) == id)
}
unsafe fn gated(force: usize) -> bool { force != 0 && GATE_N.load(Ordering::Relaxed) != 0 && gated_id(faction_id(force)) }
unsafe fn group_cap(force: usize) -> u32 { if gated(force) { 4 } else { 3 } }
/// Unit cap as the engine computes it, raised to 28 only while a gated force really has 4 groups:
/// a gated force with 3 or fewer groups answers exactly like vanilla (live t3: a 28 cap on a 2-group
/// army made the UI walk unit slots with no group and CTD on a general's death, CCO 0x14300af4d).
unsafe fn unit_cap(force: usize) -> u32 {
    if !unit_flag(force) { 14 } else if gated(force) && group_count(force) >= 4 { 28 } else { 21 }
}

/// Unit cap while a NEW group is being added (can_add): the 4th group of a gated force brings its units.
unsafe fn unit_cap_adding(force: usize, n: u32) -> u32 {
    if !unit_flag(force) { 14 } else if gated(force) && n >= 3 { 28 } else { unit_cap(force) }
}

/// Force behind a retinue holder, or 0 if the holder is not the force's own (+0x780) holder.
unsafe fn holder_force(holder: usize) -> usize {
    if holder == 0 || rq(holder) != base() + RVA_HOLDER_VT { return 0; }
    rq(holder + 8)
}

/// Units in the force, via the holder's own vf38 (as the engine checks do).
unsafe fn holder_units(holder: usize) -> u32 {
    let vt = rq(holder);
    let f = rq(vt + 0x38);
    if f == 0 { return u32::MAX; }
    let vf: unsafe extern "system" fn(usize) -> u32 = core::mem::transmute(f);
    vf(holder)
}

/// The force a character is in, as 0x141a53cd0 reads it ([[ch+0xf0]]+0xbe8 -> [..]); 0 when none.
/// A dead general's group keeps its link to him (it becomes a captain group), but he has no force.
unsafe fn commander_force(ch: usize) -> usize {
    let p = rq(ch + 0xf0);
    if p == 0 { return 0; }
    let q = rq(p);
    if q == 0 { return 0; }
    let f = rq(q + 0xbe8);
    if f == 0 { return 0; }
    rq(f)
}

/// Type-10 characters are skipped by the script's character_list (the binding passes 10):
/// [[[[ch+0xf0]]+0x68]+0x560]+0x38 (0x141a70740 = [[ch+0xf0]]+0x68).
unsafe fn char_type_is_10(ch: usize) -> bool {
    let p = rq(ch + 0xf0);
    let q = if p != 0 { rq(p) } else { 0 };
    let r = if q != 0 { rq(q + 0x68) } else { 0 };
    let t = if r != 0 { rq(r) } else { 0 };
    let rec = if t != 0 { rq(t + 0x560) } else { 0 };
    rec != 0 && rd32(rec + 0x38) == 10
}

/// Living generals in the force, as the script's military_force:character_list() builds them
/// (0x141433a60): loop 1 = force+0x740 (count +0x73c) ptr->character; loop 2 = the force's unit
/// entries at force+0x610 (count +0x60c), character = [[entry+0x68]] (a general's own unit). Type 10
/// skipped. A dead general has no unit, so his group (now a captain group) is not counted.
/// Live t4/t5: the retinue +0x70 link still returns the dead general; force+0x740 alone was empty.
unsafe fn character_groups(force: usize) -> u32 {
    let mut k = 0;
    let n1 = rd32(force + 0x73c).min(64) as usize;
    let a1 = rq(force + 0x740);
    if a1 != 0 {
        for i in 0..n1 {
            let ch = rq(rq(a1 + i * 8));
            if ch != 0 && !char_type_is_10(ch) { k += 1; }
        }
    }
    let n2 = rd32(force + 0x60c).min(64) as usize;
    let a2 = rq(force + 0x610);
    if a2 != 0 {
        for i in 0..n2 {
            let e = rq(rq(a2 + i * 8));
            if e == 0 { continue; }
            let l = rq(e + 0x68);
            let ch = if l != 0 { rq(l) } else { 0 };
            if ch != 0 && !char_type_is_10(ch) { k += 1; }
        }
    }
    k
}

/// Diagnostics for the probe: (raw links, commander has any force, commander force == this force).
unsafe fn character_groups_diag(force: usize) -> (u32, u32, u32) {
    let c = rq(force + 0x5e8);
    let n = rd32(c + 0x24).min(16) as usize;
    let arr = rq(c + 0x28);
    let (mut raw, mut any, mut eq) = (0, 0, 0);
    for i in 0..n {
        let ret = rq(rq(arr + i * 8));
        let link = rq(ret + 0x70);
        if link == 0 { continue; }
        let obj = rq(link);
        let f = rq(rq(obj) + 0x38);
        if f == 0 { continue; }
        let vf: unsafe extern "system" fn(usize) -> usize = core::mem::transmute(f);
        let ch = vf(obj);
        if ch == 0 { continue; }
        raw += 1;
        let cf = commander_force(ch);
        if cf != 0 { any += 1; }
        if cf == force { eq += 1; }
    }
    (raw, any, eq)
}

// --------------------------------------------------------------------------------------------
// detours
// --------------------------------------------------------------------------------------------


// ----- caller log (diagnostic, 11 Dec: which engine code asks the raised checks during an AI turn) -----
extern "system" {
    fn RtlCaptureStackBackTrace(skip: u32, count: u32, frames: *mut *mut c_void, hash: *mut u32) -> u16;
}
static CALLER_LOG: std::sync::Mutex<Option<std::collections::HashMap<String, (u32, u32)>>> = std::sync::Mutex::new(None);
static CALLER_ON: AtomicBool = AtomicBool::new(false);

/// Record "site < 3 exe return addresses" with (calls, true results), gated forces with >= 2 groups only.
fn note_caller(site: &str, force: usize, ok: bool) {
    if !CALLER_ON.load(Ordering::Relaxed) || force == 0 { return; }
    unsafe { if !gated(force) || group_count(force) < 2 { return; } }
    let (base, size) = crate::process::main_module();
    let mut frames = [core::ptr::null_mut::<c_void>(); 24];
    let n = unsafe { RtlCaptureStackBackTrace(1, frames.len() as u32, frames.as_mut_ptr(), core::ptr::null_mut()) } as usize;
    let mut key = format!("{site} g{}", unsafe { group_count(force) });
    let mut kept = 0;
    for f in &frames[..n] {
        let a = *f as usize;
        if a < base || a >= base + size { continue; }
        key.push_str(&format!(" < {:x}", a - base + 0x1_4000_0000));
        kept += 1;
        if kept == 4 { break; }
    }
    if let Ok(mut g) = CALLER_LOG.lock() {
        let m = g.get_or_insert_with(Default::default);
        if m.len() < 400 || m.contains_key(&key) {
            let e = m.entry(key).or_insert((0, 0));
            e.0 += 1;
            if ok { e.1 += 1; }
        }
    }
}

/// se_captain_callers(on) -> text "calls/true  site gN < caller < ..." sorted by calls; on = 1 starts (and clears), 0 stops, nil reads
unsafe extern "C" fn se_captain_callers(l: *mut LuaState) -> c_int {
    let Some(api) = lua::api() else { return 0 };
    let t = (api.type_)(l, 1);
    if t > 0 {
        let on = (api.tointeger)(l, 1) != 0;
        if on { if let Ok(mut g) = CALLER_LOG.lock() { *g = None; } }
        CALLER_ON.store(on, Ordering::Relaxed);
    }
    let mut rows: Vec<(String, (u32, u32))> = CALLER_LOG.lock().ok().and_then(|g| g.clone()).map(|m| m.into_iter().collect()).unwrap_or_default();
    rows.sort_by(|a, b| b.1 .0.cmp(&a.1 .0));
    let mut out = format!("on={}\n", CALLER_ON.load(Ordering::Relaxed) as u8);
    for (k, (c, ok)) in rows.iter().take(120) { out.push_str(&format!("{c}/{ok}  {k}\n")); }
    lua::push_str(l, &out);
    1
}

type FnU32 = unsafe extern "system" fn(usize) -> u32;

// ----- CAI planner cap (11 Dec) --------------------------------------------------------------------------------------
static ORIG_CAI_CAP: AtomicUsize = AtomicUsize::new(0);
static C_CAI_CALLS: AtomicU64 = AtomicU64::new(0);
static C_CAI_RAISED: AtomicU64 = AtomicU64::new(0);
/// what the planner objects turned out to be: per site, bit 0 obj is a force, bit 1 [obj+0xc0] is, bit 2 [obj+0x1d0] is
static CAI_SEEN: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];
static CAI_SEEN_N: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

unsafe fn is_force(p: usize) -> bool { p > 0x10000 && rq(p) == base() + RVA_FORCE_VT }

/// cap for one planner query: 4 only when the planned force is a gated force, else the engine's 3
unsafe fn cai_cap_for(site: usize, cand: &[(usize, u32)]) -> u32 {
    C_CAI_CALLS.fetch_add(1, Ordering::Relaxed);
    let mut force = 0;
    for &(p, bit) in cand {
        if is_force(p) {
            CAI_SEEN[site].fetch_or(bit, Ordering::Relaxed);
            if force == 0 { force = p; }
        }
    }
    CAI_SEEN_N[site].fetch_add(1, Ordering::Relaxed);
    if force != 0 && gated(force) { C_CAI_RAISED.fetch_add(1, Ordering::Relaxed); 4 } else { 3 }
}

/// sites A / B: `call ret3` replaced by `call stub`; the stub passes the planner object here
unsafe extern "system" fn cai_site_a(obj: usize) -> u32 {
    if obj == 0 { return 3; }
    cai_cap_for(0, &[(obj, 1), (rq(obj + 0xc0), 2)])
}
unsafe extern "system" fn cai_site_b(obj: usize) -> u32 {
    if obj == 0 { return 3; }
    cai_cap_for(1, &[(obj, 1), (rq(obj + 0xc0), 2)])
}

/// the planner's per-force capacity getter (vanilla: 3 when [obj+0x1d0] is set, else 0)
unsafe extern "system" fn cai_cap_detour(obj: usize) -> u32 {
    let orig: FnU32 = core::mem::transmute(ORIG_CAI_CAP.load(Ordering::Relaxed));
    let r = orig(obj);
    if r != 3 { return r; }
    cai_cap_for(2, &[(obj, 1), (rq(obj + 0x1d0), 4)])
}

/// Site stub: at the call site rsp is 16-aligned, so after `call stub` it is 8 mod 16. Keeps every register but rax.
/// rcx = [rbp+off] (the planner object), helper(rcx) -> eax.
pub(crate) fn build_cai_stub(helper: usize, rbp_off: u32) -> Vec<u8> {
    let mut s = Vec::new();
    s.extend_from_slice(&SAVE); // 7 pushes: rsp back to 16-aligned
    s.extend_from_slice(&[0x48, 0x8b, 0x8d]); // mov rcx,[rbp+disp32]
    s.extend_from_slice(&rbp_off.to_le_bytes());
    s.extend_from_slice(&[0x48, 0x83, 0xec, 0x20]); // sub rsp,0x20 (shadow)
    s.extend_from_slice(&[0x48, 0xb8]);
    s.extend_from_slice(&(helper as u64).to_le_bytes()); // mov rax,helper
    s.extend_from_slice(&[0xff, 0xd0]); // call rax
    s.extend_from_slice(&[0x48, 0x83, 0xc4, 0x20]); // add rsp,0x20
    s.extend_from_slice(&[0x48, 0x89, 0x44, 0x24, 0x30]); // mov [rsp+0x30],rax : the saved rax slot
    s.extend_from_slice(&RESTORE);
    s.push(0xc3); // ret
    s
}

type FnB = unsafe extern "system" fn(usize) -> u8;
type FnBU = unsafe extern "system" fn(usize, u32) -> u8;
type FnBP = unsafe extern "system" fn(usize, usize) -> u8;
type FnAdd = unsafe extern "system" fn(usize, usize, usize, usize) -> usize;

unsafe extern "system" fn max_units_detour(force: usize) -> u32 {
    let orig: FnU32 = core::mem::transmute(ORIG_MAX_UNITS.load(Ordering::Relaxed));
    let r = orig(force);
    if r == 21 && gated(force) && group_count(force) >= 4 {
        C_WIDENED.fetch_add(1, Ordering::Relaxed);
        return 28;
    }
    r
}

unsafe extern "system" fn has_free_slot_detour(holder: usize) -> u8 {
    C_CALLS.fetch_add(1, Ordering::Relaxed);
    let force = holder_force(holder);
    if force == 0 {
        let orig: FnB = core::mem::transmute(ORIG_HAS_FREE_SLOT.load(Ordering::Relaxed));
        return orig(holder);
    }
    let n = group_count(force);
    let ok = n < group_cap(force);
    if ok && n >= 3 { C_WIDENED.fetch_add(1, Ordering::Relaxed); }
    note_caller("A6", force, ok);
    ok as u8
}

/// First return address inside the game exe on the current stack, as a 0x14... VA (0 if none). Only called on the
/// rare gated 3-group path, never on the hot path.
#[inline(never)]
fn exe_caller() -> usize {
    let (base, size) = crate::process::main_module();
    let mut frames = [core::ptr::null_mut::<c_void>(); 8];
    let n = unsafe { RtlCaptureStackBackTrace(1, frames.len() as u32, frames.as_mut_ptr(), core::ptr::null_mut()) } as usize;
    for f in &frames[..n] {
        let a = *f as usize;
        if a >= base && a < base + size { return a - base + 0x1_4000_0000; }
    }
    0
}
const fn exe_va(rva: usize) -> usize { rva + 0x1_4000_0000 }

/// True when `va` is one of the first 4 exe return addresses on the stack (rare gated 3-group path only).
#[inline(never)]
fn exe_stack_has(va: usize) -> bool {
    let (base, size) = crate::process::main_module();
    let mut frames = [core::ptr::null_mut::<c_void>(); 12];
    let n = unsafe { RtlCaptureStackBackTrace(1, frames.len() as u32, frames.as_mut_ptr(), core::ptr::null_mut()) } as usize;
    frames[..n].iter().map(|f| *f as usize).filter(|a| *a >= base && *a < base + size)
        .take(4).any(|a| a - base + 0x1_4000_0000 == va)
}

/// True when one of the first 5 exe return addresses on the stack lies inside [lo, hi) (VAs; swap-list path only).
#[inline(never)]
fn exe_stack_in(lo: usize, hi: usize) -> bool {
    let (base, size) = crate::process::main_module();
    let mut frames = [core::ptr::null_mut::<c_void>(); 16];
    let n = unsafe { RtlCaptureStackBackTrace(1, frames.len() as u32, frames.as_mut_ptr(), core::ptr::null_mut()) } as usize;
    frames[..n].iter().map(|f| *f as usize).filter(|a| *a >= base && *a < base + size)
        .take(5).any(|a| { let v = a - base + 0x1_4000_0000; v >= lo && v < hi })
}

/// The real force behind a retinue change set (vtable 0x143460220, +8 = force), or 0.
unsafe fn changeset_force(holder: usize) -> usize {
    if holder == 0 || rq(holder) != base() + RVA_CHANGESET_VT { return 0; }
    let f = rq(holder + 8);
    if is_force(f) { f } else { 0 }
}

/// Groups as the holder itself counts them (vf48: for a change set, after its removals and adds).
unsafe fn holder_groups(holder: usize) -> u32 {
    let f = rq(rq(holder) + 0x48);
    if f == 0 { return u32::MAX; }
    let vf: unsafe extern "system" fn(usize) -> u32 = core::mem::transmute(f);
    vf(holder)
}

/// CORE/EXIST callers that may add a general to a gated army whose 3 groups are already character-led.
fn add_route_allowed() -> bool {
    exe_caller() == exe_va(RVA_RET_UI_CAPTAIN_ADD) || exe_stack_has(exe_va(RVA_RET_SWAP_ADD))
}

/// Captain-only rule: a gated force at 3+ groups whose groups are all character-led may only take a captain.
unsafe fn general_slot_closed(force: usize) -> bool {
    gated(force) && group_count(force) >= 3 && character_groups(force) >= 3
}

unsafe extern "system" fn can_add_detour(holder: usize, units: u32) -> u8 {
    C_CALLS.fetch_add(1, Ordering::Relaxed);
    let force = holder_force(holder);
    if force == 0 {
        // Swap list: a change set of a gated army, asked from the replacement validity only. A swap keeps the group
        // count and only replaces a general (button_replace is on non-mercenary retinues), so the 4-group / 28-unit
        // rule of the real army applies to the change set's own counts; the captain-only rule is kept by CORE/EXIST.
        let cs = changeset_force(holder);
        if cs != 0 && gated(cs) && exe_stack_in(exe_va(RVA_SWAP_VALIDITY), exe_va(RVA_SWAP_VALIDITY_END)) {
            let n = holder_groups(holder);
            let total = holder_units(holder).saturating_add(units);
            let ok = n < group_cap(cs) && total <= unit_cap_adding(cs, n);
            note_caller(if ok { "A5swap" } else { "A5swapno" }, cs, ok);
            if ok && (n >= 3 || total > 21) { C_WIDENED.fetch_add(1, Ordering::Relaxed); }
            return ok as u8;
        }
        let orig: FnBU = core::mem::transmute(ORIG_CAN_ADD.load(Ordering::Relaxed));
        return orig(holder, units);
    }
    let n = group_count(force);
    if n >= group_cap(force) { note_caller("A5", force, false); return 0; }
    if n >= 3 && general_slot_closed(force) && exe_caller() == exe_va(RVA_RET_UI_DEPLOY_CAN_ADD) {
        C_CHAR_REFUSED.fetch_add(1, Ordering::Relaxed);
        note_caller("A5deploy", force, false);
        return 0;
    }
    let total = holder_units(holder).saturating_add(units);
    let ok = total <= unit_cap_adding(force, n);
    note_caller(if ok { "A5" } else { "A5units" }, force, ok);
    if ok && (n >= 3 || total > 21) { C_WIDENED.fetch_add(1, Ordering::Relaxed); }
    ok as u8
}

unsafe extern "system" fn can_add_unit_detour(holder: usize, item: usize) -> u8 {
    C_CALLS.fetch_add(1, Ordering::Relaxed);
    let force = holder_force(holder);
    if force == 0 || !gated(force) {
        let orig: FnBP = core::mem::transmute(ORIG_CAN_ADD_UNIT.load(Ordering::Relaxed));
        return orig(holder, item);
    }
    // vanilla: the item's +0x34 byte must match the force's 21/14 flag ((byte == 0) == flag)
    let flag = unit_flag(force);
    if (rd8(item + 0x34) == 0) != flag { return 0; }
    let u = holder_units(holder);
    let ok = u < unit_cap(force);
    if ok && u >= 21 { C_WIDENED.fetch_add(1, Ordering::Relaxed); }
    ok as u8
}

unsafe extern "system" fn has_free_unit_detour(holder: usize) -> u8 {
    C_CALLS.fetch_add(1, Ordering::Relaxed);
    let force = holder_force(holder);
    if force == 0 || !gated(force) {
        let orig: FnB = core::mem::transmute(ORIG_HAS_FREE_UNIT.load(Ordering::Relaxed));
        return orig(holder);
    }
    let u = holder_units(holder);
    let ok = u < unit_cap(force);
    if ok && u >= 21 { C_WIDENED.fetch_add(1, Ordering::Relaxed); }
    ok as u8
}

/// A1: add a character as a new retinue of `force`. The engine's own `count < 3` test inside is
/// raised to 4 (imm patch), so this entry check is the real cap: vanilla 3 for ungated forces;
/// gated forces may reach 4 groups but never 4 character-led ones.
unsafe extern "system" fn add_char_detour(force: usize, a: usize, b: usize, ch: usize) -> usize {
    C_CALLS.fetch_add(1, Ordering::Relaxed);
    note_caller("A1", force, true);
    let n = group_count(force);
    if n >= 3 {
        if !gated(force) || n >= 4 { return 0; }
        if character_groups(force) >= 3 {
            C_CHAR_REFUSED.fetch_add(1, Ordering::Relaxed);
            return 0;
        }
        C_WIDENED.fetch_add(1, Ordering::Relaxed);
    }
    let orig: FnAdd = core::mem::transmute(ORIG_ADD_CHAR.load(Ordering::Relaxed));
    orig(force, a, b, ch)
}

type FnCore = unsafe extern "system" fn(usize, usize, usize, usize, usize, usize) -> usize;

/// Every character-led retinue add ends here (UI appoint, script add_existing_character_as_retinue,
/// create fill). On a gated force the 4th group may never be a 4th general: refuse when 3 groups
/// are already character-led. Captain (mercenary) retinues reach can_add by other routes.
unsafe extern "system" fn add_core_detour(force: usize, a: usize, b: usize, c: usize, d: usize, e: usize) -> usize {
    C_CALLS.fetch_add(1, Ordering::Relaxed);
    note_caller("CORE", force, true);
    if general_slot_closed(force) && !add_route_allowed() {
        C_CHAR_REFUSED.fetch_add(1, Ordering::Relaxed);
        return 0;
    }
    let orig: FnCore = core::mem::transmute(ORIG_ADD_CORE.load(Ordering::Relaxed));
    orig(force, a, b, c, d, e)
}

/// Same rule on the script / model "add existing character" entry (it has its own can_add check).
unsafe extern "system" fn add_existing_detour(force: usize, a: usize, b: usize, c: usize, d: usize, e: usize) -> usize {
    C_CALLS.fetch_add(1, Ordering::Relaxed);
    note_caller("EXIST", force, true);
    if general_slot_closed(force) && !add_route_allowed() {
        C_CHAR_REFUSED.fetch_add(1, Ordering::Relaxed);
        return 0;
    }
    let orig: FnCore = core::mem::transmute(ORIG_ADD_EXISTING.load(Ordering::Relaxed));
    orig(force, a, b, c, d, e)
}

// --------------------------------------------------------------------------------------------
// mid-function stubs (B1, U3): helpers called from hand-assembled code
// --------------------------------------------------------------------------------------------

/// B1: 1 when the UI must refuse (vanilla: container count >= 3), as the `jae` condition.
/// B1 is the general appoint/drag path (0x143122d50 takes a character), so it applies A1's captain-only rule too: a
/// gated force at 3+ groups that already has 3 character-led groups is full for generals (12 Dec: the panel offered
/// a 4th general that A1 then refused silently).
unsafe extern "system" fn b1_full(force: usize, count: u32) -> u32 {
    C_CALLS.fetch_add(1, Ordering::Relaxed);
    let full = count >= group_cap(force) || (count >= 3 && character_groups(force) >= 3);
    if !full && count >= 3 { C_WIDENED.fetch_add(1, Ordering::Relaxed); }
    note_caller("B1", force, !full);
    full as u32
}

/// B2: 1 when the army panel must hide button_add_new_slot (vanilla: groups >= 3). `force` is [[rsi+0x1b0]], the
/// same army object B1 sees; anything else answers exactly like vanilla.
unsafe extern "system" fn addslot_full(force: usize, count: u32) -> u32 {
    if !is_force(force) { return (count >= 3) as u32; }
    let full = count >= group_cap(force);
    if !full && count >= 3 { C_WIDENED.fetch_add(1, Ordering::Relaxed); }
    full as u32
}

/// U3: the unit cap the loop compares against (vanilla: flag ? 21 : 14).
unsafe extern "system" fn u3_cap(force: usize, flag: u32) -> u32 {
    C_CALLS.fetch_add(1, Ordering::Relaxed);
    if flag & 0xff == 0 { 14 } else if gated(force) && group_count(force) >= 4 { 28 } else { 21 }
}

const SAVE: [u8; 11] = [0x50, 0x51, 0x52, 0x41, 0x50, 0x41, 0x51, 0x41, 0x52, 0x41, 0x53]; // push rax rcx rdx r8 r9 r10 r11
const RESTORE: [u8; 11] = [0x41, 0x5b, 0x41, 0x5a, 0x41, 0x59, 0x41, 0x58, 0x5a, 0x59, 0x58]; // pop r11 r10 r9 r8 rdx rcx rax

fn abs_jmp(s: &mut Vec<u8>, to: usize) {
    s.extend_from_slice(&[0xff, 0x25, 0, 0, 0, 0]);
    s.extend_from_slice(&(to as u64).to_le_bytes());
}

/// B1 stub. At the site rax = force, rcx = container. Replaces `cmp dword [rcx+0x24],3 ; jae T`.
pub(crate) fn build_b1_stub(helper: usize, cont: usize, full: usize) -> Vec<u8> {
    let mut s = Vec::new();
    s.extend_from_slice(&SAVE);
    s.extend_from_slice(&[0x8b, 0x51, 0x24]); // mov edx,[rcx+0x24]
    s.extend_from_slice(&[0x48, 0x89, 0xc1]); // mov rcx,rax
    s.extend_from_slice(&[0x48, 0x83, 0xec, 0x28]); // sub rsp,0x28 (7 pushes + 0x28: 16-aligned)
    s.extend_from_slice(&[0x48, 0xb8]);
    s.extend_from_slice(&(helper as u64).to_le_bytes()); // mov rax,helper
    s.extend_from_slice(&[0xff, 0xd0]); // call rax
    s.extend_from_slice(&[0x48, 0x83, 0xc4, 0x28]); // add rsp,0x28
    s.extend_from_slice(&[0x85, 0xc0]); // test eax,eax
    s.extend_from_slice(&RESTORE); // pops keep the flags
    s.extend_from_slice(&[0x75, 14]); // jnz -> full jump (skip the 14-byte cont jump)
    abs_jmp(&mut s, cont);
    abs_jmp(&mut s, full);
    s
}

/// B2 stub. At the site rsi = the panel's context (non-null, [[rsi+0x1b0]] already checked non-null by the caller),
/// ebp = group count, dl = a flag used after the jump, [rsp+0x38] = the caller's saved rbp. Replaces
/// `cmp ebp,3 ; mov rbp,[rsp+0x38] ; jge hide` (10 bytes); the stub restores rbp itself so both exits match vanilla.
pub(crate) fn build_addslot_stub(helper: usize, cont: usize, hide: usize) -> Vec<u8> {
    let mut s = Vec::new();
    s.extend_from_slice(&SAVE);
    s.extend_from_slice(&[0x89, 0xea]); // mov edx,ebp
    s.extend_from_slice(&[0x48, 0x8b, 0x8e, 0xb0, 0x01, 0x00, 0x00]); // mov rcx,[rsi+0x1b0]
    s.extend_from_slice(&[0x48, 0x8b, 0x09]); // mov rcx,[rcx]
    s.extend_from_slice(&[0x48, 0x83, 0xec, 0x28]); // sub rsp,0x28 (site 16-aligned; 7 pushes + 0x28 keeps it)
    s.extend_from_slice(&[0x48, 0xb8]);
    s.extend_from_slice(&(helper as u64).to_le_bytes()); // mov rax,helper
    s.extend_from_slice(&[0xff, 0xd0]); // call rax
    s.extend_from_slice(&[0x48, 0x83, 0xc4, 0x28]); // add rsp,0x28
    s.extend_from_slice(&[0x85, 0xc0]); // test eax,eax
    s.extend_from_slice(&RESTORE); // pops keep the flags
    s.extend_from_slice(&[0x48, 0x8b, 0x6c, 0x24, 0x38]); // mov rbp,[rsp+0x38] (the replaced instruction; no flags)
    s.extend_from_slice(&[0x75, 14]); // jnz -> hide jump
    abs_jmp(&mut s, cont);
    abs_jmp(&mut s, hide);
    s
}

/// U3 stub. At the site eax = units, dil = flag, [rbp-0x71] = force. Replaces
/// `mov ecx,0xe ; mov edx,0x15 ; cmovne ecx,edx ; cmp eax,ecx ; jae T` (ecx = cap, edx = 0x15 after).
pub(crate) fn build_u3_stub(helper: usize, cont: usize, full: usize) -> Vec<u8> {
    let mut s = Vec::new();
    s.extend_from_slice(&SAVE);
    s.extend_from_slice(&[0x48, 0x8b, 0x4d, 0x8f]); // mov rcx,[rbp-0x71]
    s.extend_from_slice(&[0x40, 0x0f, 0xb6, 0xd7]); // movzx edx,dil
    s.extend_from_slice(&[0x48, 0x83, 0xec, 0x28]);
    s.extend_from_slice(&[0x48, 0xb8]);
    s.extend_from_slice(&(helper as u64).to_le_bytes());
    s.extend_from_slice(&[0xff, 0xd0]);
    s.extend_from_slice(&[0x48, 0x83, 0xc4, 0x28]);
    s.extend_from_slice(&[0x89, 0x44, 0x24, 0x28]); // mov [rsp+0x28],eax : the saved rcx slot (see the stack note)
    s.extend_from_slice(&RESTORE); // rcx comes back as the cap (low dword; upper bits as saved)
    s.extend_from_slice(&[0x89, 0xc9]); // mov ecx,ecx (zero the upper half, as `mov ecx,imm` did)
    s.extend_from_slice(&[0xba, 0x15, 0, 0, 0]); // mov edx,0x15
    s.extend_from_slice(&[0x39, 0xc8]); // cmp eax,ecx
    s.extend_from_slice(&[0x73, 14]); // jae -> full jump
    abs_jmp(&mut s, cont);
    abs_jmp(&mut s, full);
    s
}
// Stack after SAVE: [rsp+0x00]=r11 +0x08=r10 +0x10=r9 +0x18=r8 +0x20=rdx +0x28=rcx +0x30=rax.
// After `add rsp,0x28` the frame is back at SAVE's rsp, so the saved rcx is at [rsp+0x28].

// --------------------------------------------------------------------------------------------
// install
// --------------------------------------------------------------------------------------------

unsafe fn sig_ok(b: usize) -> Result<(), String> {
    let mut bad = Vec::new();
    for (name, rva, want) in SIGS.iter() {
        if crate::engineguard::bytes_at::<24>(b + rva).as_ref() != Some(want) {
            let first = rd8(b + rva);
            let why = if first == 0xe9 || first == 0xff { " (already hooked: another native mod, e.g. Alex Zhao's z_alex_army_limit DLL?)" } else { "" };
            bad.push(format!("{name}{why}"));
        }
    }
    if rq(b + RVA_HOLDER_VT + 0x48) != b + 0x145fa50 { bad.push("holder vtable slot 0x48".into()); }
    if rq(b + RVA_CHANGESET_VT + 0x48) != b + 0x145fa60 { bad.push("change set vtable slot 0x48".into()); }
    if rq(b + RVA_CHANGESET_VT + 0x38) != b + 0x145fbb0 { bad.push("change set vtable slot 0x38".into()); }
    if crate::engineguard::bytes_at::<6>(b + RVA_RET3).as_ref() != Some(&[0xb8, 3, 0, 0, 0, 0xc3]) { bad.push("cai ret3 stub".into()); }
    if crate::engineguard::bytes_at::<6>(b + RVA_RET3).as_ref() != Some(&[0xb8, 3, 0, 0, 0, 0xc3]) { bad.push("cai ret3 stub".into()); }
    if bad.is_empty() { Ok(()) } else { Err(format!("signature mismatch: {}", bad.join(", "))) }
}

unsafe fn install_inner(b: usize) -> Result<(), String> {
    sig_ok(b)?;
    let specs: [(&'static str, usize, usize, &'static AtomicUsize); 9] = [
        ("captain_max_units", RVA_MAX_UNITS, max_units_detour as *const () as usize, &ORIG_MAX_UNITS),
        ("captain_has_free_slot", RVA_HAS_FREE_SLOT, has_free_slot_detour as *const () as usize, &ORIG_HAS_FREE_SLOT),
        ("captain_can_add", RVA_CAN_ADD, can_add_detour as *const () as usize, &ORIG_CAN_ADD),
        ("captain_can_add_unit", RVA_CAN_ADD_UNIT, can_add_unit_detour as *const () as usize, &ORIG_CAN_ADD_UNIT),
        ("captain_has_free_unit", RVA_HAS_FREE_UNIT, has_free_unit_detour as *const () as usize, &ORIG_HAS_FREE_UNIT),
        ("captain_add_char", RVA_ADD_CHAR, add_char_detour as *const () as usize, &ORIG_ADD_CHAR),
        ("captain_add_core", RVA_ADD_CORE, add_core_detour as *const () as usize, &ORIG_ADD_CORE),
        ("captain_add_existing", RVA_ADD_EXISTING, add_existing_detour as *const () as usize, &ORIG_ADD_EXISTING),
        ("captain_cai_cap", RVA_CAI_CAP, cai_cap_detour as *const () as usize, &ORIG_CAI_CAP),
    ];
    let mut made = Vec::new();
    for (name, rva, det, orig) in specs {
        let d = RawDetour::new((b + rva) as *const (), det as *const ()).map_err(|e| format!("{name}: {e}"))?;
        orig.store(d.trampoline() as *const () as usize, Ordering::SeqCst);
        made.push((name, b + rva, d));
    }
    // stubs first (pages near their sites), so a failure here writes nothing
    let b1_stub = crate::engineguard::alloc_near(b + RVA_B1).ok_or("no stub page near B1")?;
    let u3_stub = crate::engineguard::alloc_near(b + RVA_U3).ok_or("no stub page near U3")?;
    let b2_stub = crate::engineguard::alloc_near(b + RVA_ADDSLOT).ok_or("no stub page near B2")?;
    let b2 = build_addslot_stub(addslot_full as *const () as usize, b + RVA_ADDSLOT + 10, b + RVA_ADDSLOT_HIDE);
    core::ptr::copy_nonoverlapping(b2.as_ptr(), b2_stub as *mut u8, b2.len());
    crate::engineguard::make_executable(b2_stub, b2.len());
    let b1 = build_b1_stub(b1_full as *const () as usize, b + RVA_B1 + 10, b + 0x3122fe5);
    let u3 = build_u3_stub(u3_cap as *const () as usize, b + RVA_U3 + 21, b + 0x1422a9e);
    core::ptr::copy_nonoverlapping(b1.as_ptr(), b1_stub as *mut u8, b1.len());
    core::ptr::copy_nonoverlapping(u3.as_ptr(), u3_stub as *mut u8, u3.len());
    crate::engineguard::make_executable(b1_stub, b1.len());
    crate::engineguard::make_executable(u3_stub, u3.len());
    let a_stub = crate::engineguard::alloc_near(b + RVA_CAI_SITE_A).ok_or("no stub page near CAI site A")?;
    let b_stub = crate::engineguard::alloc_near(b + RVA_CAI_SITE_B).ok_or("no stub page near CAI site B")?;
    let sa = build_cai_stub(cai_site_a as *const () as usize, 0xf0);
    let sb = build_cai_stub(cai_site_b as *const () as usize, 0xf8);
    core::ptr::copy_nonoverlapping(sa.as_ptr(), a_stub as *mut u8, sa.len());
    core::ptr::copy_nonoverlapping(sb.as_ptr(), b_stub as *mut u8, sb.len());
    crate::engineguard::make_executable(a_stub, sa.len());
    crate::engineguard::make_executable(b_stub, sb.len());

    let detours = DETOURS.get_or_init(|| made);
    let mut enabled: Vec<&RawDetour> = Vec::new();
    let rollback = |enabled: &[&RawDetour]| {
        for d in enabled {
            let _ = crate::freeze::with_threads_frozen(0, 0, || d.disable());
        }
    };
    for (name, t, d) in detours.iter() {
        let before: [u8; 16] = crate::engineguard::bytes_at(*t).unwrap_or([0; 16]);
        if let Err(e) = crate::freeze::with_threads_frozen(*t, 16, || d.enable()).map_err(|e| e.to_string()).and_then(|r| r.map_err(|e| e.to_string())) {
            rollback(&enabled);
            return Err(format!("enabling {name}: {e}; rolled back"));
        }
        crate::status::record_patch(name, KEY, *t, before, crate::engineguard::bytes_at(*t).unwrap_or([0; 16]));
        crate::crash::hook_installed(name, KEY, *t);
        enabled.push(d);
    }
    let jmp = |site: usize, stub: usize, len: usize| -> Vec<u8> {
        let mut v = vec![0xe9];
        v.extend_from_slice(&((stub as i64 - (site as i64 + 5)) as i32).to_le_bytes());
        v.resize(len, 0x90);
        v
    };
    let call = |site: usize, stub: usize| -> Vec<u8> {
        let mut v = vec![0xe8];
        v.extend_from_slice(&((stub as i64 - (site as i64 + 5)) as i32).to_le_bytes());
        v
    };
    let call = |site: usize, stub: usize| -> Vec<u8> {
        let mut v = vec![0xe8];
        v.extend_from_slice(&((stub as i64 - (site as i64 + 5)) as i32).to_le_bytes());
        v
    };
    let patches: [(&'static str, usize, Vec<u8>); 7] = [
        ("captain_add_char_imm", b + RVA_ADD_CHAR_IMM, vec![0x04]),
        ("captain_ui_appoint", b + RVA_B1, jmp(b + RVA_B1, b1_stub, 10)),
        ("captain_ui_add_slot", b + RVA_ADDSLOT, jmp(b + RVA_ADDSLOT, b2_stub, 10)),
        ("captain_unit_loop", b + RVA_U3, jmp(b + RVA_U3, u3_stub, 21)),
        ("captain_cai_site_a", b + RVA_CAI_SITE_A, call(b + RVA_CAI_SITE_A, a_stub)),
        ("captain_cai_site_b", b + RVA_CAI_SITE_B, call(b + RVA_CAI_SITE_B, b_stub)),
        ("captain_ui_army_guard", b + RVA_UI_ARMY_TAIL, build_ui_army_tail(b + RVA_UI_ARMY_TAIL, b)),
    ];
    for (name, at, bytes) in patches.iter() {
        if let Err(e) = crate::engineguard::write_code_for(name, KEY, *at, bytes) {
            rollback(&enabled);
            return Err(format!("patching {name}: {e}; detours rolled back (earlier byte patches stay; restart without the key)"));
        }
    }
    Ok(())
}

pub fn install(t: &Table) {
    let b = t.base();
    BASE.store(b, Ordering::Relaxed);
    if !cfg_enabled() {
        let _ = STATE.set("off (cfg captain_retinue=0)".into());
        log!("captain retinue: off (cfg {KEY}=0)");
        return;
    }
    match unsafe { install_inner(b) } {
        Ok(()) => {
            INSTALLED.store(true, Ordering::SeqCst);
            let _ = STATE.set("installed".into());
            log!("captain retinue installed: 9 detours + 7 code patches (inert until the gate is set)");
        }
        Err(e) => {
            let _ = STATE.set(format!("not installed: {e}"));
            log!("captain retinue not installed: {e}");
        }
    }
}

// --------------------------------------------------------------------------------------------
// Lua natives
// --------------------------------------------------------------------------------------------

unsafe fn force_from_arg(l: *mut LuaState, idx: c_int, cqi: u32) -> Result<usize, String> {
    let api = lua::api().ok_or("lua api missing")?;
    let ty = (api.type_)(l, idx);
    if ty != lua::LUA_TLIGHTUSERDATA && ty != lua::LUA_TUSERDATA { return Err(format!("arg {idx} is not a script object")); }
    let p = (api.touserdata)(l, idx) as usize;
    if p == 0 { return Err("null userdata".into()); }
    let vt = base() + RVA_FORCE_VT;
    for c in [p, rq(p), rq(p + 0x18), rq(rq(p) + 0x18), rq(rq(p + 8) + 0x18), rq(rq(rq(p) + 8) + 0x18)] {
        if c != 0 && rq(c) == vt && rd32(c + 8) == cqi { return Ok(c); }
    }
    Err(format!("military force {cqi} not found behind arg {idx}"))
}

/// se_captain_gate_set("id,id,...") -> n   (faction ids as se_captain_probe reports them; "" clears)
unsafe extern "C" fn se_captain_gate_set(l: *mut LuaState) -> c_int {
    let Some(api) = lua::api() else { return 0 };
    let text = lua::to_str(l, 1);
    let ids: Vec<u32> = text.split(',').filter_map(|s| s.trim().parse::<u32>().ok()).filter(|&v| v != 0).take(GATE_MAX).collect();
    GATE_N.store(0, Ordering::Release);
    for (i, v) in ids.iter().enumerate() { GATE[i].store(*v, Ordering::Relaxed); }
    GATE_N.store(ids.len(), Ordering::Release);
    (api.pushinteger)(l, ids.len() as isize);
    1
}

/// se_captain_probe(query_military_force, cqi) -> "groups=..;char_groups=..;units=..;fid=..;flag=..;gated=..;cap=..;ucap=.."
unsafe extern "C" fn se_captain_probe(l: *mut LuaState) -> c_int {
    let Some(api) = lua::api() else { return 0 };
    let cqi = (api.tointeger)(l, 2) as u32;
    match force_from_arg(l, 1, cqi) {
        Ok(f) => {
            let holder = f + 0x780;
            let units = if holder_force(holder) == f { holder_units(holder) } else { u32::MAX };
            let (raw, any, eq) = character_groups_diag(f);
            let s = format!(
                "groups={};char_groups={};units={};fid={};flag={};gated={};cap={};ucap={};led_raw={};led_any={};led_eq={}",
                group_count(f), character_groups(f), units, faction_id(f), unit_flag(f) as u8, gated(f) as u8, group_cap(f), unit_cap(f),
                raw, any, eq
            );
            lua::push_str(l, &s);
            1
        }
        Err(e) => {
            (api.pushnil)(l);
            lua::push_str(l, &e);
            2
        }
    }
}

/// se_captain_chdiff(query_military_force, cqi) -> text: per group commander ptr + its force ptr,
/// and the byte offsets (0..0x800) where exactly one commander differs from all the others which agree
/// (dead-flag hunt: one dead general among live ones).
unsafe extern "C" fn se_captain_chdiff(l: *mut LuaState) -> c_int {
    let Some(api) = lua::api() else { return 0 };
    let cqi = (api.tointeger)(l, 2) as u32;
    let f = match force_from_arg(l, 1, cqi) { Ok(f) => f, Err(e) => { lua::push_str(l, &e); return 1; } };
    let c = rq(f + 0x5e8);
    let n = rd32(c + 0x24).min(16) as usize;
    let arr = rq(c + 0x28);
    let mut chs = Vec::new();
    let mut out = String::new();
    for i in 0..n {
        let ret = rq(rq(arr + i * 8));
        let link = rq(ret + 0x70);
        let obj = if link != 0 { rq(link) } else { 0 };
        let fp = if obj != 0 { rq(rq(obj) + 0x38) } else { 0 };
        let ch = if fp != 0 { let vf: unsafe extern "system" fn(usize) -> usize = core::mem::transmute(fp); vf(obj) } else { 0 };
        let p1 = if ch != 0 { rq(ch + 0xf0) } else { 0 };
        out.push_str(&format!("g{}: ret={:x} ch={:x} cf={:x} f0={:x} ret+0x78={:x} ret+0x80={:x}\n", i, ret, ch, if ch != 0 { commander_force(ch) } else { 0 }, p1, rq(ret + 0x78), rq(ret + 0x80)));
        if ch != 0 { chs.push(ch); }
    }
    if chs.len() >= 3 {
        for off in (0..0x800usize).step_by(1) {
            let v: Vec<u8> = chs.iter().map(|&ch| rd8(ch + off)).collect();
            for odd in 0..v.len() {
                let others: Vec<u8> = v.iter().enumerate().filter(|(j, _)| *j != odd).map(|(_, b)| *b).collect();
                if others.iter().all(|b| *b == others[0]) && v[odd] != others[0] {
                    out.push_str(&format!("off {:#x}: g{} = {:#x}, others {:#x}\n", off, odd, v[odd], others[0]));
                }
            }
        }
    }
    lua::push_str(l, &out);
    1
}

/// [[[ch+0xf0]]+0xbe8] then deref: what 0x141a53cd0 returns (0 if any step is null).
unsafe fn army_obj(ch: usize) -> usize {
    let p = rq(ch + 0xf0);
    let q = if p != 0 { rq(p) } else { 0 };
    let r = if q != 0 { rq(q + 0xbe8) } else { 0 };
    if r != 0 { rq(r) } else { 0 }
}

/// se_captain_links(query_military_force, cqi) -> text, one line per unit entry (force+0x610, count +0x60c):
/// e=[[arr+i*8]], own=[[e+0x68]] (general's own unit), lead=[[[e+0x260]]+0xbd0] (the character the UI
/// thinks leads this unit's group; crash 11 Dec read army_obj(lead) = 0), and army_obj of both.
/// Then one line per retinue group: commander via +0x70 vf38 and its army_obj.
unsafe extern "C" fn se_captain_links(l: *mut LuaState) -> c_int {
    let Some(api) = lua::api() else { return 0 };
    let cqi = (api.tointeger)(l, 2) as u32;
    let f = match force_from_arg(l, 1, cqi) { Ok(f) => f, Err(e) => { lua::push_str(l, &e); return 1; } };
    let mut out = String::new();
    let n2 = rd32(f + 0x60c).min(64) as usize;
    let a2 = rq(f + 0x610);
    for i in 0..n2 {
        let e = if a2 != 0 { rq(rq(a2 + i * 8)) } else { 0 };
        if e == 0 { out.push_str(&format!("u{}: null\n", i)); continue; }
        let o = rq(e + 0x68);
        let own = if o != 0 { rq(o) } else { 0 };
        let x = rq(e + 0x260);
        let xo = if x != 0 { rq(x) } else { 0 };
        let lk = if xo != 0 { rq(xo + 0xbd0) } else { 0 };
        let lead = if lk != 0 { rq(lk) } else { 0 };
        out.push_str(&format!("u{}: e={:x} own={:x} ownarmy={:x} x={:x} lead={:x} leadarmy={:x}\n", i, e, own,
            if own != 0 { army_obj(own) } else { 0 }, xo, lead, if lead != 0 { army_obj(lead) } else { 0 }));
    }
    let c = rq(f + 0x5e8);
    let n = rd32(c + 0x24).min(16) as usize;
    let arr = rq(c + 0x28);
    for i in 0..n {
        let ret = rq(rq(arr + i * 8));
        let link = rq(ret + 0x70);
        let obj = if link != 0 { rq(link) } else { 0 };
        let fp = if obj != 0 { rq(rq(obj) + 0x38) } else { 0 };
        let ch = if fp != 0 { let vf: unsafe extern "system" fn(usize) -> usize = core::mem::transmute(fp); vf(obj) } else { 0 };
        out.push_str(&format!("g{}: ret={:x} ch={:x} army={:x}\n", i, ret, ch, if ch != 0 { army_obj(ch) } else { 0 }));
    }
    lua::push_str(l, &out);
    1
}

pub fn info() -> String {
    let n = GATE_N.load(Ordering::Acquire).min(GATE_MAX);
    let ids: Vec<String> = (0..n).map(|i| GATE[i].load(Ordering::Relaxed).to_string()).collect();
    format!(
        "installed={};gate={};calls={};widened={};char_refused={};cai_calls={};cai_raised={};cai_seen={}/{} {}/{} {}/{};state={}",
        INSTALLED.load(Ordering::Relaxed) as u8, ids.join(","), C_CALLS.load(Ordering::Relaxed),
        C_WIDENED.load(Ordering::Relaxed), C_CHAR_REFUSED.load(Ordering::Relaxed),
        C_CAI_CALLS.load(Ordering::Relaxed), C_CAI_RAISED.load(Ordering::Relaxed),
        CAI_SEEN[0].load(Ordering::Relaxed), CAI_SEEN_N[0].load(Ordering::Relaxed),
        CAI_SEEN[1].load(Ordering::Relaxed), CAI_SEEN_N[1].load(Ordering::Relaxed),
        CAI_SEEN[2].load(Ordering::Relaxed), CAI_SEEN_N[2].load(Ordering::Relaxed),
        STATE.get().map(String::as_str).unwrap_or("not run")
    )
}

/// se_captain_info() -> "installed=1;gate=..;calls=N;widened=N;char_refused=N;state=.."
unsafe extern "C" fn se_captain_info(l: *mut LuaState) -> c_int {
    lua::push_str(l, &info());
    1
}

pub unsafe fn register(l: *mut LuaState) {
    lua::set_global_fn(l, "se_captain_info", se_captain_info);
    lua::set_global_fn(l, "se_captain_probe", se_captain_probe);
    lua::set_global_fn(l, "se_captain_chdiff", se_captain_chdiff);
    lua::set_global_fn(l, "se_captain_links", se_captain_links);
    lua::set_global_fn(l, "se_captain_callers", se_captain_callers);
    if INSTALLED.load(Ordering::Relaxed) {
        lua::set_global_fn(l, "se_captain_gate_set", se_captain_gate_set);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn abs_target(s: &[u8], at: usize) -> u64 {
        assert_eq!(&s[at..at + 6], &[0xff, 0x25, 0, 0, 0, 0]);
        u64::from_le_bytes(s[at + 6..at + 14].try_into().unwrap())
    }

    #[test]
    fn ui_army_tail_matches_offline_patch() {
        // bytes checked against Three_Kingdoms.exe with capstone (11 Dec): no jump into the range, ends in jmp aecc
        let b = 0x140000000usize;
        let s = build_ui_army_tail(b + RVA_UI_ARMY_TAIL, b);
        assert_eq!(s.len(), UI_ARMY_TAIL_LEN);
        let want = "488b09e8a78da4fe4885c074a6488bc8e8bad97cfe4c8bc5488bd0eb8e";
        let hex: String = s[..29].iter().map(|x| format!("{x:02x}")).collect();
        assert_eq!(hex, want);
        assert!(s[29..].iter().all(|&x| x == 0xcc));
    }

    #[test]
    fn cai_stub_layout() {
        let s = build_cai_stub(0x1111, 0xf0);
        assert_eq!(&s[..11], &SAVE);
        assert_eq!(&s[11..18], &[0x48, 0x8b, 0x8d, 0xf0, 0, 0, 0]);
        assert_eq!(&s[s.len() - 12..s.len() - 1], &RESTORE);
        assert_eq!(*s.last().unwrap(), 0xc3);
    }

    #[test]
    fn b1_stub_layout() {
        let s = build_b1_stub(0x1111, 0x2222, 0x3333);
        // the last two instructions are the two absolute jumps: cont, then full
        let n = s.len();
        assert_eq!(abs_target(&s, n - 28), 0x2222);
        assert_eq!(abs_target(&s, n - 14), 0x3333);
        // jnz rel8 right before them skips exactly the cont jump
        assert_eq!(&s[n - 30..n - 28], &[0x75, 14]);
        assert_eq!(&s[..SAVE.len()], &SAVE);
        let r = n - 30 - RESTORE.len();
        assert_eq!(&s[r..r + RESTORE.len()], &RESTORE);
        assert_eq!(&s[r - 2..r], &[0x85, 0xc0]); // test eax,eax before the pops
    }

    #[test]
    fn addslot_stub_layout() {
        let s = build_addslot_stub(0x1111, 0x2222, 0x3333);
        let n = s.len();
        assert_eq!(abs_target(&s, n - 28), 0x2222); // fall through = vanilla "below cap" path (site + 10)
        assert_eq!(abs_target(&s, n - 14), 0x3333); // hide
        assert_eq!(&s[n - 30..n - 28], &[0x75, 14]);
        assert_eq!(&s[n - 35..n - 30], &[0x48, 0x8b, 0x6c, 0x24, 0x38]); // rbp restored on both exits
        let r = n - 35 - RESTORE.len();
        assert_eq!(&s[r..r + RESTORE.len()], &RESTORE);
        assert_eq!(&s[r - 2..r], &[0x85, 0xc0]);
        assert_eq!(&s[..SAVE.len()], &SAVE);
        assert_eq!(&s[SAVE.len()..SAVE.len() + 12], &[0x89, 0xea, 0x48, 0x8b, 0x8e, 0xb0, 0x01, 0, 0, 0x48, 0x8b, 0x09]);
    }

    #[test]
    fn ui_route_sigs_are_calls_to_known_targets() {
        // e8 rel32 at (return - 5): target = return + rel32
        for (name, ret, want) in [("swap_add_call", RVA_RET_SWAP_ADD, 0x140b300usize),
                                  ("ui_captain_add_call", RVA_RET_UI_CAPTAIN_ADD, 0x140b610usize),
                                  ("ui_deploy_can_add_call", RVA_RET_UI_DEPLOY_CAN_ADD, 0x141d7b0usize)] {
            let sig = SIGS.iter().find(|x| x.0 == name).unwrap();
            assert_eq!(sig.1 + 5, ret);
            assert_eq!(sig.2[0], 0xe8);
            let rel = i32::from_le_bytes([sig.2[1], sig.2[2], sig.2[3], sig.2[4]]) as isize;
            assert_eq!((ret as isize + rel) as usize, want, "{name}");
        }
        assert_eq!(exe_va(RVA_RET_UI_CAPTAIN_ADD), 0x141933c07);
    }

    #[test]
    fn swap_list_sigs_match_change_set() {
        // the replacement validity's can_add call: e8 -> 0x14140e430 (the change set add-character check)
        let sig = SIGS.iter().find(|x| x.0 == "swap_validity_can_add_call").unwrap();
        assert_eq!(sig.1, RVA_SWAP_VALIDITY_CANADD);
        let rel = i32::from_le_bytes([sig.2[1], sig.2[2], sig.2[3], sig.2[4]]) as isize;
        assert_eq!((RVA_SWAP_VALIDITY_CANADD as isize + 5 + rel) as usize, 0x140e430);
        // its return address lies inside the validity fn the stack test looks for
        assert!(RVA_SWAP_VALIDITY < RVA_SWAP_VALIDITY_CANADD + 5 && RVA_SWAP_VALIDITY_CANADD + 5 < RVA_SWAP_VALIDITY_END);
        // the change set ctor: lea rax,[rip+d] at +0 resolves to the change set vtable
        let c = SIGS.iter().find(|x| x.0 == "changeset_ctor").unwrap();
        assert_eq!(&c.2[0..3], &[0x48, 0x8d, 0x05]);
        let d = i32::from_le_bytes([c.2[3], c.2[4], c.2[5], c.2[6]]) as isize;
        assert_eq!((RVA_CHANGESET_CTOR as isize + 7 + d) as usize, RVA_CHANGESET_VT);
    }

    #[test]
    fn addslot_sig_matches_site() {
        let sig = SIGS.iter().find(|x| x.0 == "ui_add_slot").unwrap();
        assert_eq!(sig.1, RVA_ADDSLOT);
        assert_eq!(&sig.2[0..10], &[0x83, 0xfd, 0x03, 0x48, 0x8b, 0x6c, 0x24, 0x38, 0x7d, 0x2d]);
        // jge rel8 0x2d from site + 10 lands on the hide exit
        assert_eq!(RVA_ADDSLOT + 10 + 0x2d, RVA_ADDSLOT_HIDE);
    }

    #[test]
    fn u3_stub_layout() {
        let s = build_u3_stub(0x1111, 0x2222, 0x3333);
        let n = s.len();
        assert_eq!(abs_target(&s, n - 28), 0x2222);
        assert_eq!(abs_target(&s, n - 14), 0x3333);
        assert_eq!(&s[n - 30..n - 28], &[0x73, 14]); // jae
        assert_eq!(&s[n - 32..n - 30], &[0x39, 0xc8]); // cmp eax,ecx
        // the cap goes into the saved rcx slot: 7 pushes, rcx was pushed second -> [rsp+0x28]
        let w = s.windows(4).position(|w| w == [0x89, 0x44, 0x24, 0x28]);
        assert!(w.is_some());
        assert!(w.unwrap() < n - 32 - RESTORE.len());
    }

    #[test]
    fn sigs_hex() {
        assert_eq!(SIGS[0].2[0..4], [0x48, 0x83, 0xec, 0x28]);
        assert_eq!(SIGS[6].2[0..3], [0x83, 0xf8, 0x03]);
        assert_eq!(RVA_ADD_CHAR_IMM - 2, 0x140d686);
        assert_eq!(SIGS[9].1, RVA_ADD_CORE);
        assert_eq!(SIGS[9].2[0..5], [0x48, 0x89, 0x5c, 0x24, 0x08]);
    }

    #[test]
    fn gate_ids() {
        GATE_N.store(0, Ordering::SeqCst);
        assert!(!gated_id(5));
        GATE[0].store(5, Ordering::SeqCst);
        GATE[1].store(9, Ordering::SeqCst);
        GATE_N.store(2, Ordering::SeqCst);
        assert!(gated_id(9) && gated_id(5) && !gated_id(7) && !gated_id(0));
        GATE_N.store(0, Ordering::SeqCst);
    }
}
