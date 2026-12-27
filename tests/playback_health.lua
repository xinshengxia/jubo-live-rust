-- Run from the checkout root with Lua 5.1+ or LuaJIT. No real player or media.
local metrics = assert(loadfile("assets/lua/session-metrics.lua"))
local reload = assert(loadfile("assets/lua/live-resync.lua"))
local props = {
    ["options/script-opts"] = {live_title_state_file="synthetic"},
    ["track-list"] = {{type="video", selected=true}},
    pid=17, path="synthetic-stream", ["time-pos"]=10, ["demuxer-cache-duration"]=4,
}
local events, messages, timers, bindings = {}, {}, {}, {}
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
function mp.add_key_binding(_,name,fn) bindings[name]=fn end
function mp.remove_key_binding(name) bindings[name]=nil end
function mp.osd_message() end
function mp.register_script_message(k,f) messages[k]=f end
function mp.commandv(k,name,value,serial,entry)
    if k=="script-message" then messages[name](value,serial,entry)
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
    for _,f in ipairs(events[name]) do f({reason=reason,playlist_entry_id=props.entry_id}) end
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
-- A dropped file must never be replaced with the original Bilibili room,
-- even if a refresh keystroke was queued before start-file was delivered.
local options = props["options/script-opts"]
options.live_resync_request, options.live_resync_binary = "request", "helper"
local probes = 0
function mp.command_native_async() probes=probes+1 end
local queued = assert(bindings.reload)
props.path="another-file"
queued()
assert(probes==0 and opens==2,"a pending switch must not refresh the previous stream")
emit("start-file")
emit("file-loaded")
emit("playback-restart")
check("detached",4)
assert(not bindings.reload,"release the session shortcut")
queued()
assert(probes==0 and opens==2,"detached refresh invoked the original resolver")
emit("end-file","error")
tick(80)
assert(opens==2)
check("detached",4)

-- A direct Bilibili refresh resolves asynchronously. Control the callback
-- order explicitly instead of starting a subprocess or using wall time.
events, timers, bindings = {}, {}, {}
local requests, loads = {}, {}
props.path,props["time-pos"]="synthetic-stream",0
package.loaded["mp.utils"]={parse_json=function(value) return value end}
function mp.command_native_async(_,callback) requests[#requests+1]=callback end
function mp.commandv(command,value)
    if command=="loadfile" then loads[#loads+1]=value end
    return true
end
reload()
local function advance(seconds)
    for _=1,seconds do now=now+1;timers[1]() end
end
local function loaded(path)
    props.path,props["time-pos"]=path,0
    emit("start-file");emit("file-loaded")
end
local next_url="https://example.invalid/next"
loaded("synthetic-stream")
bindings.reload()
props.path=nil
emit("end-file","error")
advance(12)
assert(#requests==1,"EOF during address refresh must not launch another resolver")
requests[1](true,{status=0,stdout=next_url})
assert(#loads==1 and loads[1]==next_url,"the in-flight refresh can recover the failed stream")
loaded(next_url)
advance(1);props["time-pos"]=1;advance(1)
props["time-pos"]=nil;advance(21)
assert(#requests==2,"clock loss should resolve the room")
props["time-pos"]=25
requests[2](false)
advance(90)
assert(#requests==2 and #loads==1,"a late failure must not interrupt a recovered stream")
emit("end-file","eof")
props.path=nil
advance(6)
assert(#requests==3,"genuine EOF must still retry")
requests[3](false)
advance(12)
assert(#requests==4,"a failed resolver must allow another retry")
requests[4](true,{status=0,stdout=next_url})
assert(#loads==2,"a later successful retry should resume the session")
loaded(next_url)
local async = mp.command_native_async
local delayed
function mp.command_native_async(_,callback)
    delayed=callback
    return nil,"synthetic launch failure"
end
bindings.reload()
function mp.command_native_async(_,callback)
    callback(true,{status=0,stdout=next_url.."\ntrailer"})
end
bindings.reload()
assert(#loads==2,"never forward helper diagnostics as a media address")
mp.command_native_async = async
bindings.reload()
assert(#requests==5,"a dispatch error or invalid response must not leave the helper busy")
delayed(true,{status=0,stdout=next_url})
assert(#loads==2,"a rejected request may not load over a newer request")
loaded("another-file")
requests[5](true,{status=0,stdout=next_url})
assert(#loads==2,"a late address must not replace a different playlist entry")

-- The path can stay on the stream that mpv is unloading after its
-- replacement has already been selected. Check both sides of async resolve.
for _,case in ipairs({"replace","index","legacy","late","current","empty"}) do
    events,timers,bindings={},{},{}
    props={path="original",entry_id=7,["options/script-opts"]=options,
        ["playlist-current-pos"]=0,["playlist/0/id"]=7,["playlist/0/filename"]="original",
        ["playlist/1/id"]=8,["playlist/1/filename"]="original"}
    requests,loads={},{}
    reload();loaded("original")
    local queued_reload=assert(bindings.reload)
    if case=="late" then queued_reload() end
    if case=="replace" or case=="late" then
        props["playlist/0/id"],props["playlist/0/filename"]=8,"movie"
    elseif case=="index" then
        props["playlist-current-pos"]=1
    elseif case=="legacy" then
        props["playlist/0/id"],props["playlist/0/filename"]=nil,"movie"
    elseif case=="empty" then
        props.path,props["playlist-current-pos"]=nil,-1
        emit("end-file","error")
    end
    if case~="late" then queued_reload() end
    if requests[1] then requests[1](true,{status=0,stdout=next_url}) end
    if case=="current" or case=="empty" then
        assert(#loads==1 and bindings.reload,"preserve current playback or transient failure: "..case)
    else
        assert(#loads==0 and not bindings.reload,"a pending playlist switch takes priority: "..case)
    end
end

-- A real relay wait may last several minutes. Exercise the timer without
-- opening a browser, sleeping or relying on the player's wall clock.
for _,after in ipairs({"ONLINE","VERIFICATION123"}) do
    events,timers,bindings={},{},{}
    props={path="original",entry_id=7,["options/script-opts"]={
        live_title_state_file="room",live_title_relay_file="relay"}}
    local status,actions="VERIFICATION",0
    io.open=function(name,mode)
        assert(mode=="rb")
        return {read=function() return name=="relay" and status or "LIVE" end,close=function() end}
    end
    function mp.commandv(name)
        if name=="loadfile" then actions=actions+1 else assert(name=="script-message") end
        return true
    end
    reload()
    emit("start-file")
    advance(590)
    emit("end-file","error")
    props.path=nil
    advance(20)
    assert(actions==0 and bindings.reload,"wait for manual verification without reconnect storms")
    status=after
    advance(4)
    assert(actions==1,"release the wait after a valid result or invalid hint")
end

-- Exercise the real ownership message between resync and the title script.
local title = assert(loadfile("assets/lua/live-title.lua"))
for _,custom in ipairs({false,true}) do
    events,messages,timers,bindings={},{},{},{}
    props={["options/script-opts"]={live_title_state_file="synthetic"},
        title="stream",["force-media-title"]="stream",["media-title"]="stream",
        width=640,height=360}
    local stopped={}
    function mp.add_periodic_timer(_,callback)
        local id=#timers+1
        timers[id]=callback
        return {kill=function() stopped[id]=true end}
    end
    function mp.set_property(key,value)
        props[key]=value
        if key=="force-media-title" then props["media-title"]=value end
    end
    function mp.commandv(command,name,value)
        assert(command=="script-message")
        if messages[name] then messages[name](value) end
    end
    mp.msg={info=function() end}
    local state,relay,osd="OFFLINE","",nil
    function mp.osd_message(text) osd=text end
    props["options/script-opts"].live_title_base_file="base"
    props["options/script-opts"].live_title_relay_file="relay"
    io.open=function(name,mode)
        assert(mode=="rb")
        local value = name=="base" and "anchor - stream" or name=="relay" and relay or state
        return {read=function() return value end,seek=function() return #value end,close=function() end}
    end
    title()
    reload()
    loaded("synthetic-stream")
    props.width,props.height=nil,nil
    relay="VERIFICATION"; timers[2]()
    assert(props.title=="anchor - stream  [等待网页验证]" and osd:find("观看会话",1,true))
    relay=""
    timers[2]()
    assert(props.title=="anchor - stream  [已下播]","waiting for video still shows the room status")
    state="LIVE";timers[2]()
    assert(props.title=="anchor - stream","clear stale offline text before the first video frame")
    props.width,props.height=640,360
    timers[1]()
    assert(props.title:find("640x360",1,true))
    if custom then props.title,props["force-media-title"]="custom","external" end
    loaded("local-file")
    assert(stopped[1] and stopped[2],"stop reading hints after leaving the session")
    assert(props.title==(custom and "custom" or "${media-title}"))
    assert(props["force-media-title"]==(custom and "external" or ""))
    props["media-title"]="local-file"
    emit("file-loaded")
    assert(props["media-title"]=="local-file","do not overwrite the replacement title")
end
