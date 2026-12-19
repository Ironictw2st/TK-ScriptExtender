-- Private callback supplied by the DLL. This chunk runs before CA's libraries
-- in a fresh VM and can also run with core already present on late injection.
local switch = ...
local env = getfenv and getfenv(1) or _G

local function bind(c)
    if type(c.is_battle) ~= "function" or c:is_battle() ~= false then return end
    local function reset()
        local ok, clean = pcall(switch, false)
        return ok and clean == true
    end
    local ready = reset()
    if type(c.is_campaign) ~= "function" or c:is_campaign() ~= true then
        -- A frontend environment can survive a campaign round trip.
        if type(c.add_listener) == "function" and type(c.is_frontend) == "function" and c:is_frontend() then
            c:add_listener("se_campaign_perf_menu", "UICreated", true, reset, true)
        end
        return
    end
    local function first_tick()
        if not ready then return end
        ready = false
        -- cm:is_multiplayer() may still be the default false at startup. Only a
        -- successful, explicitly negative answer from the live model qualifies.
        local ok, mp = pcall(function()
            local manager = (c.env and c.env.cm) or env.cm
            return manager:query_model():is_multiplayer()
        end)
        pcall(switch, ok and mp == false)
    end
    if type(c.add_listener) == "function" then
        c:add_listener("se_campaign_perf_reset", "NewSession", true, function()
            ready = reset()
        end, true)
        c:add_listener("se_campaign_perf_start", "FirstTickAfterWorldCreated", true, first_tick, true)
    else
        local manager = (c.env and c.env.cm) or env.cm
        if manager and type(manager.add_first_tick_callback) == "function" then
            manager:add_first_tick_callback(first_tick)
        end
    end
end

if type(env.core) == "table" then
    bind(env.core)
    return
end

-- lib_header.lua creates core after the mode-specific libraries have loaded.
-- Chain existing global assignment handlers (including SE save chunking).
local prev = getmetatable(env)
local prior = type(prev) == "table" and prev.__newindex
local mt = {}
if type(prev) == "table" then for k, v in pairs(prev) do mt[k] = v end end
mt.__newindex = function(t, k, v)
    if type(prior) == "function" then prior(t, k, v)
    elseif prior then prior[k] = v
    else rawset(t, k, v) end
    if k == "core" and type(v) == "table" then
        if getmetatable(t) == mt then setmetatable(t, prev) end
        pcall(bind, v)
    end
end
setmetatable(env, mt)
