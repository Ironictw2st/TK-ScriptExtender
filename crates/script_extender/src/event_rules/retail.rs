//! Offline only. Set TKPERF_IMAGE to the source kit's _lab/tests/image.bin.
//! Run `cargo test -p script_extender --lib event_rules::retail::offline_hooks -- --ignored --test-threads=1`.
//! No game process or installation files are modified. The private image
//! remains mapped for the lifetime of the test process, like the detours.

use super::tests::{key, row};
use super::*;
use core::ffi::c_void;
use core::mem::transmute;
use core::ptr::{copy_nonoverlapping, null_mut};

extern "system" {
    fn VirtualAlloc(p: *mut c_void, n: usize, kind: u32, prot: u32) -> *mut c_void;
    fn VirtualProtect(p: *mut c_void, n: usize, prot: u32, old: *mut u32) -> i32;
    fn FlushInstructionCache(process: *mut c_void, p: *const c_void, n: usize) -> i32;
    fn GetCurrentProcess() -> *mut c_void;
}

// As in tkperf/tests/retail_query.hpp, avoid using the game allocator.
unsafe extern "C" fn copy_key(dest: *mut u8, src: *const u8) {
    copy_nonoverlapping(src, dest, 16);
}
unsafe extern "C" fn ignore_release(_: usize) {}

unsafe fn image() -> usize {
    let path = std::env::var_os("TKPERF_IMAGE").expect("set TKPERF_IMAGE to _lab/tests/image.bin");
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(bytes.len(), 0x4835e00);
    let digest = crate::companion::sha256(&bytes).unwrap();
    let hex: String = digest.iter().map(|v| format!("{v:02x}")).collect();
    assert_eq!(
        hex,
        "9e405eb7bcd58c607d6dd44351abb913747913b19eb857ea27ea40a7409a88cf"
    );
    let ptr = VirtualAlloc(null_mut(), bytes.len(), 0x3000, 0x04);
    assert!(!ptr.is_null());
    let base = ptr as usize;
    copy_nonoverlapping(bytes.as_ptr(), ptr.cast(), bytes.len());
    for (rva, dest) in [
        (0x662cf0, copy_key as *const () as usize),
        (0x359160, ignore_release as *const () as usize),
    ] {
        let mut jump = [0x48u8, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xe0];
        jump[2..10].copy_from_slice(&dest.to_le_bytes());
        copy_nonoverlapping(jump.as_ptr(), (base + rva) as *mut u8, jump.len());
    }
    // A conflict in any writer must refuse the entire set before the first edit.
    let conflict = (base + APPEND) as *mut u8;
    *conflict ^= 1;
    assert!(!install(base));
    assert!(HOOKS.get().is_none());
    *conflict ^= 1;
    assert_ne!(VirtualProtect(ptr, bytes.len(), 0x20, &mut 0), 0);
    assert_ne!(
        FlushInstructionCache(GetCurrentProcess(), ptr, bytes.len()),
        0
    );
    base
}

#[test]
#[ignore = "requires a local, verified 1.7.2.0 tkperf fixture"]
fn offline_hooks() {
    let _guard = TEST_LOCK.lock().unwrap();
    unsafe {
        let base = image();
        let deny: unsafe extern "C" fn(usize, usize, usize) -> u8 = transmute(base + 0x164b540);
        let deny_global: unsafe extern "C" fn(usize, usize) -> u8 = transmute(base + 0x15c50d0);
        let direct: Lookup = transmute(base + LOOKUP);
        const UNIT: &[u8] = b"3k_main_unit_water_mounted_archers";
        let mut rows: Vec<_> = (0..1600).map(|_| row(b"wu", b"other", 0)).collect();
        rows[1598] = row(b"wei", b"", 1);
        rows[1599] = row(b"wei", UNIT, 0);
        let mut manager = [0usize; 0x198 / 8];
        manager[0x188 / 8] = rows.len() | (rows.len() << 32);
        manager[0x190 / 8] = rows.as_ptr() as usize;
        let m = manager.as_ptr() as usize;
        let mut record = [0u8; 24];
        record[8..].copy_from_slice(&key(b"wei", false).0);
        let mut faction = [0usize; 0xbf8 / 8];
        faction[0xbf0 / 8] = record.as_ptr() as usize;
        let f = faction.as_ptr() as usize;
        let unit = key(UNIT, true);
        let u = &unit as *const _ as usize;
        let unit_record = [0usize, u];
        let r = unit_record.as_ptr() as usize;
        // Retail originals, then the same calls through the actual trampoline
        // while inactive, both verified Win64 return sites, and a third caller.
        assert_eq!(deny(m, r, f), 1);
        assert_eq!(deny_global(m, f), 0);
        assert_eq!(direct(u, f, m + 0x188), 0);
        assert!(install(base));
        assert_eq!(deny(m, r, f), 1);
        assert_eq!(deny_global(m, f), 0);
        assert!(session(true));
        let indexed = || STATE.read().unwrap().as_ref().unwrap().vector == m + 0x188;
        assert_eq!(direct(u, f, m + 0x188), 0);
        assert!(!indexed());
        assert_eq!(deny(m, r, f), 1);
        assert!(indexed());
        rows[1599].flag = 1;
        assert_eq!(deny(m, r, f), 0);
        assert_eq!(direct(u, f, m + 0x188), 1);
        assert!(session(true));
        assert_eq!(deny_global(m, f), 0);
        assert!(indexed());
        assert!(!session(false));
        assert_eq!(deny(m, r, f), 0);
        assert_eq!(deny_global(m, f), 0);
    }
}
