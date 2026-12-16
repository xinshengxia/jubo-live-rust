-- Run from the checkout root with Lua 5.1+ or LuaJIT. No real player or media.
local metrics = assert(loadfile("assets/lua/session-metrics.lua"))
local reload = assert(loadfile("assets/lua/live-resync.lua"))
local props = {
    ["options/script-opts"] = {live_title_state_file="synthetic"},
    pid=17, path="synthetic-stream", ["time-pos"]=10, ["demuxer-cache-duration"]=4,
}
local events, messages, timers = {}, {}, {}
local slot, now, opens = "", 100, 0
local mp = {}
function mp.get_property_native(k) return props[k] end
mp.get_property_number = mp.get_property_native
mp.get_property = mp.get_property_native
function mp.get_time() return now end
function mp.register_event(k,f)
    events[k] = events[k] or {}
    table.insert(events[k],f)
end
function mp.add_periodic_timer(_,f) table.insert(timers,f) end
function mp.add_key_binding() end
function mp.osd_message() end
function mp.register_script_message(k,f) messages[k]=f end
function mp.commandv(k,name,value)
    if k=="script-message" then messages[name](value)
    elseif k=="loadfile" then
        assert(name=="synthetic-stream" and value=="replace")
        opens=opens+1
    else error(k) end
    return true
end
package.loaded["mp"]=mp
package.loaded["mp.utils"]={}
-- Entire harness runs in its own interpreter. Keep state in memory.
io.open=function(name,mode)
    if mode=="rb" then return nil end
    assert(name:match("^synthetic%.metrics[01]$"))
    return {write=function(_,line) slot=line end,close=function() end}
end
os.remove=function() end
os.time=function() return now end
local function emit(name,reason)
    for _,f in ipairs(events[name]) do f({reason=reason}) end
end
local function check(mode,generation)
    timers[1]()
    assert(slot:match("^v3 %d+ 17 ") and slot:match(" "..mode.." "..generation.."\n$"),slot)
end
metrics()
reload()
emit("start-file")
emit("file-loaded")
emit("playback-restart")
check("running",1)
assert(slot:match("4%.000 playing 10000 running"))
for k,mode in pairs({pause="paused",seeking="seeking",["paused-for-cache"]="buffering"}) do
    props[k]=true
    check(mode,1)
    props[k]=false
end
emit("end-file","error")
check("retrying",1)
props.pause=true
timers[3]()
now=105
timers[3]()
assert(opens==0)
props.pause=false
timers[3]()
now=108
timers[3]()
assert(opens==1)
emit("start-file")
emit("file-loaded")
emit("playback-restart")
check("running",2)
-- Clock loss after confirmed progress, without EOF. Protect deliberate
-- pauses, seeks, short gaps, stable positions and the replacement itself.
local function tick(n)
    for _=1,n do now=now+1; timers[3]() end
end
props["time-pos"]=nil
tick(24)
assert(opens==1)
props["time-pos"]=5; tick(1)
props["time-pos"]=6; tick(25)
props["time-pos"]=nil
tick(12)
props.pause=true; tick(22)
props.pause=false; tick(12)
props.seeking=true; tick(22)
props.seeking=false; tick(12)
props.path=nil
now=now+10; tick(20)
assert(opens==1)
tick(1)
assert(opens==2)
check("retrying",2)
tick(25)
assert(opens==2)
props.path="synthetic-stream"
emit("start-file"); emit("file-loaded"); emit("playback-restart")
props["time-pos"]=1; tick(1)
props["time-pos"]=2; tick(1)
props["time-pos"]=nil; tick(26)
assert(opens==2)
props.path="another-file"
emit("start-file")
emit("file-loaded")
emit("playback-restart")
check("detached",4)
emit("end-file","error")
tick(80)
assert(opens==2)
check("detached",4)
