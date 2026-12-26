-- Publish only player counters. Alternating slots keep one complete sample
-- available while the other is being written, including on Windows.
local mp = require "mp"
local state = (mp.get_property_native("options/script-opts") or {}).live_title_state_file
if not state or state == "" then return end
local pid = mp.get_property_number("pid")
if not pid then return end
local retrying, detached = false, false
local route_timer, sample_timer
-- A one-shot, session-local marker. VO feedback is not a measurement of
-- physical screen output. Stop polling even if this is an audio-only stream.
if (mp.get_property_native("options/script-opts") or {}).live_title_timing == "yes" then
    local boot = mp.get_time()
    local file_ms, playing_ms, timer
    local function elapsed() return math.floor((mp.get_time() - boot) * 1000 + 0.5) end
    mp.register_event("file-loaded", function() file_ms = file_ms or elapsed() end)
    mp.register_event("playback-restart", function() playing_ms = playing_ms or elapsed() end)
    timer = mp.add_periodic_timer(0.02, function()
        if detached or elapsed() > 45000 then timer:kill(); return end
        if not playing_ms or not mp.get_property_number("time-pos") or
                not mp.get_property_native("vo-configured") or
                not mp.get_property_number("vo-presentation-delay") then return end
        local f = io.open(state .. ".startup", "wb")
        if f then
            f:write(string.format("v1 %d %d %d %d\n", pid, file_ms or 0, playing_ms, elapsed()))
            f:close()
            timer:kill()
        end
    end)
end
local loaded = false
local started = false
local generation = 0
local function number(property, scale, format, signed)
    local value = mp.get_property_number(property)
    if not value or value ~= value or math.abs(value) == math.huge or (not signed and value < 0) then return "-" end
    return string.format(format, value * scale)
end
local function sample()
    local now = os.time()
    local values = {"-", "-", "-", "-"}
    if loaded and not mp.get_property_native("idle-active") then
        values[1] = number("avsync", 1000, "%.3f", true)
        values[2] = number("decoder-frame-drop-count", 1, "%.0f")
        values[3] = number("frame-drop-count", 1, "%.0f")
        values[4] = number("demuxer-cache-duration", 1, "%.3f")
    end
    local f, _, errno = io.open(state .. ".metrics" .. (now % 2), "wb")
    if f then
        local phase = started and not mp.get_property_native("idle-active") and "playing" or "waiting"
        local mode = "running"
        if detached then mode = "detached"
        elseif mp.get_property_native("pause") then mode = "paused"
        elseif mp.get_property_native("seeking") then mode = "seeking"
        elseif retrying or mp.get_property_native("eof-reached") then mode = "retrying"
        elseif mp.get_property_native("idle-active") or not loaded then mode = "idle"
        elseif mp.get_property_native("paused-for-cache") then mode = "buffering" end
        f:write(string.format("v3 %d %d %s %s %s %s %d\n", now, pid,
            table.concat(values, " "), phase, detached and "-" or number("time-pos", 1000, "%.0f"), mode, generation))
        f:close()
    elseif detached and errno == 2 and sample_timer then
        -- ENOENT on create means the owner removed the session directory.
        sample_timer:kill()
    end
end
mp.register_script_message("jubo-retry-state", function(value)
    if detached then return end
    retrying = value == "busy"
    if value == "detached" then
        detached, loaded, started = true, false, false
        if route_timer then route_timer:kill() end
        sample()
    end
end)
mp.register_event("start-file", function()
    if detached then return end
    generation = generation + 1
    loaded, started = false, false
    sample()
end)
mp.register_event("file-loaded", function() if not detached then loaded = true; sample() end end)
mp.register_event("playback-restart", function() if loaded then started = true; sample() end end)
mp.register_event("end-file", function()
    if detached then return end
    loaded = false; started = false; sample()
end)
sample_timer = mp.add_periodic_timer(1, sample)
-- The launcher only writes this file when the Windows playback endpoint changes.
local route_sequence = 0
local function follow_default_audio_device()
    if detached then return end
    local f = io.open(state .. ".audio-route", "rb")
    if not f then return end
    local owner, sequence = (f:read(64) or ""):match("^(%d+) (%d+)\n$")
    f:close()
    sequence = tonumber(sequence)
    if tonumber(owner) ~= pid or not sequence or sequence <= route_sequence then return end
    if not loaded or mp.get_property_native("idle-active") then return end
    route_sequence = sequence
    if mp.get_property("current-ao") ~= "openal" then return end
    local device = mp.get_property("audio-device")
    -- Both names select the default. Changing the option recreates only the AO.
    if device == "auto" then
        mp.set_property("audio-device", "")
    elseif device == "" then
        mp.set_property("audio-device", "auto")
    end
end
route_timer = mp.add_periodic_timer(0.5, follow_default_audio_device)
mp.register_event("shutdown", function()
    os.remove(state .. ".metrics0")
    os.remove(state .. ".metrics1")
end)
