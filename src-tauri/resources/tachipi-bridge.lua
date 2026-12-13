-- tachipi-bridge.lua — TachiPi mpv bridge (loaded via --script alongside
-- the bundled thumbfast.lua; the player still runs --no-config --osc=no).
--
-- 1) Clicks on the video surface: single click toggles pause, double click
--    asks the frontend to toggle window fullscreen (message "tachipi-fs").
--    A short timer disambiguates single vs double clicks. The host HWND
--    forwards input to mpv's child window, so script key bindings see it.
-- 2) Forwards the playlist-entry http headers to thumbfast's thumbnailer
--    subprocess (its spawn otherwise opens the URL header-less and gated
--    CDNs 403) through user-data, which the bundled thumbfast.lua reads
--    at spawn time. This mpv build has no set_option_string API.
-- 3) Arm `osd-msg` forwarding so the frontend's seekbar hover can ask for
--    a thumbnail at an arbitrary time via `script-message tachipi-thumb`.

local timers = {}
local function kill(name)
    if timers[name] then timers[name]:kill() end
end

local click_timer = nil
local function on_single()
    mp.commandv("cycle", "pause")
end

local function register_clicks()
    mp.add_forced_key_binding("MBTN_LEFT", "tachipi-click", function()
        if click_timer and click_timer:is_enabled() then
            click_timer:kill()
            mp.commandv("script-message", "tachipi-fs")
            return
        end
        if click_timer then click_timer:kill() end
        click_timer = mp.add_timeout(0.28, on_single)
    end)
end
register_clicks()

-- Thumbfast IPC: the frontend sends `script-message-to tachipi-bridge thumb-at <secs>`
-- (see player_thumbnail_tick in app.js). We relay to thumbfast's render API:
-- empty x/y + our script name as 4th arg => thumbfast sends us `thumbfast-render`
-- JSON (socket, thumbnail path, overlay_id, w/h, x, y) and we forward it to
-- the frontend via the `tachipi-thumb-render` script message (handled in
-- Rust's observer -> `player-thumb` event). Coordinates in that JSON are
-- intentionally nil (x/y are nil in render mode); the frontend positions
-- the popup from the seekbar rect.
mp.register_script_message("thumb-at", function(secs)
    local t = tonumber(secs)
    if t == nil then return end
    mp.commandv("script-message-to", "thumbfast", "thumb", tostring(t), "", "", mp.get_script_name())
end)

mp.register_script_message("thumbfast-render", function(json)
    mp.commandv("script-message", "tachipi-thumb-render", json)
end)

local function apply_headers()
    local headers = nil
    local function collect(value)
        if type(value) ~= "table" then return nil end
        local parts = {}
        for _, h in ipairs(value) do
            if type(h) == "string" and h ~= "" then
                parts[#parts + 1] = h
            end
        end
        if #parts == 0 then return nil end
        return table.concat(parts, ",")
    end

    headers = collect(mp.get_property_native("playlist-entry-headers"))
    if not headers then
        headers = collect(mp.get_property_native("http-header-fields"))
    end
    if headers then
        if mp.set_property then
            mp.set_property("user-data/tachipi/http-headers", headers)
        else
            mp.commandv("set_property", "user-data/tachipi/http-headers", headers)
        end
    end
    return headers
end

mp.register_event("file-loaded", function()
    -- Defer one tick so playlist/global headers are populated.
    mp.add_timeout(0, apply_headers)
end)
