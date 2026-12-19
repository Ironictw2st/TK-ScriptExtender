-- Lua 5.1, run from crates/script_extender. Exercise the embedded chunks in
-- fresh globals, in the order used by the DLL. No game process required.
local function fixture(mode, late, mp, reset_ok)
    local env = setmetatable({}, { __index = _G })
    env._G = env
    local events, history = {}, {}
    local cm = {
        query_model = function(self) return self end,
        is_multiplayer = function()
            if mp == "error" then error("missing interface") end
            return mp
        end
    }
    local core = {
        env = { cm = cm },
        is_battle = function() return mode == "battle" end,
        is_campaign = function() return mode ~= "battle" and mode ~= "menu" end,
        is_frontend = function() return mode == "menu" end,
        add_listener = function(self, name, event, cond, cb, persist)
            assert(cond == true and persist and not events[event])
            events[event] = cb
        end
    }
    if mode == "fallback" then
        core.add_listener = nil
        cm.add_first_tick_callback = function(self, cb) events.FirstTickAfterWorldCreated = cb end
    end
    if late then env.core = core end
    local function switch(on)
        history[#history + 1] = on and "1" or "0"
        return reset_ok ~= false
    end
    setfenv(assert(loadfile("lua/campaign_perf.lua")), env)(switch)
    setfenv(assert(loadfile("lua/se_api.lua")), env)()
    if not late then
        assert(#history == 0)
        env.core = core
    end
    assert(env.core == core)
    env.se_campaign_perf_status = function() return 1, -3, 0 end
    local s = env.se.query.campaign_performance()
    assert(s.base == 1 and s.tasks == -3 and s.event_rules == 0)
    return events, function() return table.concat(history) end, function(value) mp = value end
end

for _, late in ipairs({false, true}) do
    local events, history, set_mp = fixture("campaign", late, false)
    assert(history() == "0")
    events.NewSession()
    assert(history() == "00")
    events.FirstTickAfterWorldCreated()
    events.FirstTickAfterWorldCreated()
    assert(history() == "001")
    set_mp(true)
    events.NewSession()
    events.FirstTickAfterWorldCreated()
    assert(history() == "00100")
    for _, value in ipairs({true, "error", 0, "false", {}}) do
        events, history = fixture("campaign", late, value)
        events.FirstTickAfterWorldCreated()
        assert(history() == "00")
    end
    events, history = fixture("campaign", late, nil)
    events.FirstTickAfterWorldCreated()
    assert(history() == "00")
    events, history = fixture("campaign", late, false, false)
    events.FirstTickAfterWorldCreated()
    assert(history() == "0")
    events, history = fixture("battle", late)
    assert(history() == "" and not next(events))
    events, history = fixture("menu", late)
    events.UICreated()
    assert(history() == "00" and not events.FirstTickAfterWorldCreated)
    events, history = fixture("fallback", late, false)
    events.FirstTickAfterWorldCreated()
    assert(history() == "01")
end
print("PASS campaign lifecycle, SP to MP reload, unknown mode, failed reset, frontend, battle and status")
