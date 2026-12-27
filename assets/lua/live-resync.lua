-- Adapted from the original live-hub launcher (same GPL-3.0 project family).
-- Explicitly loaded by the launcher, also usable as ordinary mpv key bindings.
local mp = require "mp"
local utils = require "mp.utils"
local options = mp.get_property_native("options/script-opts") or {}
local session_ready = function() return false end

-- Recovery is enabled only for a launcher's per-session state file. Only the
-- first playlist entry and its own replacements belong to this subscription.
local detach_edge
local function install_recovery(resolve_source)
    local recovery_timer
    local multi_release, multi_generation = nil, 0
    local entry_id
    local enabled = type(options.live_title_state_file) == "string" and options.live_title_state_file ~= ""
    local wait_for_live = options.live_resync_wait_for_live == "yes"
    local origin, next_path, pending
    local busy, stopped, failed = false, false, false
    local delays = {2, 4, 8, 15, 30, 60}
    local attempts, due, previous_pos, stable = 0, nil, nil, 0
    -- A missing position is different from an unchanged position. Only arm
    -- after observing actual progression in the current playlist entry.
    local armed, missing, last_tick, next_probe = false, nil, nil, 0
    local initialized_idle = options.live_resync_startup_idle == "yes"
    local original_idle = initialized_idle and "no" or mp.get_property("idle")
    local owns_idle = initialized_idle
    session_ready = function()
        return enabled and origin and not stopped and not busy and not failed and
            mp.get_property("path") == origin and not mp.get_property_native("idle-active") and
            not mp.get_property_native("eof-reached")
    end

    local function report_retry(value)
        if enabled then
            mp.commandv("script-message", "jubo-retry-state", value,
                tostring(multi_generation), tostring(entry_id or ""))
        end
    end

    local function restore_idle()
        if owns_idle then
            owns_idle = false
            mp.set_property("idle", original_idle or "no")
        end
    end

    local function cancel(closing)
        if stopped then return end
        pending = nil
        busy, stopped, failed = false, true, false
        due, next_path = nil, nil
        if recovery_timer then recovery_timer:kill() end
        if multi_release then multi_release() end
        if enabled and detach_edge then detach_edge() end
        if not closing then report_retry("detached") end
        if enabled and mp.remove_key_binding then
            mp.remove_key_binding("reload")
        end
        restore_idle()
    end

    local function hint(path)
        if type(path) ~= "string" or path == "" then return "" end
        local file = io.open(path, "rb")
        if not file then return "" end
        local value = file:read(512) or ""
        file:close()
        value = value:gsub("^\239\187\191", "")
        return value:match("^%s*([A-Z_-]+)%s*$") or value:match("^%s*([A-Z_-]+)|") or ""
    end

    local function blocked()
        local room = hint(options.live_title_state_file)
        local relay = hint(options.live_title_relay_file)
        return (room == "OFFLINE" and not wait_for_live) or relay == "OFFLINE" or relay == "REPLAY-UNAVAILABLE"
            or relay == "VERIFICATION"
    end

    -- While mpv unloads the old file, path can still point at the live
    -- stream after loadfile has selected its replacement. Check the
    -- selected entry before resolving and before submitting a refresh.
    local function selection_changed()
        if not enabled or not origin then return false end
        local pos = mp.get_property_number("playlist-current-pos") or mp.get_property_number("playlist-pos")
        if not pos or pos < 0 then return false end
        local item = string.format("playlist/%d/", pos)
        local selected = mp.get_property_number(item .. "id")
        if entry_id and selected then return selected ~= entry_id end
        local name = mp.get_property(item .. "filename")
        return name and name ~= "" and name ~= origin
    end

    -- A request can only change these explicit player-local properties. The
    -- three independent mailboxes keep a quick pause from replacing a mute.
    -- The clock, PID and first-file generation bind them to this live media.
    local function install_multiview()
        if not enabled or not mp.set_property_native then return end
        local pid = mp.get_property_number("pid")
        if not pid then return end
        local state = options.live_title_state_file
        local channels = {
            {quiet=true, economy=true, normal=true},
            {pause=true, resume=true},
            {close=true},
        }
        local held, seen, slot = {}, {}, 0
        local function read(key)
            return mp.get_property_native(key)
        end
        local function release(key)
            local item = held[key]
            held[key] = nil
            if item and read(key) == item.value then
                mp.set_property_native(key, item.before)
            end
        end
        local function apply(key, value)
            local before = read(key)
            if before == nil or before == value then return end
            if mp.set_property_native(key, value) then
                held[key] = {before=before, value=value}
            end
        end
        local light = {interpolation=false, deband=false, scale="bilinear",
                       cscale="bilinear", dscale="bilinear"}
        -- A local adjustment by the viewer takes precedence, even if it is
        -- later changed back to the temporary value.
        for _, name in ipairs({"pause", "mute", "interpolation", "deband", "scale", "cscale", "dscale"}) do
            mp.observe_property(name, "native", function(key)
                if held[key] and read(key) ~= held[key].value then held[key] = nil end
            end)
        end
        -- A missing playlist is normal while mpv unloads a file. Never infer
        -- ownership from the old path or an absent/negative current index.
        local function current_entry()
            if not session_ready() then return false end
            local pos = mp.get_property_number("playlist-current-pos")
            local count = mp.get_property_number("playlist-count")
            if not pos or not count or pos < 0 or pos >= count or pos % 1 ~= 0 then return false end
            local item = string.format("playlist/%d/", pos)
            if entry_id then return mp.get_property_number(item .. "id") == entry_id end
            local name = mp.get_property(item .. "filename")
            return name and name ~= "" and name == origin
        end
        local function control()
            slot = slot % 3 + 1
            local f = io.open(state .. ".multi" .. slot, "rb")
            if not f then return end
            local line = f:read(128) or ""
            f:close()
            if #line >= 128 or line == seen[slot] then return end
            seen[slot] = line
            local stamp, owner, gen, action, nonce =
                line:match("^v1 (%d+) (%d+) (%d+) (%l+) (%x+)\n$")
            if not nonce or #nonce ~= 32 or not channels[slot][action] or
                    tonumber(owner) ~= pid or tonumber(gen) ~= multi_generation then return end
            local age = os.time() - tonumber(stamp)
            if age < 0 or age > 3 or not current_entry() then return end
            if action == "close" then
                -- Never quit a playlist containing another item.
                if mp.get_property_number("playlist-count") == 1 then mp.commandv("quit") end
            elseif action == "pause" then
                apply("pause", true)
            elseif action == "resume" then
                release("pause")
            else
                if action == "normal" then release("mute") else apply("mute", true) end
                for key, value in pairs(light) do
                    if action == "economy" then apply(key, value) else release(key) end
                end
            end
        end
        local timer = mp.add_periodic_timer(0.14, control)
        multi_release = function()
            if timer then timer:kill() end
            for key in pairs(held) do release(key) end
            for i=1,3 do
                if seen[i] then os.remove(state .. ".multi" .. i) end
            end
        end
    end
    install_multiview()

    local function reload(manual, lost_clock)
        local current = mp.get_property("path")
        -- A queued refresh can arrive on either side of a playlist switch.
        -- Never replace a new file with this session's stream.
        if enabled and (stopped or (origin and current and current ~= origin)) then return end
        local path = current or (enabled and not stopped and origin)
        if not path or path == "" or busy then return end
        if selection_changed() then cancel(); return end
        if not manual and (stopped or blocked() or mp.get_property_native("pause")) then return end
        if manual then
            attempts, due = 0, nil
            mp.osd_message("正在刷新直播流…", 2)
        else
            attempts = math.min(attempts + 1, #delays)
            mp.osd_message(attempts == #delays and "连接仍未恢复，每 60 秒重试一次" or "连接已中断，正在重连…", 2)
        end
        -- The old stream may end while the direct-address helper is running.
        -- Keep that one request in flight until it completes or we detach.
        local request = {}
        pending = request
        busy, due, stable = true, nil, 0
        report_retry("busy")
        local function accept_result()
            if pending ~= request then return false end
            pending = nil
            local active = mp.get_property("path")
            local changed = active ~= current and not (not active and failed)
            local recovered = lost_clock and (mp.get_property_native("seeking")
                or mp.get_property_number("time-pos") ~= nil)
            if changed or (not manual and (recovered or mp.get_property_native("pause") or blocked())) then
                busy = false
                report_retry(failed and "busy" or "clear")
                return false
            end
            return true
        end
        resolve_source(path, function(new_path)
            if not accept_result() then return end
            if selection_changed() then cancel(); return end
            next_path = new_path
            if mp.commandv("loadfile", new_path, "replace") then
                failed = false
            else
                next_path, busy, failed = nil, false, true
                report_retry("busy")
                if manual then mp.osd_message("刷新直播地址失败，可稍后再试", 4) end
            end
        end, function()
            if not accept_result() then return end
            busy = false
            failed = failed or not manual or mp.get_property_native("eof-reached")
            report_retry(failed and "busy" or "clear")
            if manual then mp.osd_message("刷新直播地址失败，可稍后再试", 4) end
        end)
    end

    mp.register_event("start-file", function(event)
        multi_generation = multi_generation + 1
        entry_id = event and event.playlist_entry_id
        armed, missing, previous_pos, last_tick = false, nil, nil, nil
        local path = mp.get_property("path")
        if next_path and path == next_path then
            origin = path
            next_path = nil
        elseif not origin and not stopped then
            origin = path
        else
            cancel()
        end
    end)

    mp.register_event("file-loaded", function()
        if not stopped then origin = origin or mp.get_property("path") end
        busy, failed = pending ~= nil, false
        if not stopped and not busy then report_retry("clear") end
        previous_pos, stable = nil, 0
    end)

    mp.register_event("end-file", function(event)
        if stopped then return end
        if event.reason == "quit" then
            cancel(true)
        elseif event.reason == "stop" and not next_path then
            cancel()
        elseif event.reason == "error" or event.reason == "eof" then
            failed, busy = true, pending ~= nil
            report_retry("busy")
        end
    end)
    mp.register_event("shutdown", function() cancel(true) end)
    mp.add_key_binding("Ctrl+r", "reload", function() reload(true) end)
    if not enabled then return end

    recovery_timer = mp.add_periodic_timer(1, function()
        local now = mp.get_time()
        if not last_tick or now - last_tick > 3 then missing = nil end
        last_tick = now
        if stopped or busy or not origin or mp.get_property_native("pause")
                or mp.get_property_native("seeking") then
            missing, previous_pos = nil, nil
            return
        end
        local terminal = failed or mp.get_property_native("eof-reached")
        if not terminal then
            due = nil
            local pos = mp.get_property_number("time-pos")
            local active = mp.get_property("path")
            if not pos and armed and now >= next_probe and not blocked()
                    and (not active or active == origin) then
                missing = missing or now
                if now - missing >= 20 then
                    missing, next_probe = nil, now + 60
                    reload(false, true)
                    return
                end
            else
                missing = nil
            end
            if pos and previous_pos and pos > previous_pos and pos - previous_pos < 3 then
                armed = true
                stable = stable + (pos - previous_pos)
                if stable >= 15 then attempts = 0 end
            else
                stable = 0
            end
            previous_pos = pos
            return
        end
        previous_pos, stable, missing = nil, 0, nil
        if blocked() then due = nil; return end
        due = due or (now + delays[math.min(attempts + 1, #delays)])
        if now >= due then reload(false) end
    end)
end

install_recovery(function(path, load, fail)
    if not options.live_resync_request or not options.live_resync_binary then
        load(path)
        return
    end
    -- Direct Bilibili HLS/FLV URLs expire. Resolve the original room again;
    -- relay sessions keep the same authenticated loopback input instead.
    local dispatched, id, err = pcall(mp.command_native_async, {
        name = "subprocess", args = {options.live_resync_binary, "mpv-helper", "--refresh-request", options.live_resync_request},
        capture_stdout = true, capture_size = 65536, playback_only = false,
    }, function(ok, result)
        local url = ok and result and result.status == 0 and type(result.stdout) == "string"
            and utils.parse_json(result.stdout)
        if type(url) == "string" and url:match("^https?://%S+$") then load(url) else fail() end
    end)
    -- accept_result also rejects any late callback after a dispatch error.
    if not dispatched or (id == nil and err) then fail() end
end)

-- This controller only runs on a launcher-owned relay. Neither the player's
-- read-ahead duration nor the oldest packet in the seekable range measures
-- live delay. Compare the relay's mapped video PTS with the same mpv clock.
local function install_edge()
    local edge_timer, detached
    local state, mode = options.live_title_state_file, options.live_resync_edge
    local pid = mp.get_property_number("pid")
    local managed = state and state ~= "" and pid and (mode == "follow" or mode == "manual")
    local automatic, held, started = mode == "follow", false, nil
    local generation, seek_until, cool_until = 0, 0, 0
    local pending_seek = false
    local owned_speed, since, began, last_tick, last_pos
    local stamp, clock, observed, last_pts, gap
    local buffer, last_starved
    local function near(a, b) return a and b and math.abs(a - b) < 0.0001 end

    local function release(now)
        if owned_speed then
            local restore = near(mp.get_property_number("speed"), owned_speed)
            owned_speed = nil
            if restore then mp.set_property_number("speed", 1) end
            cool_until = now + 60
        end
        since, began = nil, nil
    end
    local function restore_buffer()
        if buffer then
            if near(mp.get_property_number("cache-secs"), buffer) then
                mp.set_property_number("cache-secs", 3)
            end
            buffer = nil
        end
    end
    local function user_hold()
        held = true
        release(mp.get_time())
        restore_buffer()
    end
    local function reset()
        release(mp.get_time())
        restore_buffer()
        seek_until, pending_seek = 0, false
        stamp, clock, observed, last_pts, gap = nil, nil, nil, nil, nil
        last_tick, last_pos, started, last_starved = nil, nil, nil, nil
    end
    local function blocked()
        return mp.get_property_native("pause") or mp.get_property_native("seeking")
            or mp.get_property_native("paused-for-cache")
    end
    local function jump()
        -- Keyboard and launcher requests can arrive before mpv reports seeking.
        if detached or mp.get_time() < seek_until then return end
        if (managed and (not started or not session_ready())) or blocked() then
            mp.osd_message("请先恢复正常播放，再追到直播", 2)
            return
        end
        local pos = mp.get_property_number("time-pos")
        local cache = mp.get_property_native("demuxer-cache-state") or {}
        local target
        -- Only jump forward inside the same continuous range. Never seek to
        -- the very last packet, cross a gap, unpause, or implicitly reload.
        for _, range in ipairs(cache["seekable-ranges"] or {}) do
            if pos and range.start and range["end"] and pos >= range.start - 0.1 and pos <= range["end"] then
                target = range["end"] - 1
                break
            end
        end
        -- The HTTP response itself is non-seekable. mpv can still seek
        -- inside a reported cached range without opening a new connection.
        if not target then
            mp.osd_message("暂时无法在缓存内快进，可按 Ctrl+R 刷新", 3)
        elseif target - pos < 0.4 then
            mp.osd_message("已接近当前缓存末端", 2)
        else
            local now = mp.get_time()
            release(now)
            seek_until, pending_seek = now + 1, true
            if mp.commandv("seek", target, "absolute", "exact") then
                held = false
                cool_until = math.max(cool_until, now + 5)
                mp.osd_message("已快进到直播缓存末端附近", 2)
            else
                seek_until, pending_seek = 0, false
                mp.osd_message("无法快进，可按 Ctrl+R 刷新", 3)
            end
        end
    end
    mp.add_key_binding(managed and "Ctrl+l" or nil, "jump_live", jump)
    mp.add_key_binding(nil, "auto_toggle", function()
        if detached or not managed then return end
        automatic, held = not automatic, false
        release(mp.get_time())
        restore_buffer()
        mp.osd_message(automatic and "自动追直播已开启" or "自动追直播已关闭", 2)
    end)
    detach_edge = function()
        detached = true
        if edge_timer then edge_timer:kill() end
        if mp.remove_key_binding then
            mp.remove_key_binding("jump_live")
            mp.remove_key_binding("auto_toggle")
        end
        reset()
    end
    if not managed then return end

    local function read(suffix)
        local f = io.open(state .. suffix, "rb")
        if not f then return "" end
        local data = f:read(128) or ""
        f:close()
        return data
    end
    local function request()
        local value = read(".jump")
        if value == "" then return end
        local at, owner, entry = value:match("^v1 (%d+) (%d+) (%d+)\r?\n$")
        if not at or not os.remove(state .. ".jump") then return end
        local age = os.time() - tonumber(at)
        if age >= 0 and age <= 2 and tonumber(owner) == pid and tonumber(entry) == generation then jump() end
    end
    local function sample(now, pos)
        local at, source, pts = read(".edge"):match("^v1 (%d+) (%d+ %d+ %d+) (%d+)\n$")
        if not at then return nil end
        local age = os.time() - tonumber(at) / 1000
        if age < -1 or age > 2.8 then return nil end
        if at == stamp then
            if observed and now - observed < 2.8 then return gap end
            return nil
        end
        local base = 0
        if mp.get_property_native("options/rebase-start-time") then
            base = mp.get_property_number("demuxer-start-time")
            if not base then return nil end
        end
        pts = tonumber(pts) / 1000
        local value = pts - base - pos
        local changed = clock and clock ~= source
        local continuous = not changed and observed and now - observed < 3
            and pts > last_pts and math.abs(pts - last_pts - (now - observed)) < 1.5
        stamp, clock, observed, last_pts, gap = at, source, now, pts, nil
        if changed then cool_until = now + 60 end
        if not continuous or value < 0 or value > 120 then return nil end
        gap = value
        local f = io.open(state .. ".lag", "wb")
        if f then
            f:write(string.format("v1 %d %d %d %d\n", os.time(), pid, generation, math.floor(value * 1000 + 0.5)))
            f:close()
        end
        return gap
    end

    mp.register_event("start-file", function()
        reset()
        generation = generation + 1
    end)
    mp.register_event("playback-restart", function()
        started = started or mp.get_time()
    end)
    mp.register_event("end-file", reset)
    mp.register_event("shutdown", reset)
    mp.register_event("seek", function()
        -- Only the first matching event belongs to our own command. A user
        -- dragging the playhead immediately afterwards still takes control.
        local our_seek = pending_seek and mp.get_time() <= seek_until
        pending_seek = false
        if started and not our_seek then user_hold() end
    end)
    mp.observe_property("pause", "bool", function(_, paused)
        if started and paused then user_hold() end
    end)
    mp.observe_property("speed", "number", function()
        -- Read the current property, not an older queued notification.
        local speed = mp.get_property_number("speed")
        if speed and not near(speed, owned_speed or 1) then user_hold() end
    end)
    mp.observe_property("paused-for-cache", "bool", function(_, starved)
        if not starved then return end
        local now = mp.get_time()
        release(now)
        if not automatic or held or not started or now - started < 3 or
                not session_ready() or mp.get_property_native("pause") or mp.get_property_native("seeking") then return end
        cool_until = now + 60
        -- Never override an explicit cache profile. More read-ahead only
        -- after real starvation, no extra wait before the first picture.
        if near(mp.get_property_number("cache-secs"), buffer or 3)
                and near(mp.get_property_number("demuxer-readahead-secs"), 2) then
            local seconds = last_starved and now - last_starved < 60 and 8 or 5
            if mp.set_property_number("cache-secs", seconds) then buffer = seconds end
        end
        last_starved = now
    end)

    edge_timer = mp.add_periodic_timer(mode == "follow" and 0.25 or 0.5, function()
        local now = mp.get_time()
        request()
        if buffer and last_starved and now - last_starved > 60 then restore_buffer() end
        local pos = mp.get_property_number("time-pos")
        local advancing = last_tick and now - last_tick < 1.6 and last_pos and pos
            and pos > last_pos and pos - last_pos < 1.8
        last_tick, last_pos = now, pos
        if not started or not session_ready() or blocked() or not advancing then
            release(now)
            observed, gap = nil, nil
            return
        end
        local distance = sample(now, pos)
        local cache = mp.get_property_number("demuxer-cache-duration")
        local speed = mp.get_property_number("speed")
        if not automatic or held or now < cool_until or now < seek_until or not distance
                or distance > 15 or not cache or cache < 1.2 or not near(speed, owned_speed or 1)
                or mp.get_property_native("audio-pitch-correction") == false then
            release(now)
            return
        end
        if owned_speed then
            if distance <= 2 or now - began >= 30 then release(now); return end
            -- Respond to a growing gap only with enough reserve. Distinct
            -- thresholds keep small fluctuations from changing the tempo.
            -- A rate change never extends the original 30-second window.
            local next_rate = owned_speed
            if distance >= 4.8 and cache >= 2.4 then next_rate = 1.05
            elseif distance <= 3.8 or cache <= 1.7 then next_rate = 1.03 end
            if next_rate ~= owned_speed then
                local previous = owned_speed
                owned_speed = next_rate
                if not mp.set_property_number("speed", next_rate) then
                    owned_speed = previous
                    release(now)
                end
            end
            return
        end
        if distance <= 3 or cache <= 1.8 then since = nil; return end
        since = since or now
        if now - since >= 3 then
            local rate = distance > 4.5 and cache >= 2.4 and 1.05 or 1.03
            owned_speed, began = rate, now
            if not mp.set_property_number("speed", rate) then
                owned_speed, began, since = nil, nil, nil
                cool_until = now + 60
            end
        end
    end)
end

install_edge()
