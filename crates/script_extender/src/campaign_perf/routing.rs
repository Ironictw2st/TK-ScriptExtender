//! Campaign pathfinding and zone-of-control helpers, ported from tkperf/campaign/routing.c.
//! Only the verified callers may use these layouts. All mutable state belongs to the
//! current search. The engine still handles bridges, discovery, reopening and tie scores.

use core::arch::x86_64::*;
use core::mem::{offset_of, size_of, transmute};
use core::sync::atomic::{AtomicUsize, Ordering};

static BASE: AtomicUsize = AtomicUsize::new(0);

/// The relay numbers in the site table select these entries in order. The main
/// module stays at the same address across campaign resets.
pub(super) fn targets(base: usize) -> [usize; 9] {
    let _ = BASE.compare_exchange(0, base, Ordering::Relaxed, Ordering::Relaxed);
    [
        expand::<0x13d3de0, 0x1402d90, 24, false, false> as *const () as usize, // point
        expand::<0x13d37a0, 0x1402810, 16, false, false> as *const () as usize,
        expand::<0x1832a20, 0x184aa80, 24, false, false> as *const () as usize, // refine
        expand::<0x1832320, 0x184a460, 16, false, false> as *const () as usize,
        expand::<0x13d4420, 0x14034b0, 16, true, false> as *const () as usize, // area
        expand::<0x1b54370, 0x1b749e0, 16, true, true> as *const () as usize,  // budgeted area
        take16 as *const () as usize,
        adjust::<true> as *const () as usize,
        adjust::<false> as *const () as usize,
    ]
}

#[repr(C)]
struct PathVec<T> {
    capacity: u32,
    count: u32,
    items: *mut T,
}

#[repr(C)]
struct Expansion {
    map: *mut u8,
    current: *mut u8,
    active: *mut PathVec<u32>,
    marks: *mut PathVec<u16>,
    nodes: *mut PathVec<u8>,
    goal: *mut u32,
    generation: u16,
}

#[repr(C)]
struct Search {
    map: *mut u8,
    active: PathVec<u32>,
    marks: PathVec<u16>,
    nodes: PathVec<u8>,
}

#[repr(C)]
struct Hex {
    edges: [u8; 6],
    meta: u16,
}

const _: () = {
    assert!(offset_of!(Expansion, generation) == 0x30);
    assert!(offset_of!(Search, nodes) == 0x28);
    assert!(size_of::<Hex>() == 8);
};

/// Return the first matching queue position, or n. Only load complete SSE2
/// groups within the live prefix, even when spare capacity follows it.
#[inline(always)]
unsafe fn locate(ids: *const u32, n: usize, key: u32) -> usize {
    let hit = _mm_set1_epi32(key as i32);
    let mut i = 0;
    while n - i >= 4 {
        let lanes = _mm_loadu_si128(ids.add(i).cast());
        let mask = _mm_movemask_ps(_mm_castsi128_ps(_mm_cmpeq_epi32(lanes, hit)));
        if mask != 0 {
            return i + mask.trailing_zeros() as usize;
        }
        i += 4;
    }
    while i < n && *ids.add(i) != key {
        i += 1;
    }
    i
}

type Expand = unsafe extern "C" fn(*mut u8, u32, *mut u8);
type Relax = unsafe extern "C" fn(*mut u8, u32, u32);
type Push24 = unsafe extern "C" fn(*mut u32, isize, isize, *mut u32, *mut PathVec<u8>);
type Push16 = unsafe extern "C" fn(*mut u32, *mut u32, *mut PathVec<u8>);

unsafe extern "C" fn expand<
    const ORIGINAL: usize,
    const RELAX: usize,
    const STRIDE: usize,
    const AREA: bool,
    const LIMITED: bool,
>(
    map: *mut u8,
    x: u32,
    arg: *mut u8,
) {
    let base = BASE.load(Ordering::Relaxed);
    let cell = (*map.add(0x118).cast::<*const Hex>()).add(x as usize);
    if (*cell).meta & 0xf000 == 0x5000 {
        let bridge: Expand = transmute(base + ORIGINAL);
        return bridge(map, x, arg);
    }

    let s = arg.add(if LIMITED { 8 } else { 0 }).cast::<Expansion>();
    let g = if AREA { 0 } else { 4 };
    let cost = *(*s).current.add(g).cast::<u32>();
    let budget = if LIMITED {
        *arg.cast::<u32>()
    } else {
        u32::MAX
    };
    let pass = *map.add(0x8bc);
    let generation = (*s).generation;
    let tags = (*(*s).marks).items;
    let nodes = (*(*s).nodes).items;
    let delta = map.add(0x878 + (x as usize & 1) * 24).cast::<u32>();
    let relax: Relax = transmute(base + RELAX);
    for j in 0..6 {
        let edge = (*cell).edges[j];
        if edge & pass != pass {
            continue;
        }
        // Negative map offsets and overflowing costs both wrap as unsigned 32-bit values.
        let id = x.wrapping_add(*delta.add(j));
        let step = *map.add(0x478 + 4 * edge as usize).cast::<u32>();
        let next = cost.wrapping_add(step);
        if next > budget {
            continue;
        }
        let tag = *tags.add(id as usize);
        if tag & 0xfffc == generation {
            let dest = nodes.add(id as usize * STRIDE);
            let old = *dest.add(g).cast::<u32>();
            if old <= next {
                continue; // Equal cost keeps the first predecessor.
            }
            if tag & 3 == 1 {
                // A previous insertion can relocate this array. Find the live ID
                // before changing anything, so a miss can still use stock relax.
                let queue = (*s).active;
                let ids = (*queue).items;
                let n = (*queue).count as usize;
                let pos = locate(ids, n, id);
                if pos < n {
                    *dest.add(g).cast::<u32>() = next;
                    if !AREA {
                        let f = dest.cast::<u32>();
                        *f = (*f).wrapping_add(next.wrapping_sub(old));
                    }
                    *dest.add(STRIDE - 8).cast::<*mut u8>() = (*s).current;
                    if STRIDE == 24 {
                        if pos != 0 {
                            let push: Push24 = transmute(base + 0x13c2850);
                            let mut item = id;
                            push(ids, pos as isize, 0, &mut item, (*s).nodes);
                        }
                    } else {
                        let push: Push16 = transmute(base + 0x13de360);
                        push(ids, ids.add(pos + 1), (*s).nodes);
                    }
                    continue;
                }
            }
        }
        relax(arg, id, step);
    }
}

/// Pop a nonempty integer heap. Preserve stock tie ordering and put the old
/// root in the last slot. The caller owns the count decrement.
unsafe extern "C" fn take16(search: *mut Search) -> u32 {
    let ids = (*search).active.items;
    let nodes = (*search).nodes.items;
    let priority = |id: u32| *nodes.add(id as usize * 16).cast::<u32>();
    let n = (*search).active.count as usize - 1;
    let root = *ids;
    if n == 0 {
        return root;
    }
    let last = *ids.add(n);
    *ids.add(n) = root;
    let mut pos = 0;
    let stop = (n - 1) >> 1;
    while pos < stop {
        let left = 2 * pos + 1;
        let right_wins = priority(*ids.add(left)) >= priority(*ids.add(left + 1));
        let child = left + right_wins as usize;
        *ids.add(pos) = *ids.add(child);
        pos = child;
    }
    if pos == stop && n & 1 == 0 {
        *ids.add(pos) = *ids.add(n - 1);
        pos = n - 1;
    }
    while pos != 0 {
        let parent = (pos - 1) >> 1;
        if priority(last) >= priority(*ids.add(parent)) {
            break;
        }
        *ids.add(pos) = *ids.add(parent);
        pos = parent;
    }
    *ids.add(pos) = last;
    root
}

/// The counter is one packed integer, including carries between bytes. Only the
/// zero comparison is bytewise, before an increment or after a decrement.
#[inline(always)]
unsafe fn update_edges<const ADD: bool>(counter: *mut u64, mask: u64) -> u64 {
    let before = *counter;
    *counter = if ADD {
        before.wrapping_add(mask)
    } else {
        before.wrapping_sub(mask)
    };
    let test = if ADD { before } else { *counter };
    let zero = _mm_cmpeq_epi8(_mm_cvtsi64_si128(test as i64), _mm_setzero_si128());
    _mm_cvtsi128_si64(zero) as u64 & mask
}

unsafe extern "C" fn adjust<const ADD: bool>(entry: *mut u8) -> u64 {
    let masks = (BASE.load(Ordering::Relaxed) + 0x3495ce0) as *const u64;
    let mask = *masks.add(*entry.add(4) as usize);
    update_edges::<ADD>(*entry.add(8).cast::<*mut u64>(), mask)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locate_uses_first_match_and_only_live_slots() {
        let ids = [1, 2, 3, 4, 5, 6, 3, 8, 9, 10, 11, 12, u32::MAX];
        for n in 0..=ids.len() {
            for &key in &ids {
                let expected = ids[..n].iter().position(|&v| v == key).unwrap_or(n);
                assert_eq!(unsafe { locate(ids.as_ptr(), n, key) }, expected);
            }
        }
    }

    #[test]
    fn heap_ties_favor_right_child_and_existing_parent() {
        let mut nodes = [[0u32; 4]; 5];
        let mut ids = [0, 1, 2, 3, 4];
        let mut search: Search = unsafe { core::mem::zeroed() };
        search.active.items = ids.as_mut_ptr();
        search.nodes.items = nodes.as_mut_ptr().cast();
        search.active.count = 5;
        assert_eq!(unsafe { take16(&mut search) }, 0);
        assert_eq!(ids, [2, 1, 4, 3, 0]);
        assert_eq!(search.active.count, 5);
        search.active.count = 1;
        assert_eq!(unsafe { take16(&mut search) }, 2);
    }

    #[test]
    fn packed_control_carries_and_reports_zero_transitions() {
        let mut counter = 0xff;
        unsafe {
            assert_eq!(update_edges::<true>(&mut counter, 0x101), 0x100);
            assert_eq!(counter, 0x200);
            assert_eq!(update_edges::<false>(&mut counter, 0x101), 0x100);
            assert_eq!(counter, 0xff);
        }
    }
}
