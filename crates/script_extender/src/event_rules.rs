//! Campaign event-restricted unit checks (the tkperf recruitment example).
//! This is separate from permcache: these are live faction/unit overrides, not
//! the recruiter's requirement map. No cached key pointers or permission flags.
//! The engine's setter only appends keys or changes a flag in place. Mods that
//! reorder rows or rewrite keys outside the hooks must leave this option off.

use crate::log;
use retour::GenericDetour;
use std::cell::Cell;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, RwLock};

const LOOKUP: usize = 0x15e4900;
const SET: usize = 0x161c030;
const APPEND: usize = 0x1611330;
const DESTROY: usize = 0x1560110;
const UNIT_CALLERS: [usize; 2] = [0x15c50fe, 0x164b55d];
const KEY: &str = "campaign_event_rules";

// The full 1.7.2.0 signature set supplied with the callbacks. Check *before*
// permcache installs its own detours on 0x18f2080 and 0x1931e10.
const SIGNATURES: &[(usize, usize, u32)] = &[
    (0x1a5c200, 0x11, 0xe10ef6bb),
    (0x194a190, 0x49, 0x96bfaf24),
    (0x19343a8, 0xb, 0x9827c733),
    (0x1934050, 0x47, 0x8a35696f),
    (0x19f2bf0, 0x5f, 0xdfc6bdf1),
    (0x19f3090, 0xa5, 0xf0888bc6),
    (0x19f2d70, 0xac, 0x25e5bed9),
    (0xba3b50, 0x34, 0xdc44b075),
    (0x18d6b90, 0x93, 0x45b7bc68),
    (0x18d6af0, 0x93, 0xf3ac3798),
    (0x18f2080, 0x801, 0x561ea5fe),
    (0x193b620, 0x29b, 0x2c47f2a1),
    (0x1945560, 0x7d, 0x56b9e08f),
    (0x1931e10, 0x500, 0x5466c4ab),
    (LOOKUP, 0x263, 0xdf745508),
    (0x1532d20, 0x103, 0xe19b0ce5),
    (0x19bb830, 0x37, 0x2dfd8911),
    (0x674190, 0x2e, 0xae29b048),
    (0x668cd0, 0x27, 0x0cdc70bc),
    (0x2b8d8f0, 0x45, 0x767a9d00),
    (SET, 0x315, 0x2c2c907d),
    (APPEND, 0x120, 0x15c9c1cf),
    (DESTROY, 0x175, 0x9e107b38),
    (0x15c50dc, 0x22, 0xcdd0d207),
    (0x164b544, 0x19, 0xbe98891a),
];

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

// CA::String. An inline key ends in a tag 0x80 | length. A heap key
// has a u32 length at +0 and a pointer at +8. Empty keys may have no data.
#[repr(transparent)]
struct Key([u8; 16]);

impl Key {
    // SAFETY: Keys are borrowed from live records for the duration of a
    // single query. External string buffers have the same lifetime.
    fn bytes(&self) -> &[u8] {
        if self.0[15] >> 4 == 8 {
            return &self.0[..(self.0[15] & 15) as usize];
        }
        let len = u32::from_le_bytes(self.0[..4].try_into().unwrap()) as usize;
        if len == 0 {
            return &[];
        }
        let p = usize::from_le_bytes(self.0[8..].try_into().unwrap());
        unsafe { core::slice::from_raw_parts(p as *const u8, len) }
    }
}

#[repr(C)]
struct Row {
    faction: Key,
    unit: Key,
    _tooltip: Key,
    flag: u8,
    _pad: [u8; 7],
}

#[repr(C)]
struct Rules {
    _capacity: u32,
    count: u32,
    data: *const Row,
}

impl Rules {
    // The caller must hold the event lock while borrowing the row storage.
    unsafe fn rows(&self) -> &[Row] {
        if self.count == 0 {
            return &[];
        }
        core::slice::from_raw_parts(self.data, self.count as usize)
    }
}

/// Same precedence as the four native first-match searches. A later
/// duplicate never overrides the first hit at that level.
fn scan(rows: &[Row], faction: &[u8], unit: &[u8]) -> u8 {
    let mut answer = 1;
    let mut best = 0;
    for row in rows {
        let u = row.unit.bytes();
        if !u.is_empty() && u != unit {
            continue;
        }
        let f = row.faction.bytes();
        if !f.is_empty() && f != faction {
            continue;
        }
        let rank = 1 + 2 * (!f.is_empty() as u8) + (!u.is_empty() as u8);
        if rank > best {
            answer = row.flag;
            best = rank;
            if rank == 4 {
                break;
            }
        }
    }
    answer
}

#[derive(Default)]
struct Index {
    vector: usize,
    data: usize,
    count: usize,
    // One-based row numbers, zero for an unused slot. At most half full.
    slots: Vec<u32>,
    global: u32,
    faction_default: bool,
    unit_default: bool,
}

impl Index {
    fn matches(&self, vector: usize, rows: &[Row]) -> bool {
        self.vector == vector && self.data == rows.as_ptr() as usize && self.count == rows.len()
    }

    fn discard(&mut self, vector: usize) {
        if self.vector == vector {
            *self = Self::default();
        }
    }

    fn locate(&self, rows: &[Row], faction: &[u8], unit: &[u8]) -> usize {
        let mut hash = DefaultHasher::new();
        (faction, unit).hash(&mut hash);
        let mask = self.slots.len() - 1;
        let mut slot = hash.finish() as usize & mask;
        while self.slots[slot] != 0 {
            let row = &rows[self.slots[slot] as usize - 1];
            if row.faction.bytes() == faction && row.unit.bytes() == unit {
                break;
            }
            slot = (slot + 1) & mask;
        }
        slot
    }

    fn update(&mut self, vector: usize, rows: &[Row]) -> bool {
        let data = rows.as_ptr() as usize;
        let required = (rows.len() * 2).next_power_of_two();
        let grow = required > self.slots.len();
        if grow {
            if self
                .slots
                .try_reserve_exact(required - self.slots.len())
                .is_err()
            {
                return false;
            }
            self.slots.resize(required, 0);
        }
        if grow || vector != self.vector || data != self.data || rows.len() < self.count {
            self.slots.fill(0);
            self.global = 0;
            self.faction_default = false;
            self.unit_default = false;
            self.count = 0;
        }
        for (i, row) in rows.iter().enumerate().skip(self.count) {
            let (f, u) = (row.faction.bytes(), row.unit.bytes());
            if f.is_empty() && u.is_empty() {
                if self.global == 0 {
                    self.global = i as u32 + 1;
                }
                continue;
            }
            self.faction_default |= u.is_empty();
            self.unit_default |= f.is_empty();
            let slot = self.locate(rows, f, u);
            if self.slots[slot] == 0 {
                self.slots[slot] = i as u32 + 1;
            }
        }
        self.vector = vector;
        self.data = data;
        self.count = rows.len();
        true
    }

    fn query(&self, rows: &[Row], faction: &[u8], unit: &[u8]) -> u8 {
        let find = |f: &[u8], u: &[u8]| self.slots[self.locate(rows, f, u)];
        let mut hit = 0;
        if !faction.is_empty() {
            if !unit.is_empty() {
                hit = find(faction, unit);
            }
            if hit == 0 && self.faction_default {
                hit = find(faction, &[]);
            }
        }
        if hit == 0 && self.unit_default && !unit.is_empty() {
            hit = find(&[], unit);
        }
        if hit == 0 {
            hit = self.global;
        }
        if hit == 0 {
            1
        } else {
            rows[hit as usize - 1].flag
        }
    }
}

type Lookup = unsafe extern "C" fn(usize, usize, usize) -> u8;
type Set = unsafe extern "C" fn(usize, usize, u8, usize, usize);
type Append = unsafe extern "C" fn(usize, usize);
type Destroy = unsafe extern "C" fn(usize);

struct Hooks {
    base: usize,
    lookup: GenericDetour<Lookup>,
    set: GenericDetour<Set>,
    append: GenericDetour<Append>,
    destroy: GenericDetour<Destroy>,
}

static HOOKS: OnceLock<Hooks> = OnceLock::new();
// None outside a confirmed single-player campaign. A reset drops all slots.
static STATE: RwLock<Option<Index>> = RwLock::new(None);
static ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Copy, Clone, PartialEq)]
enum Writer {
    Idle,
    Busy,
    Reentered,
}

thread_local! {
    static WRITER: Cell<Writer> = const { Cell::new(Writer::Idle) };
}

pub fn session(on: bool) -> bool {
    let Ok(mut state) = STATE.write() else {
        return false;
    };
    let active = on && HOOKS.get().is_some_and(|h| h.lookup.is_enabled());
    *state = active.then(Index::default);
    ACTIVE.store(active, Ordering::Release);
    active
}

// Win64 passes three parameters in RCX/RDX/R8. Capture the actual game
// return address as a fourth parameter before the compiler creates a frame.
#[unsafe(naked)]
unsafe extern "C" fn lookup_entry(_: usize, _: usize, _: usize) -> u8 {
    core::arch::naked_asm!("mov r9, [rsp]", "jmp {}", sym lookup);
}

fn indexable(caller_rva: usize, count: usize) -> bool {
    UNIT_CALLERS.contains(&caller_rva) && (24..=1 << 20).contains(&count)
}

unsafe fn check(unit: usize, faction: usize, vector: usize, caller: usize) -> Option<u8> {
    if !ACTIVE.load(Ordering::Acquire) || WRITER.get() != Writer::Idle {
        return None;
    }
    let state = STATE.read().ok()?;
    let index = state.as_ref()?;
    let rows = (*(vector as *const Rules)).rows();
    if rows.is_empty() {
        return Some(1);
    }
    let unit = (*(unit as *const Key)).bytes();
    let record = if faction == 0 {
        0
    } else {
        *((faction + 0xbf0) as *const usize)
    };
    let faction = if record == 0 {
        &[][..]
    } else {
        (*((record + 8) as *const Key)).bytes()
    };
    if !indexable(caller, rows.len()) {
        return Some(scan(rows, faction, unit));
    }
    if index.matches(vector, rows) {
        return Some(index.query(rows, faction, unit));
    }
    drop(state);

    let mut state = STATE.write().ok()?;
    let index = state.as_mut()?;
    // A write may have moved or resized the vector between locks.
    let rows = (*(vector as *const Rules)).rows();
    if !indexable(caller, rows.len())
        || (!index.matches(vector, rows) && !index.update(vector, rows))
    {
        return Some(scan(rows, faction, unit));
    }
    Some(index.query(rows, faction, unit))
}

unsafe extern "C" fn lookup(unit: usize, faction: usize, vector: usize, caller: usize) -> u8 {
    let hooks = HOOKS.get().unwrap();
    check(unit, faction, vector, caller.wrapping_sub(hooks.base))
        .unwrap_or_else(|| hooks.lookup.call(unit, faction, vector))
}

// The verified setter and load-append have no calls to each other or to
// lookup. Still allow a nested callback from a different native mod. Never
// take a non-recursive writer lock twice, and invalidate after a nested edit.
fn write_rule(reload: Option<usize>, original: impl FnOnce()) {
    if !ACTIVE.load(Ordering::Acquire) {
        return original();
    }
    if WRITER.get() != Writer::Idle {
        WRITER.set(Writer::Reentered);
        return original();
    }
    let mut state = STATE.write().unwrap();
    if let (Some(index), Some(vector)) = (state.as_mut(), reload) {
        index.discard(vector);
    }
    WRITER.set(Writer::Busy);
    original();
    if WRITER.replace(Writer::Idle) == Writer::Reentered {
        if let Some(index) = state.as_mut() {
            *index = Index::default();
        }
    }
}

unsafe extern "C" fn set(faction: usize, unit: usize, flag: u8, vector: usize, tooltip: usize) {
    // No rebuild for an unlock. Read flags under the same lock. Appends
    // made by the setter are noticed by the count/data check.
    write_rule(None, || {
        HOOKS
            .get()
            .unwrap()
            .set
            .call(faction, unit, flag, vector, tooltip)
    });
}

unsafe extern "C" fn append(vector: usize, row: usize) {
    write_rule(Some(vector), || {
        HOOKS.get().unwrap().append.call(vector, row)
    });
}

fn destroy_rules(vector: usize, original: impl FnOnce()) {
    // Teardown can call back into the query, so it must not hold the lock.
    // Clear both before and after in case that query rebuilt the index.
    write_rule(Some(vector), || {});
    original();
    write_rule(Some(vector), || {});
}

unsafe extern "C" fn destroy(manager: usize) {
    destroy_rules(manager + 0x188, || {
        HOOKS.get().unwrap().destroy.call(manager)
    });
}

unsafe fn prepare(base: usize) -> retour::Result<Hooks> {
    use core::mem::transmute;
    Ok(Hooks {
        base,
        set: GenericDetour::new(transmute::<usize, Set>(base + SET), set as Set)?,
        append: GenericDetour::new(transmute::<usize, Append>(base + APPEND), append as Append)?,
        destroy: GenericDetour::new(
            transmute::<usize, Destroy>(base + DESTROY),
            destroy as Destroy,
        )?,
        lookup: GenericDetour::new(
            transmute::<usize, Lookup>(base + LOOKUP),
            lookup_entry as Lookup,
        )?,
    })
}

/// The bootstrap has checked the game build and image size. Publish all
/// trampolines first and enable lookup last. A partial install can only
/// forward calls to the engine, never serve an untracked index.
pub fn install(base: usize) -> bool {
    unsafe {
        for &(rva, size, expected) in SIGNATURES {
            if !crate::engineguard::readable(base + rva, size) {
                log!("{KEY}: unreadable code at exe+0x{rva:x}, keeping stock checks");
                return false;
            }
            let code = core::slice::from_raw_parts((base + rva) as *const u8, size);
            if crc32(code) != expected {
                log!("{KEY}: signature mismatch at exe+0x{rva:x}, keeping stock checks");
                return false;
            }
        }
        let h = match prepare(base) {
            Ok(h) => h,
            Err(e) => {
                log!("{KEY}: could not prepare hooks: {e}");
                return false;
            }
        };
        if HOOKS.set(h).is_err() {
            return false;
        }
        let h = HOOKS.get().unwrap();
        use crate::freeze::enable_detour;
        let result = enable_detour("event_rule_set", KEY, base + SET, &h.set)
            .and_then(|_| enable_detour("event_rule_load", KEY, base + APPEND, &h.append))
            .and_then(|_| enable_detour("event_rule_destroy", KEY, base + DESTROY, &h.destroy))
            .and_then(|_| enable_detour("event_rule_lookup", KEY, base + LOOKUP, &h.lookup));
        if let Err(e) = result {
            log!("{KEY}: install failed, keeping stock checks: {e}");
            return false;
        }
    }
    true
}

#[cfg(test)]
mod retail;

#[cfg(test)]
static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn key(bytes: &'static [u8], heap: bool) -> Key {
        let mut key = Key([0; 16]);
        if !heap && bytes.len() < 15 {
            key.0[..bytes.len()].copy_from_slice(bytes);
            key.0[15] = 0x80 | bytes.len() as u8;
        } else {
            key.0[..4].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
            key.0[8..].copy_from_slice(&(bytes.as_ptr() as usize).to_le_bytes());
        }
        key
    }

    pub(super) fn row(faction: &'static [u8], unit: &'static [u8], flag: u8) -> Row {
        Row {
            faction: key(faction, flag & 1 != 0),
            unit: key(unit, flag & 2 != 0),
            _tooltip: Key([0; 16]),
            flag,
            _pad: [0; 7],
        }
    }

    #[test]
    fn retail_layout_and_caller_limits() {
        assert_eq!(core::mem::size_of::<Row>(), 0x38);
        assert_eq!(core::mem::offset_of!(Row, flag), 0x30);
        assert_eq!(core::mem::size_of::<Rules>(), 16);
        assert_eq!(crc32(b"123456789"), 0xcbf43926);
        for caller in UNIT_CALLERS {
            assert!(!indexable(caller, 23));
            assert!(indexable(caller, 24));
            assert!(indexable(caller, 1 << 20));
            assert!(!indexable(caller, (1 << 20) + 1));
            assert!(!indexable(caller - 1, 24));
        }
    }

    #[test]
    fn first_hit_at_each_level_and_live_mutations() {
        let mut rows = Vec::with_capacity(40);
        rows.extend([
            row(b"", b"", 1),
            row(b"", b"bow", 2),
            row(b"wei", b"", 3),
            row(b"wei", b"bow", 0),
            row(b"wei", b"bow", 1),
        ]);
        rows.resize_with(24, || row(b"", b"", 0));
        let mut index = Index::default();
        assert!(index.update(7, &rows));
        assert_eq!(index.query(&rows, b"wei", b"bow"), 0);
        assert_eq!(index.query(&rows, b"wei", b"other"), 3);
        assert_eq!(index.query(&rows, b"other", b"bow"), 2);
        assert_eq!(index.query(&rows, b"other", b"other"), 1);
        rows[3].flag = 1;
        assert_eq!(index.query(&rows, b"wei", b"bow"), 1);
        rows.push(row(b"wu", b"bow", 0));
        assert!(!index.matches(7, &rows));
        assert!(index.update(7, &rows));
        assert_eq!(index.query(&rows, b"wu", b"bow"), 0);
        let moved: Vec<_> = (0..24).map(|_| row(b"wu", b"bow", 3)).collect();
        assert!(!index.matches(7, &moved));
        assert!(index.update(7, &moved));
        assert_eq!(index.query(&moved, b"wu", b"bow"), 3);
        index.discard(7);
        assert!(!index.matches(7, &moved));
        rows[3] = row(b"wei", b"spear", 0);
        assert!(index.update(7, &rows));
        assert_eq!(index.query(&rows, b"wei", b"spear"), 0);
        assert!(index.update(7, &rows[..3]));
        assert_eq!(index.query(&rows[..3], b"wei", b"spear"), 3);
    }

    #[test]
    fn load_nested_write_and_reentrant_destruction() {
        let _guard = TEST_LOCK.lock().unwrap();
        let mut rows: Vec<_> = (0..24).map(|_| row(b"", b"bow", 0)).collect();
        let rules = Rules {
            _capacity: 24,
            count: 24,
            data: rows.as_ptr(),
        };
        let vector = &rules as *const _ as usize;
        let unit = key(b"bow", false);
        let check_bow = || unsafe { check(&unit as *const _ as usize, 0, vector, UNIT_CALLERS[0]) };
        let cached = || STATE.read().unwrap().as_ref().unwrap().vector == vector;
        assert_eq!(check_bow(), None);
        *STATE.write().unwrap() = Some(Index::default());
        ACTIVE.store(true, Ordering::Release);
        assert_eq!(check_bow(), Some(0));
        assert!(cached());
        write_rule(Some(vector), || rows[0] = row(b"", b"spear", 1));
        assert!(!cached());
        assert_eq!(check_bow(), Some(0));
        write_rule(None, || {
            assert_eq!(check_bow(), None);
            write_rule(Some(vector), || rows[1] = row(b"", b"bow", 1));
        });
        assert!(!cached());
        assert_eq!(check_bow(), Some(1));
        destroy_rules(vector, || {
            assert!(!cached());
            assert_eq!(check_bow(), Some(1));
            assert!(cached());
        });
        assert!(!cached());
        assert!(!session(false));
        assert_eq!(check_bow(), None);
    }

    #[test]
    fn compare_both_paths_with_four_stock_searches() {
        let keys: &[&[u8]] = &[
            b"",
            b"a",
            b"b",
            b"short",
            b"a\0b",
            b"0123456789abcd",
            b"0123456789abcde",
            b"3k_main_faction_cao_cao",
            b"3k_main_unit_water_mounted_archers",
            b"other_unit",
        ];
        let mut seed = 0x3a425u32;
        let mut random = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as usize
        };
        for i in 1..=3000 {
            let rows: Vec<_> = (0..random() % 140)
                .map(|_| row(keys[random() % 10], keys[random() % 10], random() as u8))
                .collect();
            let mut index = Index::default();
            assert!(index.update(i, &rows));
            for &f in keys {
                for &u in keys {
                    let mut expected = 1;
                    for (faction, unit) in [(&[][..], &[][..]), (&[][..], u), (f, &[][..]), (f, u)]
                    {
                        if let Some(found) = rows
                            .iter()
                            .find(|r| r.faction.bytes() == faction && r.unit.bytes() == unit)
                        {
                            expected = found.flag;
                        }
                    }
                    assert_eq!(scan(&rows, f, u), expected);
                    assert_eq!(index.query(&rows, f, u), expected);
                }
            }
        }
    }
}
