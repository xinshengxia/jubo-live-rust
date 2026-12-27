-- Lua 5.1+ / LuaJIT. Synthetic mpv state, no files or actual audio devices.
local script = assert(loadfile("assets/lua/session-metrics.lua"))
local function trial(played, replacement)
    local props = {pid=41, ["time-pos"]=12.5, ["current-ao"]="openal", ["audio-device"]="auto",
        ["options/script-opts"]={live_title_state_file="fixture"},
        ["track-list"]={{type="video",selected=true}}}
    local events, messages, timers, slots = {}, {}, {}, {}
    local marker, switches, open_error = nil, 0, nil
    local function get(k) return props[k] end
    package.loaded.mp = {
        get_property=get,get_property_native=get,get_property_number=get,
        register_event=function(name,cb) events[name]=cb end,
        register_script_message=function(name,cb) messages[name]=cb end,
        add_periodic_timer=function(interval,cb)
            timers[interval]=cb
            return {kill=function() timers[interval]=nil end}
        end,
        set_property=function(k,v)
            assert(k=="audio-device")
            switches=switches+1
            props[k]=v
        end
    }
    io.open=function(path,mode)
        if mode=="rb" then
            assert(path=="fixture.audio-route")
            if marker then return {read=function() return marker end,close=function() end} end
            return nil
        end
        if open_error then return nil,"synthetic error",open_error end
        return {write=function(_,value)
            slots[path]=value
            return true
        end,close=function() return true end}
    end
    os.time=function() return 100 end
    script()
    events["start-file"]({playlist_entry_id=11})
    if replacement then
        events["end-file"]({reason="stop"})
        local report=messages["jubo-retry-state"]
        if replacement=="early" then report("clear","2","12") end
        events["start-file"]({playlist_entry_id=12})
        events["file-loaded"]()
        events["playback-restart"]()
        local function played_now()
            return slots["fixture.metrics0"]:find(" playing ",1,true)~=nil
        end
        if replacement=="early" then
            assert(played_now(),"accept an internal reload announced before start-file")
            return
        end
        report("clear","1","11")
        report("clear","2","13")
        report("clear")
        timers[1]()
        assert(not played_now(),"a new entry cannot claim the old stream's history")
        marker="41 1\n";timers[0.5]()
        assert(switches==0,"do not reroute a pending replacement")
        if replacement=="late" then
            report("clear","2","12")
            assert(played_now(),"confirmed internal reload can arrive after playback-restart")
        else
            report("detached","2","12")
            report("clear","2","12")
            assert(not played_now(),"late clear must never reclaim detached media")
            assert(slots["fixture.metrics0"]:find(" detached ",1,true),"detach remains final")
        end
        return
    end
    events["file-loaded"]()
    if played then
        props["track-list"]={{type="sub",selected=true},{type="video",selected=false}}
        events["playback-restart"]()
        timers[1]()
        assert(slots["fixture.metrics0"]:find("waiting ",1,true),"subtitle-only restarts cannot record history")
        props["track-list"]={{type="audio",selected=true}}
        events["playback-restart"]()
        assert(slots["fixture.metrics0"]:find("playing ",1,true),"selected audio alone can confirm playback")
    end
    local follow=assert(timers[0.5])
    marker="42 1\n";follow();assert(switches==0,"do not act on another PID")
    marker="41 1\n";follow();follow();assert(switches==1,"follow a new endpoint only once")
    props["audio-device"]="openal/explicit"
    marker="41 2\n";follow();assert(switches==1,"preserve a selected device")
    props["audio-device"]="auto"
    props["current-ao"]="wasapi"
    marker="41 3\n";follow();assert(switches==1,"do not reconfigure another output")
    props["current-ao"]="openal"
    messages["jubo-retry-state"]("detached")
    events["start-file"]();events["file-loaded"]();events["playback-restart"]()
    marker="41 4\n";follow()
    assert(switches==1 and not timers[0.5],"stop routing after the user replaces the live stream")
    timers[1]()
    assert(slots["fixture.metrics0"]:find("waiting - detached ",1,true),
        "replacement media must not count as live playback progress")
    open_error=13
    timers[1]()
    assert(timers[1],"do not mistake a transient sharing error for owner cleanup")
    open_error=2
    timers[1]()
    assert(not timers[1],"do not poll a removed session directory for the rest of a movie")
end
trial(false)
trial(true)
for _,order in ipairs({"early","late","unrelated"}) do trial(false,order) end
