//! Campaign-boundary transactions for the verified tkperf windows. Prepare all
//! storage and relays before suspending threads. No allocator or logger inside
//! the transaction. Only restore bytes still owned by this DLL.

use super::{routing, sites, Change, Guard, Site};
use crate::{engineguard, freeze};
use core::{ffi::c_void, ptr, slice};

const PAGE: usize = 0x1000;
const RX: u32 = 0x20;
const RWX: u32 = 0x40;
const CONFLICT: i32 = -3;
const PROTECT: i32 = -5;
const WRITE: i32 = -6;
const RESTORE: i32 = -7;
const ROLLBACK: i32 = -8;

extern "system" {
    fn GetModuleHandleExW(flags: u32, address: *const u16, module: *mut *mut c_void) -> i32;
    fn VirtualProtect(addr: *mut c_void, n: usize, perm: u32, old: *mut u32) -> i32;
    fn VirtualFree(addr: *mut c_void, n: usize, kind: u32) -> i32;
    fn GetCurrentProcess() -> *mut c_void;
    fn FlushInstructionCache(process: *mut c_void, addr: *const c_void, n: usize) -> i32;
}

unsafe fn flush(addr: usize, len: usize) -> bool {
    FlushInstructionCache(GetCurrentProcess(), addr as *const _, len) != 0
}

/// Narrower than the main extender's gate. These sites are for Steam 1.7.2.0 only.
/// The host already resolved the PE image and checked that the headers are readable.
pub(super) unsafe fn retail(base: usize) -> bool {
    let word = |at: usize| ptr::read_unaligned(at as *const u16);
    let dword = |at: usize| ptr::read_unaligned(at as *const u32);
    if base == 0 || word(base) != 0x5a4d {
        return false;
    }
    let nt = base + dword(base + 0x3c) as usize;
    let opt = nt + 24;
    dword(nt) == 0x4550
        && word(nt + 4) == 0x8664
        && word(opt) == 0x20b
        && dword(nt + 8) == 0x69ce4c84
        && dword(opt + 56) == 0x4836000
        && dword(opt + 4) == 0x323e800
        && dword(opt + 64) == 0x40a94b3
}

/// Pin once. A reset removes the redirects but never releases an address to
/// which a suspended caller may still return.
unsafe fn relays(base: usize) -> Option<usize> {
    let targets = routing::targets(base);
    let mut module = ptr::null_mut();
    // GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN
    if GetModuleHandleExW(5, targets[0] as *const u16, &mut module) == 0 {
        return None;
    }
    let page = engineguard::alloc_near(base + sites::BASE[0].rva)?;
    for (i, target) in targets.into_iter().enumerate() {
        let p = (page + 16 * i) as *mut u8;
        // jmp [rip+0] followed by the absolute destination. No register clobbers.
        ptr::copy_nonoverlapping(b"\xff\x25\0\0\0\0".as_ptr(), p, 6);
        ptr::write_unaligned(p.add(6).cast::<usize>(), target);
    }
    if VirtualProtect(page as *mut _, PAGE, RX, &mut 0) == 0 || !flush(page, PAGE) {
        VirtualFree(page as *mut _, 0, 0x8000);
        return None;
    }
    Some(page)
}

struct Edit {
    addr: usize,
    stock: &'static [u8],
    active: Vec<u8>,
}

impl Edit {
    fn bytes(&self, on: bool) -> &[u8] {
        if on {
            &self.active
        } else {
            self.stock
        }
    }
}

struct Group {
    edits: Vec<Edit>,
    guards: &'static [Guard],
    pages: Vec<(usize, u32)>,
    owned: bool,
}

impl Group {
    fn new(base: usize, page: usize, sites: &[Site], guards: &'static [Guard]) -> Option<Self> {
        let mut edits = Vec::with_capacity(sites.len());
        let mut pages = Vec::new();
        for site in sites {
            let addr = base + site.rva;
            let start = addr & !(PAGE - 1);
            if addr + site.stock.len() > start + PAGE {
                return None;
            }
            if !pages.contains(&(start, 0)) {
                pages.push((start, 0));
            }
            let active = match site.change {
                Change::Bytes(data) => data.to_vec(),
                Change::Call(n) => {
                    let rel = i32::try_from((page + 16 * n) as i64 - (addr + 5) as i64).ok()?;
                    let mut call = vec![0xe8];
                    call.extend_from_slice(&rel.to_le_bytes());
                    call
                }
            };
            if active.len() != site.stock.len() {
                return None;
            }
            edits.push(Edit {
                addr,
                stock: site.stock,
                active,
            });
        }
        Some(Self {
            edits,
            guards,
            pages,
            owned: false,
        })
    }

    unsafe fn matches(&self, on: bool) -> bool {
        self.edits.iter().all(|e| {
            engineguard::readable(e.addr, e.stock.len())
                && slice::from_raw_parts(e.addr as *const u8, e.stock.len()) == e.bytes(on)
        })
    }

    unsafe fn guarded(&self, base: usize, on: bool) -> bool {
        self.guards.iter().all(|g| {
            let addr = base + g.rva;
            if !engineguard::readable(addr, g.len) {
                return false;
            }
            let bytes = slice::from_raw_parts(addr as *const u8, g.len);
            // Task spans have fixed active hashes. For ASLR-dependent relays,
            // normalize the validated windows back to stock before hashing.
            let mut hash = 0xcbf29ce484222325u64;
            let mut feed = |data: &[u8]| {
                for &b in data {
                    hash = (hash ^ u64::from(b)).wrapping_mul(0x100000001b3);
                }
            };
            let mut pos = 0;
            if on && g.active.is_none() {
                for e in &self.edits {
                    if (addr..addr + g.len).contains(&e.addr) {
                        let offset = e.addr - addr;
                        feed(&bytes[pos..offset]);
                        feed(e.stock);
                        pos = offset + e.stock.len();
                    }
                }
            }
            feed(&bytes[pos..]);
            hash == if on {
                g.active.unwrap_or(g.stock)
            } else {
                g.stock
            }
        })
    }

    // All pages are writable, all sites matched, and competing threads are paused.
    unsafe fn write(&self, on: bool) -> bool {
        for e in &self.edits {
            let data = e.bytes(on);
            ptr::copy_nonoverlapping(data.as_ptr(), e.addr as *mut u8, data.len());
        }
        let mut ok = true;
        for &(addr, _) in &self.pages {
            ok &= flush(addr, PAGE);
        }
        ok && self.matches(on)
    }

    unsafe fn switch(&mut self, base: usize, requested: bool) -> i32 {
        if !requested && !self.owned {
            return 0;
        }
        // Never split a loop by overwriting some of a conflicting set of windows.
        if !self.matches(self.owned) {
            return CONFLICT;
        }
        // A foreign edit *outside* our windows must never prevent a clean reset.
        let on = requested && self.guarded(base, self.owned);
        let mut code = if on == requested { on as i32 } else { CONFLICT };
        if self.owned == on {
            return code;
        }

        let mut opened = 0;
        for (addr, old) in &mut self.pages {
            if VirtualProtect(*addr as *mut _, PAGE, RWX, old) == 0 {
                code = PROTECT;
                break;
            }
            opened += 1;
        }
        if opened == self.pages.len() {
            if !self.matches(self.owned) || (on && !self.guarded(base, false)) {
                code = CONFLICT;
            } else if self.write(on) && (!on || self.guarded(base, true)) {
                self.owned = on;
            } else {
                let restored = self.write(false);
                self.owned = !self.matches(false);
                code = if restored { WRITE } else { ROLLBACK };
            }
        }
        for &(addr, old) in self.pages[..opened].iter().rev() {
            if VirtualProtect(addr as *mut _, PAGE, old, &mut 0) == 0
                && VirtualProtect(addr as *mut _, PAGE, old, &mut 0) == 0
            {
                code = RESTORE;
            }
        }
        code
    }
}

pub(super) struct Patches {
    base: usize,
    main: Group,
    tasks: Group,
}

impl Patches {
    pub(super) unsafe fn new(base: usize) -> Option<Self> {
        if !retail(base) {
            return None;
        }
        let page = relays(base)?;
        Some(Self {
            base,
            main: Group::new(base, page, sites::BASE, sites::BASE_GUARDS)?,
            tasks: Group::new(base, page, sites::TASKS, sites::TASK_GUARDS)?,
        })
    }

    /// Return separate base and task statuses, compatible with the source kit.
    pub(super) unsafe fn switch(&mut self, on: bool) -> (i32, i32) {
        if !retail(self.base) {
            return (-2, -2);
        }
        if !on && !self.main.owned && !self.tasks.owned {
            return (0, 0);
        }
        let base = self.base;
        let busy = |rip: usize| {
            let rva = rip.wrapping_sub(base);
            sites::BASE_GUARDS
                .iter()
                .chain(sites::TASK_GUARDS)
                .any(|g| rva.wrapping_sub(g.rva) < g.len)
        };
        freeze::with_idle_code(busy, || {
            if on {
                let main = self.main.switch(self.base, true);
                let tasks = self.tasks.switch(self.base, main == 1);
                (main, tasks)
            } else {
                let tasks = self.tasks.switch(self.base, false);
                let main = self.main.switch(self.base, false);
                (if main == 0 && tasks < 0 { tasks } else { main }, tasks)
            }
        })
        .unwrap_or((-1, -1))
    }

    pub(super) fn active_windows(&self) -> impl Iterator<Item = (usize, &[u8], &[u8])> {
        [&self.main, &self.tasks]
            .into_iter()
            .filter(|group| group.owned)
            .flat_map(|group| group.edits.iter())
            .map(|e| (e.addr, e.stock, e.active.as_slice()))
    }
}
