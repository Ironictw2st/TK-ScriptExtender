//! Suspend every other thread of the process while a code patch is applied, and make sure no
//! suspended thread's instruction pointer sits inside the bytes being rewritten. Raw Win32
//! toolhelp + GetThreadContext, no external crates.

use crate::log;
use core::ffi::c_void;

const TH32CS_SNAPTHREAD: u32 = 0x4;
const THREAD_SUSPEND_RESUME: u32 = 0x2;
const THREAD_GET_CONTEXT: u32 = 0x8;
const CONTEXT_CONTROL: u32 = 0x0010_0001;
const INVALID_HANDLE: usize = usize::MAX;

#[repr(C)]
struct ThreadEntry32 {
    dw_size: u32,
    cnt_usage: u32,
    th32_thread_id: u32,
    th32_owner_process_id: u32,
    tp_base_pri: i32,
    tp_delta_pri: i32,
    dw_flags: u32,
}

/// Opaque x64 CONTEXT (1232 bytes, 16-byte aligned). ContextFlags at +0x30, Rip at +0xF8.
#[repr(C, align(16))]
struct Ctx([u8; 1232]);

extern "system" {
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> *mut c_void;
    fn Thread32First(snap: *mut c_void, e: *mut ThreadEntry32) -> i32;
    fn Thread32Next(snap: *mut c_void, e: *mut ThreadEntry32) -> i32;
    fn OpenThread(access: u32, inherit: i32, tid: u32) -> *mut c_void;
    fn SuspendThread(h: *mut c_void) -> u32;
    fn ResumeThread(h: *mut c_void) -> u32;
    fn GetThreadContext(h: *mut c_void, ctx: *mut Ctx) -> i32;
    fn CloseHandle(h: *mut c_void) -> i32;
    fn GetCurrentProcessId() -> u32;
    fn GetCurrentThreadId() -> u32;
    fn Sleep(ms: u32);
    fn GetProcessHeap() -> *mut c_void;
    fn HeapLock(h: *mut c_void) -> i32;
    fn HeapUnlock(h: *mut c_void) -> i32;
}

/// Holds the process heap lock. Taken BEFORE the first SuspendThread and released after the last
/// ResumeThread: a thread frozen inside HeapAlloc would otherwise own that lock for good, and the
/// next allocation here (our own, or retour's: `enable()` allocates while it runs) never returns.
/// The lock is recursive, so this thread keeps allocating. Launch hang report, 21 Dec 2026.
struct HeapHeld(*mut c_void);

impl HeapHeld {
    fn take() -> Self {
        // SAFETY: the default process heap is always serialised and never destroyed.
        unsafe {
            let h = GetProcessHeap();
            if h.is_null() || HeapLock(h) == 0 { return HeapHeld(core::ptr::null_mut()); }
            HeapHeld(h)
        }
    }
}

impl Drop for HeapHeld {
    fn drop(&mut self) {
        if !self.0.is_null() { unsafe { HeapUnlock(self.0); } }
    }
}

/// Ids of every other thread of this process.
unsafe fn other_threads() -> Vec<u32> {
    let (pid, me) = (GetCurrentProcessId(), GetCurrentThreadId());
    let mut ids = Vec::new();
    let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
    if snap as usize == INVALID_HANDLE || snap.is_null() { return ids; }
    let mut e: ThreadEntry32 = core::mem::zeroed();
    e.dw_size = core::mem::size_of::<ThreadEntry32>() as u32;
    let mut found = Thread32First(snap, &mut e);
    while found != 0 {
        if e.th32_owner_process_id == pid && e.th32_thread_id != me { ids.push(e.th32_thread_id); }
        found = Thread32Next(snap, &mut e);
    }
    CloseHandle(snap);
    ids
}

/// Run `f` with all other threads suspended and none of them executing inside
/// `[range_start, range_start + range_len)`. Threads caught inside the range are resumed
/// briefly and re-suspended (up to a few attempts). If one never leaves it, `f` is NOT run
/// and Err is returned: patching bytes under a running instruction pointer is not safe.
/// `f` may allocate (HeapHeld) but must not log: a frozen thread can own the log's lock.
pub fn with_threads_frozen<R>(range_start: usize, range_len: usize, f: impl FnOnce() -> R) -> Result<R, String> {
    let ids = unsafe { other_threads() };
    let mut handles: Vec<*mut c_void> = Vec::with_capacity(ids.len());
    let mut stuck: Option<u32> = None;
    let heap = HeapHeld::take();
    unsafe {
        for &tid in &ids {
            let h = OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT, 0, tid);
            if h.is_null() { continue; }
            if SuspendThread(h) == u32::MAX {
                CloseHandle(h);
                continue;
            }
            handles.push(h);
            // Make sure it is not parked inside the patch range.
            let mut ok = false;
            for _ in 0..8 {
                let mut ctx = Ctx([0u8; 1232]);
                core::ptr::write_unaligned(ctx.0.as_mut_ptr().add(0x30) as *mut u32, CONTEXT_CONTROL);
                let rip = if GetThreadContext(h, &mut ctx) != 0 {
                    core::ptr::read_unaligned(ctx.0.as_ptr().add(0xF8) as *const u64) as usize
                } else {
                    0
                };
                if rip < range_start || rip >= range_start + range_len {
                    ok = true;
                    break;
                }
                ResumeThread(h);
                Sleep(1);
                SuspendThread(h);
            }
            if !ok {
                stuck = Some(tid);
                break;
            }
        }
    }
    let n = handles.len();
    let r = if stuck.is_none() { Some(f()) } else { None };
    unsafe {
        for &h in &handles {
            ResumeThread(h);
            CloseHandle(h);
        }
    }
    drop(heap);
    match (r, stuck) {
        (Some(r), _) => {
            log!("patched with {n} other thread(s) frozen");
            Ok(r)
        }
        (None, tid) => {
            let tid = tid.unwrap_or(0);
            log!("thread {tid} stuck inside patch range 0x{range_start:x}; not patching");
            Err(format!("thread {tid} stayed inside 0x{range_start:x}..+{range_len}"))
        }
    }
}

unsafe fn read16(addr: usize) -> [u8; 16] {
    core::ptr::read_unaligned(addr as *const [u8; 16])
}

/// Enable one detour the safe way and account for it: other threads frozen and out of the first
/// 16 bytes (else nothing is written), the bytes before / after recorded in the inventory
/// (status.rs, what other native mods compare against) and the hook announced to crash.rs.
/// Publish the detour's `OnceLock` BEFORE calling this: the detour runs as soon as the jump lands.
pub unsafe fn enable_detour<T: retour::Function>(name: &'static str, cfg_key: &'static str, target: usize, d: &retour::GenericDetour<T>) -> Result<(), String> {
    let before = read16(target);
    with_threads_frozen(target, 16, || d.enable())?.map_err(|e| e.to_string())?;
    crate::status::record_patch(name, cfg_key, target, before, read16(target));
    crate::crash::hook_installed(name, cfg_key, target);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    /// Threads that live in the allocator while we freeze and allocate, as retour does in enable().
    /// A deadlock cannot be unwound, so the watchdog ends the process. #[ignore]: it suspends every
    /// other thread of the test process, run it alone.
    #[test]
    #[ignore]
    fn freeze_survives_threads_inside_the_heap() {
        let stop = Arc::new(AtomicBool::new(false));
        let round = Arc::new(AtomicUsize::new(0));
        let workers: Vec<_> = (0..24usize)
            .map(|i| {
                let stop = stop.clone();
                std::thread::spawn(move || {
                    let mut keep: Vec<Vec<u8>> = Vec::new();
                    let mut n = i * 7919 + 1;
                    while !stop.load(Ordering::Relaxed) {
                        n = n.wrapping_mul(1_103_515_245).wrapping_add(12_345) & 0x7fff_ffff;
                        keep.push(vec![1u8; 16 + n % 40_000]);
                        if keep.len() > 64 { keep.swap_remove(n % 64); }
                    }
                })
            })
            .collect();
        let done = Arc::new(AtomicBool::new(false));
        let (d2, r2) = (done.clone(), round.clone());
        // a separate process: every thread in this one may be suspended for good
        let mut dog = std::process::Command::new("cmd")
            .args(["/c", &format!("ping -n 91 127.0.0.1 >nul & taskkill /f /pid {}", std::process::id())])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let t0 = std::time::Instant::now();
        for i in 0..200 {
            r2.store(i, Ordering::Relaxed);
            let v = with_threads_frozen(0x10, 16, || {
                (0..8usize).map(|k| vec![0u8; 24 << k]).collect::<Vec<_>>().len()
            });
            assert_eq!(v, Ok(8));
            if i % 50 == 0 { eprintln!("round {i} at {:?}", t0.elapsed()); }
        }
        d2.store(true, Ordering::Relaxed);
        stop.store(true, Ordering::Relaxed);
        for w in workers { w.join().unwrap(); }
        let _ = dog.kill();
        assert!(done.load(Ordering::Relaxed));
    }

    /// Cost of one freeze with 80 mostly sleeping threads (the game's shape at startup).
    #[test]
    #[ignore]
    fn freeze_cost_with_quiet_threads() {
        let stop = Arc::new(AtomicBool::new(false));
        let workers: Vec<_> = (0..80)
            .map(|_| {
                let stop = stop.clone();
                std::thread::spawn(move || while !stop.load(Ordering::Relaxed) {
                    let v = vec![1u8; 500];
                    std::thread::sleep(std::time::Duration::from_millis(1 + v[0] as u64));
                })
            })
            .collect();
        let t0 = std::time::Instant::now();
        for _ in 0..97 { with_threads_frozen(0x10, 16, || vec![0u8; 64].len()).unwrap(); }
        eprintln!("97 freezes: {:?}", t0.elapsed());
        stop.store(true, Ordering::Relaxed);
        for w in workers { w.join().unwrap(); }
    }
}
