# Changelog

## Unreleased

### Single-player campaign performance

- Added two opt-in settings for the Steam 1.7.2.0 build. `campaign_ai_perf=1` speeds up route
  searches, zone-of-control updates, plan scoring and task filtering. `campaign_event_rules=1`
  speeds up event-based unit restriction checks. Both default to off and enter the multiplayer
  version lock. The optimizations activate only after the first campaign tick confirms single player.
- Added `se.query.campaign_performance()` to report which groups activated. See the
  [configuration and testing notes](docs/SCRIPTING.md#single-player-campaign-performance).

## 0.50.0-beta.3 (candidate, 13 Dec 2026; = 0.50.0-beta.2 + Forest Born + own-retinue grants)

Multiplayer players must use the same version and the same settings: the attribute switches are part of the MP sync tag.

### Unit attributes (battle)

- **Forest Born** replaces Mountain Born (cfg `attr_forest_born`, default on; `=0` turns it off): a unit with it gains
  no fatigue in forest. The old `attr_mountain_born` switch is gone.
- New grant filter `retinue:<n>` = the n-th general's own retinue (0-based, the army's retinue order), so a mod can
  give a general's retinue an attribute when he is not the commander. `retinue` stays the commander's retinue.
  190E uses it for Xu Chu's Oathbound.
- New grant filter `unit:<key>` = only the battle units with that land unit key (any army a grant binds to), so a mod
  can give an attribute to chosen unit types by script. 190E uses it for Forest Born on three Shanyue units.

### Effect bundles

- `se.frontend.effect_bundle_define(bundle_key, effects)`: rewrites an existing effect bundle record on the
  new-campaign screen (no campaign needed), e.g. a faction leader's bundle, so the screen lists the new effects.
  Session only. `se_effect_bundle_info / define / restore` accept a nil faction for this (the global database).
  `se.frontend.has("frontend_bundles")` tells whether it is available.

### Other

- The reinforcement natives log their registration only when the hooks are installed.
- Optional companion DLLs (cfg `companions = name.dll:sha256, ...`): a native add-on next to the script extender is
  loaded only when the cfg names it with its exact SHA-256 and it exports `se_companion_init`; anything else is logged
  and skipped. A companion can register Lua natives (campaign and battle) and feeds its settings into the MP sync tag,
  so players with different companions never share a lobby. With no `companions` line nothing changes.

## 0.50.0-beta.2 (11 Dec 2026; pre-release = 0.49.2 + victory points + reinforcement timing + effect gating + captain slot + captain upgrades + attributes)

Victory points, reinforcement timing and effect gating were tested in game on 10-11 Dec (final smoke, DLL md5 69acbc42).
The captain slot, captain upgrades and attributes were tested by their owners on 11 Dec; the full combined test runs on this build. Game build 1.7.2.0 (Steam and Epic). Multiplayer players
must use the same version and the same settings: the new switches are part of the MP sync tag.

### Victory points for unwalled settlements (cfg `victory_points`, default on; 0 = vanilla)

- A siege of a settlement without walls now has a victory point: the town point gets the engine's own victory flag, so the
  normal victory bar shows on the HUD.
- The attacker wins by holding the point for 5 minutes of battle time. The defender's ticket bar is the countdown.
- A contested point pauses the countdown; losing the point resets it.
- Walled sieges and field battles are unchanged. At the battle time limit the vanilla result stands (the holder does not
  win at the time limit).

### Reinforcement timing and entry point (cfg `battle_reinforcement_drag`, default on; 0 = no hooks)

- New natives that let a mod set when and where reinforcements arrive: move an army's entry point and set its delay
  (`se_reinf_plan`), and scale the ambush delay by per-force modifiers (`se_reinf_set_force_mods`). Read-only probe
  `se_reinf_queues`. The battle-safe natives are also registered in battle scripts.
- Passive unless a script calls them. Single player only (190E never calls them in MP).
- 190 Expanded uses them for its reinforcement timers: 30 s plus a delay for dragging the entry point, the engine's own
  delay for ambushes, the fastest arrival for armies that share an entry, and a 100 m margin from the map corner.
- `se_reinf_sides(mode)`: when a drag moves the entry point to another side of the map, mode 1 turns the unit line to
  the new edge and mode 3 also turns the walk-in zone, so units march onto the field instead of standing on the edge.
  Mode 0 (default) keeps the old behaviour; a move back to the first side restores the engine's values. 190E uses mode 3.

### Captain slot (cfg `captain_retinue`; only for factions a mod gates in)

- `se_captain_gate_set(faction keys)`: armies of the listed factions can hold a 4th retinue group, and that 4th group can
  only be a captain (mercenary) retinue: 3 generals + 1 captain, 28 units. A 4th general is refused on every add path.
- The AI's own army planner sees the raised cap for gated factions, so the AI fills the slot by its own decisions.
- The army panel shows the + (add group) button on a gated army until it has 4 groups; other armies keep the vanilla 3.
- The Characters tab and the general-appoint list no longer offer a 4th general to a gated army with 3 generals:
  CONFIRM is greyed out before any gold or deployment is spent. The captain recruit from Retinue Deployment still fills
  the 4th group.
- Fix: no crash when a general dies while an army with 4 groups is selected (army panel).
- Fix: Swap on a general of a full gated army (3 generals, with or without the captain) no longer crashes and
  replaces the general as expected (charged once).
- Fix: the Swap list on a full gated army (1 general + 3 captains) lists characters again: the replacement check now
  counts 4 groups on a gated army.
- Single player only: the native has no MP check of its own; 190E sets the gate only in single player (in MP it sets
  an empty list, so every army keeps 3 groups).

### Captain upgrades

- `se_slot_set_unit` / `se.modify.slot_unit`: swaps the unit in a captain retinue's slot in place, so a captain can move
  up a tier and keep its retinue (and every bundle on it).

### Unit attributes (battle)

- Mods can give units new attributes through unit_attributes data:
  - **Steady Ranks** (on): no morale loss from routing allies.
  - **Expendable** (on, ported from Alex Zhao's mod with permission): its rout doesn't shake nearby friends.
  - **Oathbound** (on): granted in battle by a mod (`se_attr_force_grant`), e.g. 190E gives Xu Chu's retinue Oathbound.
  - **Mountain Born**: OFF by default (`attr_mountain_born=1` is for testing only).
- Each has its own switch (`attr_*=0` turns it off).
- Battle grants: a grant reaches the right army on its own (auto-bind, tested 11 Dec 8:20 PM) and can target the whole
  army (`all`), only the commander's own retinue (`retinue`, tested 8:24 PM), or a unit class (tested 9:32 PM through
  its effect; class names: inf_mel, inf_spr, inf_pik, inf_mis, com, cav_shk, cav_mel, cav_mis, chariot).
- `se_attr_ready(filter [, key])` is now true for `all`, `retinue` and class filters when that attribute is on, so a
  mod can safely swap an old campaign effect for the battle attribute. Mods should keep gating on it.
- Test-only read natives `se_attr_classfind` / `se_attr_classscan` stay in (read-only, need the probe switch).

### For modders: effect gating

- `se_ceo_fx_add` takes a drop list, so a CEO can remove or replace effects (vanilla allow-list of 16 keys).
- `effect_bundle_swap` swaps an effect bundle for an SE-only version. Mods can show SE-only effects only when the SE is
  loaded (docs/SCRIPTING.md).

## 0.49.2 (29 Nov 2026; = 0.49.1 + creator node-icon fix)

Tested in game on 29 Nov (190E creator test builds with the test DLL 4fe26f76, the same code).

### Character creator (single player)

- Custom item icons: `se_ceo_node_icon_set` / `se.modify.ceo_node_icon` now find the CEO node record from the CEO object's own
  active node (instance->vfunc[1], as ceo_effects does; key at +0, `ceo_nodes_title_<key>` at +0x28, icon at +0x48) instead of a
  heap walk. On live saves 0.49.1's walk hit its 600 000-record cap before the pool mount/armour nodes, so those custom items kept
  the placeholder icon; now 7 of 7 pool icons set. The bounded walk stays as a fallback. The 0.6 to 0.7 s walk on first use is gone.
- New read-only `se_ceo_node_probe(q_ceo, key)` to check the node layout.

## 0.49.1 (28 Nov 2026; = 0.49.0 + guard/siege-leave + creatorhub v4.9)

Run in game through the 190E creator test builds of 27-28 Nov (hub targets 1-10). The siege_leave crash path itself
was not reproduced in those runs.

### Character creator: library, skill trees, per-item CEOs (single player)

- Library kinds: `careers`, `items`, `skilltrees`, `collections` beside `characters` / `factions`
  (`se.frontend.library_list / read / save / delete(kind, id)`), plus export/import of one entry or a whole kind to
  `%APPDATA%\The Creative Assembly\ThreeKingdoms\190E_exports\` (fixed folder; no file picker).
- Custom skill trees: `SLOTS` 64 -> 100 (needs data with `190e_custom_skillset_1..100`). New
  `se_custom_skill_tree_usage()` -> used, total.
- `se_item_raw` and mode-paired equipment variants (the variant mode is a pointer at +0x60), so a custom weapon gets the
  same hero/general variant rows as its look item.
- `se_ceo_icon_probe(char, cqi, needle, max, depth)`: read-only, bounded walk from a character's CEO container.
- `se_ceo_node_icon_set(char, cqi, key, icon)` / `se.modify.ceo_node_icon`: sets the card icon of a CEO node. Only keys
  containing `190e_custom_`. Found through the node's parent pointer array, cached per session; re-checked before
  each write (the field must be empty or a `.png`).
- `se_loc_set` text limit 120 -> 600 characters.

### Engine guards

- Engine guard `siege_leave` (switch `guard_siege_leave`, default on): when an army leaves a siege whose target is gone
  (FUN_141b0c930 reads the siege target with no NULL check, crash exe+0x1b0c94a NULL+0xc8 on end turn, thread 1574902985094463502),
  a first vectored handler returns from the function through its own epilogue with 0. No caller uses the return value.
  The stale siege link is left as it is.
- Engine guard `battle_reader` (switch `guard_battle_reader`, OPT-IN, default off): the battle-load reader FUN_140390220 with a NULL
  source (exe+0x3902e1, the deeper variant of the 0.49.0 `battle_building` race, thread 1573188305544290447) returns 0 and
  releases its critical section. Opt-in because the result goes into a file-view object (+0x10) that other code reads
  directly, and not every reader could be traced.
- se_engine_guards_info: `siege_leave`, `siege_leave_hits`, `battle_reader`, `battle_reader_hits`.

## 0.49.0 (23 Nov 2026; = 0.48.1 + feat/battle-fixes + feat/creator (creator.29) + guard/uiexpr-aca + guard/mods-line + feat/secli-cv)

### Developer tools (off by default)

- `se.cv.eval(expr, opts)` (cfg `dev_cv_eval`, default 0): evaluates a context expression (the `.twui.xml` / dev Context Viewer
  language) against `CcoCampaignRoot` with the engine's own compiler, viewer closed. Returns values, contexts and lists
  (`{type, id, name}` rows, text-replacement names resolved) or the engine's error text. Read-only by refusal: anything but a
  known getter is refused (the engine runs command members while it evaluates). `docs/SCRIPTING.md` §4f.
- `se.dev.complete_tech(faction, tech)` / `se.dev.tech_state` (cfg `dev_complete_tech`, default 0, in the version lock):
  completes a technology or reform through the engine's own research tick, so `ResearchCompleted` fires; works on locked and
  hidden reforms. Single player only. For testing reform trees, since CA compiled the dev research cheats out. §4g.

### Engine guards

- Engine guard `ui_expr` (switch `guard_ui_expr`, default on): the CCO expression evaluator step (exe+0x577bb0) treats a context or function
  object whose vtable is outside the exe image as NULL, so it takes the engine's own NULL path instead of calling through freed memory.
  Covers the frontend CTD exe+0x577ca0 (19 Nov) and the campaign CTD exe+0x577c3f (18 Nov). A freed block re-used by another exe object is not detected.
- Engine guard `battle_building` (switch `guard_battle_building`, default on): a first vectored handler skips the two faulting loads at
  exe+0xaca803 / 0xaca808 (battle-map building setup reading a definition another loader fiber freed). The skipped block only writes a
  building's destruction level, so the building keeps its default. Lowers the battle-load CTD rate; it does not fix the race (0x3902e1 is not covered).
- se_engine_guards_info: `ui_expr`, `ui_expr_hits`, `battle_building`, `battle_building_hits`.

### Long mod lists

- **Long mod lists no longer crash 16 s after launch** (engine guard `mods_line`, cfg `guard_mods_line`, default 1):
  - The game's crash-report line (`CRASH_REPORT::set_mods`, exe+0x3a7320) is copied into a 1024-byte buffer with no
    length check. At 1856 characters or more of regular mod pack names it overwrites the root Lua state pointer, and
    the game crashes at exe+0x75d0d6.
  - First thing at injection, and after any later `set_mods` call, the SE resets that slot to 0 when it holds text,
    so the game builds its Lua state itself. It also cuts the report line at 1023 characters.
  - Both addresses are read back from the code that uses them; any other build or layout is left alone.
  - Engine flags the text also overwrote are not restored, so dropping some mod packs is still the real fix. TK Mod
    Manager warns from 1824 characters.
  - `se_mods_line_info()` reports it.

### Battle fixes

- **Battle fixes** by Alex Zhao, with technical help from Wyccc, rebuilt inside the script extender with his
  permission. There is one switch per fix (cfg key, default 1, all in the version lock), and the 190E MCT page
  can turn each one off from the next battle:
  - `battle_elephant_gate`: elephants attack gates.
  - `battle_shieldwall_hold`: shield and spear walls no longer drop after melee.
  - `battle_shieldwall_width`: walls up to 60 men wide.
  - `battle_charge_hold`: a wall keeps formation through a charge and halts to re-form.
  - `battle_turtle_missile_block`: circle, hollow square and square block missiles from every side.
  - `battle_turtle_flank_immunity`: no flank or rear morale penalty in those formations.
  - `battle_cantabrian`: a wider Cantabrian circle (distance 30, radius 32).
  - `battle_ranged_melee_targets`: archers on fire-at-will keep shooting enemies in melee with friendlies.
  - `battle_ranged_spread_targets`: missiles spread across the target unit. Its random state restarts at every
    battle load, so multiplayer peers stay in step.
  - Coexistence: if Alex Zhao's own DLLs are already loaded, the SE leaves that fix to them and logs why.
    Please unsubscribe from the Workshop originals; they are included here.
  - `se.diag.battle_fixes()` reports each fix's state and counters; `se.modify.battle_fixes{...}` switches the
    fixes at run time (never during a battle).

### Character and faction creator

- **Character and faction creator natives** (190E "Create your Character / Faction"; single player only,
  refused in multiplayer; `docs/SCRIPTING.md` §3.23):
  - characters: `se.modify.character_name_part` (the engine's own custom-name command, saved),
    `character_art_set` (art set by key; portrait + campaign model live, saved by key),
    `character_age` (birth year, saved), `character_skill_tree` (rebuild from any node set with the
    engine builder, saved by key);
  - custom skill trees: `se.frontend.define_custom_skill_tree` (64 slots, SE-owned allocation, a slot in
    use is never redefined); a detour on the skill tree builder writes the chosen skills before any
    tree is built (cfg `creator_skill_trees`, in the version lock);
  - player portraits: `se.frontend.list_custom_portraits` / `install_custom_portrait` (one PNG scaled
    into a full character art folder as loose files in the user maps folder; 64 slots, never overwritten);
  - factions: `se.modify.faction_name`, `faction_flag`, `faction_colours` (campaign + battle) and
    `faction_cosmetics_clear`; a detour on the faction cosmetics refresh keeps registered values through
    the engine's recomputes (cfg `creator_cosmetics`; cosmetic, not in the version lock);
  - items: `se.modify.loc_text` (only `190e_custom_` keys), `custom_item_look`;
  - `se.creator.reapply(config)`: one first-tick call for everything that is not saved by the engine;
  - `se.frontend.available / version / has(feature)` work in the main menu.
- **Faction colours based on Alex Zhao's Faction Color Editor** (Workshop 3839399323, used with
  permission): its DLL functions are now SE natives, so 190E ships no separate DLL.
- Native registration into Lua states is keyed on a registry marker instead of a list that stopped
  after 16 states (coroutines counted as states; a reused state address skipped a new VM).

## 0.48.1 (unreleased; branch fix/guards-1112, test builds 0.48.1-test.N)

- **Two more engine crash guards** in `engine_crash_guards`, plus one experimental guard that is off by default; each
  has its own switch (all in the version lock):
  - `move_faction` (cfg `guard_move_faction`): `modify_character:move_to_faction_and_make_recruited(key)` on a character in a
    recruitment pool with a faction key that is not in the campaign crashed the game (exe+0x17c60d0; 5 identical reports from
    one player on 0.48.0, the 3-5 Nov End Turn reports). The engine routine (FUN_1415ec970) checks the faction for the court
    move only and then uses it in the pool branch. A stub at exe+0x15ec9a8 sends a missing faction to the routine's own exit:
    the move does nothing. A known key moves exactly as before.
  - `cco_list_walk` (cfg `guard_cco_list_walk`): a UI list getter (FUN_142f99bf0) walking an engine list that was unlinked
    while the UI refreshed, early end turns (exe+0x1c254d4; 2 player reports, seen in-house 5 and 8 Nov). Stubs at the loop
    entry (exe+0x2f99c2b) and bottom (exe+0x2f99d50) end the walk on the function's own exits when a node is NULL, below
    0x10000, misaligned or not a user address: the panel gets the entries read so far. A freed node that still looks like a
    valid pointer is not caught.
  - `garrison_holder` (cfg `guard_garrison_holder`, **opt-in, default 0**): applying a battle result (Delegate, or the
    end of a fought battle) abandoned a region with no owner or a dead owner and crashed while removing its garrison
    (exe+0x1a70740; 7 identical reports from one player on 0.48.0, siege of San Pass). FUN_141778690 detaches the unit and
    calls FUN_141464f10 on its force, which picks a new holder for the force and then uses it without a check. A stub at
    exe+0x1464f56, right after the holder is picked, sends a force without a holder to the function's exit; with a holder
    it runs exactly as before. Reproduced natively in game without the player's save (holder link cleared at that point
    under a debugger: same fault, same stack). **Not a fix yet**: with the guard on, the same forced case crashed about
    10 s later at exe+0x149f150 (a reader that expects every force to have a holder), so it stays off until the
    underlying state is handled. 3 AI turns with the guard on: 0 hits, no change in normal play.
  - `se.diag.engine_guards()` gains `move_faction`, `move_faction_hits`, `cco_list_walk`, `cco_list_walk_hits`,
    `garrison_holder`, `garrison_holder_hits`;
    `se.diag.engine_guards_selftest()` checks the move jump and calls the list getter on test objects (NULL head stopped,
    empty list unchanged) and, when it is on, the garrison jump + stub bytes. A guard switched off in the cfg (or
    not opted in) is reported as `off (cfg)`, not as a failure.
  - Unit tests: site pins, jump layout, and execution tests that run all three stubs on every path.

## 0.48.0 (stable, 2026-11-11)

Stable release of everything since 0.46.0: the 0.47.0-beta.1 to beta.3 pre-releases plus the following (built and
game-tested as 0.47.0-beta.4; only the version number changed for 0.48.0).

- **Smarter campaign AI (AI factions only; settings in the 190E "AI Campaign" MCT tab).** The AI's own scores are nudged,
  never replaced, so its choices stay its own:
  - Equipment: items go to the character they suit (role, element, ranged abilities such as Warning Shot or volleys).
    A named item (e.g. Huang Zhong's bow) stays with its owner: anyone else values it at the minimum.
  - Court posts: posts go to characters with the matching skills.
  - Skills: the skill-pick nudge is in but OFF by default (slider 100): a same-save test showed no role-fit gain yet.
  - New Lua natives `se_db_rec_dump`, `se_db_rec_set_i32`, `se_db_rec_restore_all`: read / change loaded DB records
    (the AI Campaign tab uses them for the AI's construction budget; the original values come back when the tab is off).
  - Verified in game: equipment fit (Liu Biao keeps his hands off the bow), the construction budget (40 % doubled the AI
    provinces that build in a 5-turn test), and 30 AI turns clean with all nudges at x1.5.
- Engine crash guards (below) were merged from fix/ui-uaf-phase-guards.

### Engine crash guards

- **Three more engine crash guards** in `engine_crash_guards`:
  - `clear_selection`: clicking a court seat whose court-screen selection list was already freed (exe+0x55b7e0, mod-manager report
    "Clicked on court tab"; same site as a "loading into a save" report). The detour on ClearSelection (exe+0x55b770) skips a list
    that has no vtable in the exe, an impossible count or an unreadable array.
  - `phase_record`: a battle unit's ability-phase walk reading a phase record that is no longer mapped (exe+0x2326aa4, sandbox battle,
    general starting to rout). The stub clears that list entry's record and continues on the engine's own NULL path.
  - `payload_walk`: the event UI's payload list (CcoCampaignPayloadInfo, FUN_1419f2370) walking a freed payload container
    (exe+0x19f23c2 / 0x19f23cd: "closing start of turn notifications" reports, and the 190E Emishi turn 1->2 hang/crash). The
    detour skips the walk when the container, its count (at most 0x400), its array or any payload (readable, vtable in the exe)
    is implausible, so the message shows no payload list instead of crashing. **It cannot stop a hang** when the freed
    container still holds a plausible count and plausible entries, and it is not the Emishi fix: that is the data fix to
    EVD C099's CREATE_AUTOMATIC_DIPLOMACY_DEAL payloads (190E, in progress).
  - `se.diag.engine_guards()` gains `clear_selection`, `clear_selection_hits`, `phase_record`, `phase_record_hits`,
    `payload_walk`, `payload_walk_hits`.
  - Unit tests: decision tests, stub layout, and an execution test that runs the phase stub on both paths. NOT run in game.

## 0.47.0-beta.3 (pre-release; content of 0.47.0-beta.2 plus the following)

- **AI armies now assault settlements they are sitting outside** (single player; cfg `siege_force_assault`, on by
  default, in the version lock). At each AI faction's turn start, an army that has besieged for at least one turn
  assaults when the odds are good: unwalled settlements from 1.5x, walled ones only from 6x raw strength and with
  finished siege equipment (otherwise it queues a ram). It may still wait a turn: 25 % at 1.5-3x, 10 % at 3-6x,
  2.5 % from 6x (a fixed roll from turn, army and target, the same on reload). A stance that blocks attacks is reset
  to the default stance first. Human factions are never touched; multiplayer campaigns skip it (not yet verified in
  lockstep). Counters: `se.diag.siege()`; Lua `se.siege.*`.
- **Battle crash guards**: null checks for the unchecked `weak_ptr.lock()` in the battle effect/audio handle updater
  (exe+0x26a3e68, exe+0x26a47ea and siblings), added to `engine_crash_guards` (`weak_lock`).
- **Engine crash guards** (cfg `engine_crash_guards`, on): four null guards for crashes seen in mod-manager reports
  (inactive string, CEO owner, text font, building browser).
- **CAI null guard** (cfg `cai_null_guard`, on): null checks on three AI call sites.
- **Faster battle instance transform** (cfg `battle_xform_fast`, on): bit-identical, unrolled routine
  (`se.diag.sepatches`).
- The experimental `siege_odds_gate` (odds-scaled AI assault roll) is now opt-in and off by default: its first
  version crashed on the first AI turn.
- **Credit: Sleeping Rowlet**, whose packs (`z_ngc_cai_null_guard.pack`, `z_ngc_battle_crash_fix.pack`) gave the
  ideas for the CAI null guard and the battle transform (own code).

Tested 6 Nov 2026 on 190E (user's mod stack): all 60 patches installed, 3 AI turns without a crash, a forced assault
captured Shangdang, battle transform 10,791 calls with 0 fallbacks.

## 0.46.0-siege.5 (branch feat/siege-assault, not released)

- **AI siege assault** (cfg `siege_force_assault`, default on, in the version lock): at an AI
  faction's turn start, besieging armies assault when the odds are good: unwalled from 1.5x,
  walled from 6x raw strength with finished siege equipment (otherwise a ram is queued); wait
  chance 25 % / 10 % / 2.5 % by odds band, deterministic roll; a blocking stance is reset to
  DEFAULT. Single player only for now. Natives `se_siege_assault`, `se_siege_equipment`;
  Lua `se.siege.*`; counters in `se.diag.siege()`. Tested 5 Nov 2026: Wang Kuang took
  Shangdang by assault; Dong Zhuo at walled Chang'an (3.8x) correctly left alone.
- `siege_odds_gate` (0.46.0-siege.1) is now opt-in: its stub crashed on the first AI turn
  (writes into an execute-read page). Do not enable until fixed.
