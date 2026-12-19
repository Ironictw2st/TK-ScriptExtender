//! Opt-in Steam 1.7.2.0 port of TW3K_Perf_Source. Keep the planner and existing
//! permission/list caches independent. Only a confirmed single-player first tick
//! can activate these groups. There is no public Lua setter.

mod patch;
mod routing;
mod sites;

use crate::{build, event_rules, log, lua, lua::LuaState};
use patch::Patches;
use std::sync::{Mutex, OnceLock};

enum Change {
    Bytes(&'static [u8]),
    Call(usize),
}

struct Site {
    rva: usize,
    stock: &'static [u8],
    change: Change,
}

struct Guard {
    rva: usize,
    len: usize,
    stock: u64,
    active: Option<u64>,
}

const AI: &str = "campaign_ai_perf";
const RULES: &str = "campaign_event_rules";

pub fn settings() -> [(&'static str, bool); 2] {
    static CONFIG: OnceLock<[(&str, bool); 2]> = OnceLock::new();
    *CONFIG.get_or_init(|| [AI, RULES].map(|k| (k, build::config_value(k).as_deref() == Some("1"))))
}

struct Session {
    patches: Option<Patches>,
    rules_ready: bool,
    // 0 off, 1 active, negative refusal. Keep installation failures visible on reset.
    initial: [i32; 3],
    current: [i32; 3],
}

static SESSION: OnceLock<Mutex<Session>> = OnceLock::new();

pub fn install(base: usize) {
    let [(_, ai), (_, rules)] = settings();
    if !ai && !rules {
        return;
    }
    let retail = unsafe { patch::retail(base) };
    let patches = if ai && retail {
        unsafe { Patches::new(base) }
    } else {
        None
    };
    let rules_ready = rules && retail && event_rules::install(base);
    let failure = if retail { -4 } else { -2 };
    let initial = [
        if ai && patches.is_none() { failure } else { 0 },
        0,
        if rules && !rules_ready { failure } else { 0 },
    ];
    log!("campaign performance: Steam 1.7.2.0={retail}, AI prepared={}, event rules prepared={rules_ready}, status={initial:?}", patches.is_some());
    let _ = SESSION.set(Mutex::new(Session {
        patches,
        rules_ready,
        initial,
        current: initial,
    }));
}

impl Session {
    unsafe fn switch(&mut self, on: bool) -> bool {
        let mut result = self.initial;
        if self.rules_ready {
            result[2] = event_rules::session(on) as i32;
            if on && result[2] != 1 {
                result[2] = -4;
            }
        }
        if let Some(patches) = &mut self.patches {
            (result[0], result[1]) = patches.switch(on);
            if result[..2] != self.current[..2] {
                crate::status::session_patches(AI, patches.active_windows());
                crate::status::write_inventory();
            }
        }
        self.current = result;
        log!(
            "campaign performance: single_player={on} base={} tasks={} event_rules={}",
            result[0],
            result[1],
            result[2]
        );
        // A failed reset may leave owned instructions in place. Never re-arm in that case.
        let reset_failed = !on && self.patches.is_some() && result[..2] != [0, 0];
        if reset_failed {
            log!("campaign performance: RESET FAILED, restart the game before continuing or joining multiplayer");
        }
        !reset_failed
    }
}

unsafe extern "C" fn transition(l: *mut LuaState) -> i32 {
    let (Some(api), Some(state)) = (lua::api(), SESSION.get()) else {
        return 0;
    };
    let on = (api.type_)(l, 1) == 1 && (api.toboolean)(l, 1) != 0;
    let ok = state.lock().is_ok_and(|mut s| s.switch(on));
    (api.pushboolean)(l, ok as i32);
    1
}

pub unsafe extern "C" fn status(l: *mut LuaState) -> i32 {
    let Some(api) = lua::api() else { return 0 };
    let values = SESSION
        .get()
        .map_or([0; 3], |s| s.lock().map_or([-1; 3], |g| g.current));
    for v in values {
        (api.pushinteger)(l, v as isize);
    }
    3
}

/// Frontend and campaign scripts can use separate globals within a shared VM.
/// Bind once per globals table, even if the main API's registry marker is already set.
pub unsafe fn bind(l: *mut LuaState) {
    if SESSION.get().is_none() {
        return;
    }
    let Some(api) = lua::api() else { return };
    (api.pushvalue)(l, lua::LUA_GLOBALSINDEX);
    let globals = (api.topointer)(l, -1) as usize;
    (api.settop)(l, -2);
    let key = format!("__se_campaign_perf_{globals:x}\0");
    (api.getfield)(l, lua::LUA_REGISTRYINDEX, key.as_ptr().cast());
    let bound = (api.toboolean)(l, -1) != 0;
    (api.settop)(l, -2);
    if bound {
        return;
    }
    let src = include_str!("../../lua/campaign_perf.lua");
    match lua::run_chunk_with_callback(l, "se_campaign_perf", src, Some(transition)) {
        Ok(()) => {
            (api.pushboolean)(l, 1);
            (api.setfield)(l, lua::LUA_REGISTRYINDEX, key.as_ptr().cast());
        }
        Err(e) => log!("campaign performance: listener failed: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn site_table_invariants() {
        assert_eq!((sites::BASE.len(), sites::TASKS.len()), (54, 21));
        assert!(sites::BASE.windows(2).all(|w| w[0].rva < w[1].rva));
        let mut windows = Vec::new();
        let mut relays = [0; 9];
        for (sites, guards) in [
            (sites::BASE, sites::BASE_GUARDS),
            (sites::TASKS, sites::TASK_GUARDS),
        ] {
            for site in sites {
                let begin = site.rva;
                let end = begin + site.stock.len();
                assert!(begin < end && begin / 4096 == (end - 1) / 4096);
                assert!(windows.iter().all(|&(a, b)| end <= a || begin >= b));
                windows.push((begin, end));
                assert_eq!(
                    guards
                        .iter()
                        .filter(|g| g.rva <= begin && end <= g.rva + g.len)
                        .count(),
                    1
                );
                match site.change {
                    Change::Call(n) => {
                        assert_eq!((site.stock[0], site.stock.len()), (0xe8, 5));
                        relays[n] += 1;
                    }
                    Change::Bytes(b) => assert_eq!(b.len(), site.stock.len()),
                }
            }
        }
        assert_eq!(relays, [1, 1, 1, 1, 6, 4, 12, 2, 2]);
    }
}
