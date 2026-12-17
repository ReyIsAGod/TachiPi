-- tachipi-bridge.lua — TachiPi mpv bridge (loaded via --script alongside
-- the bundled thumbfast.lua; the player still runs --no-config --osc=no).
--
-- 1) Clicks on the video surface: right click toggles pause, double
--    left click asks the frontend to toggle window fullscreen (message
--    "tachipi-fs"). The host HWND forwards input to mpv's child window,
--    so script key bindings see it.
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

-- Fullscreen UI wake: while the native mpv window covers the screen,
-- webview mousemove events never fire, so the "mouse near the bottom"
-- signal has to come from here. Observe the mouse-pos property (a
-- {x, y} table in window px; note mp.get_mouse_pos() returns a plain
-- number in mpv 0.42 and indexing it killed this timer on first fire)
-- and forward the distance from the bottom edge, on change only, as
-- "tachipi-mouse-pos"; the frontend wakes its fullscreen bar then.
local last_mouse_dist = nil
mp.observe_property("mouse-pos", "native", function(_, pos)
    if type(pos) ~= "table" then return end
    local y = tonumber(pos.y)
    if not y then return end
    local h = tonumber(mp.get_property("osd-height")) or tonumber(mp.get_property("window-height"))
    if not h or h <= 0 then return end
    local dist = h - y
    if last_mouse_dist == nil or math.abs(dist - last_mouse_dist) > 4 then
        last_mouse_dist = dist
        mp.commandv("script-message", "tachipi-mouse-pos", tostring(dist))
    end
end)

-- Pause lives on RIGHT click, not left: the old single-left-click
-- pause (deferred behind a double-click disambiguation timer) leaked
-- into double-clicks — the pending pause fired just before/right as
-- fullscreen toggled. Left click now does nothing on its own;
-- double-click (either a fast second plain click or mpv's native
-- MBTN_LEFT_DBL event, deduped) toggles fullscreen.
local last_fs_at = -1
local function send_fs()
    local now = mp.get_time()
    if now - last_fs_at < 0.6 then return end
    last_fs_at = now
    mp.commandv("script-message", "tachipi-fs")
end

local function register_clicks()
    mp.add_forced_key_binding("MBTN_RIGHT", "tachipi-pause-right", function()
        mp.commandv("cycle", "pause")
    end)
    mp.add_forced_key_binding("MBTN_LEFT", "tachipi-click", function()
        if click_timer and click_timer:is_enabled() then
            click_timer:kill()
            send_fs()
            return
        end
        if click_timer then click_timer:kill() end
        click_timer = mp.add_timeout(0.45, function() end)
    end)
    mp.add_forced_key_binding("MBTN_LEFT_DBL", "tachipi-dblclick", function()
        if click_timer then click_timer:kill() end
        send_fs()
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

-- Keyboard parity off Windows: when the mpv window itself holds keyboard
-- focus (macOS standalone player window, or a focus-follows-mouse X11
-- session), key presses never reach the webview, so the frontend's player
-- keys (Space/K pause, arrows seek/volume, F fullscreen) are mirrored
-- here. On Windows the webview keeps focus and handles keys itself, and
-- the embedded host only forwards clicks — hence the platform gate keeps
-- Windows behavior exactly as it was. A key goes to exactly one of
-- webview/mpv depending on focus, so this can never double-toggle.
if mp.get_property("platform") ~= "windows" then
    local function volume_by(delta)
        local v = tonumber(mp.get_property("volume")) or 100
        mp.commandv("set_property", "volume", tostring(math.max(0, math.min(130, v + delta))))
    end
    mp.add_forced_key_binding("SPACE", "tachipi-key-pause", function() mp.commandv("cycle", "pause") end)
    mp.add_forced_key_binding("k", "tachipi-key-pause-k", function() mp.commandv("cycle", "pause") end)
    mp.add_forced_key_binding("f", "tachipi-key-fs", function() mp.commandv("script-message", "tachipi-fs") end)
    -- Esc mirrors the webview: exit fullscreen if fullscreen, else ask the
    -- frontend to close the player. Forced, so mpv's native Esc handling
    -- doesn't also fire (that double-toggled/desynced the frontend state).
    mp.add_forced_key_binding("ESC", "tachipi-key-esc", function()
        if mp.get_property_bool("fullscreen") then
            mp.commandv("script-message", "tachipi-fs")
        else
            mp.commandv("script-message", "tachipi-esc")
        end
    end)
    mp.add_forced_key_binding("LEFT", "tachipi-key-seek-back", function() mp.commandv("seek", "-10", "relative") end)
    mp.add_forced_key_binding("RIGHT", "tachipi-key-seek-fwd", function() mp.commandv("seek", "10", "relative") end)
    mp.add_forced_key_binding("UP", "tachipi-key-vol-up", function() volume_by(10) end)
    mp.add_forced_key_binding("DOWN", "tachipi-key-vol-down", function() volume_by(-10) end)
end
