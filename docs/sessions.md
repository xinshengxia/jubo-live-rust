# Playback sessions and cancellation

The workbench owns an in-memory `SessionManager`. It starts the same native
playback path as the CLI, tracks each launch by a random UUID and reports its
startup phases, process identity, room observation and terminal outcome.

```rust,ignore
let sessions = SessionManager::new();
let updates = sessions.subscribe();
let id = sessions.start(target, player, settings, Some(vault))?;
// GUI frames drain `updates` and/or read `sessions.snapshots()`.
// Exactly one user-selected row is addressed by each action:
sessions.cancel_start(&id)?; // only while starting/waiting for live
sessions.stop(&id)?;         // only while playing/interrupted
```

## Startup and ownership

The native launcher reports checking the player, resolving the stream, waiting
for live, waiting for the relay's READY acknowledgement, starting the player,
registering the player's process handle, and playing. Only after registration
succeeds does startup atomically transition to Running. A cancellation wins or
loses that boundary; it cannot accidentally become a stop of a running session.

Blocking platform work runs on bounded worker threads. Cancelling the launch
returns promptly while the underlying network request finishes its existing
timeout. A shared budget of eight requests bounds those remaining workers.
Their late result cannot start a player. READY and registration waits are also
cancellable; the owned player/relay are terminated and reaped on failure.

The session manager retains at most 16 active rows and 128 rows overall. Clearing
finished rows never stops or removes a live row. A slow UI subscriber does not
block playback: notifications have a bounded queue and snapshots are authoritative.

## After startup

The supervisor owns its exact `Child` handles; stopping a row never searches all
system PIDs or closes another application instance. Player exit and unexpected
relay exit are reported separately. A relay failure leaves the player window
available and marks its row Interrupted, rather than silently showing Playing.

Closing the launcher does not terminate a running session. The relay's own
registered process handle continues player-lifetime supervision independently.
No persistent session file is imported from another application.

## Room states and reopen

Initial stream resolution enters automatic waiting only after a room observation
explicitly confirms Offline and `settings.playback.wait_for_live` is enabled.
Replay and Unknown are distinct; a verification failure or network problem is
never presented as a confirmed offline room. Waiting is cancellable.

With `monitor_room_state`, a session checks its platform approximately every 20
seconds on its worker thread. Status errors become Unknown while the existing
playback continues. A late observation cannot revive a completed row. Playback
process state and room state are separate fields: Offline is not process exit.
Keeping a player's stream open across an offline/reopen period is the relay
resolver's responsibility; this module does not pretend that a UI label alone
implements media reconnection or replay support.

## Playback health and user-initiated recovery

A running launcher samples each relayed player on the existing statistics worker
about every two seconds. The first-frame phase stays separate from ongoing
activity. Use `SessionManager::health` to read the current view. One ambiguous
multi-connection snapshot, missing read, outdated sample, media switch or
waiting state cancels the pending decision. Direct streams have no relay evidence.

PotPlayer must show earlier progress, a measured video gap of at least four
seconds outside a pending write, and resumed video and byte delivery. A fixed
position and pause or continued lack of progress must persist for 20 seconds
after delivery resumes. Normal CDN rotation alone cannot trigger a prompt.
Rolling positions may change in either direction. mpv reports its file
generation, time position, pause, seek, cache, idle and retry state through
the v3 slots. v1/v2 remain readable for display. A frozen or absent clock needs
corroborating flow or connection evidence. An advancing clock, explicit pause,
media detachment or active player retry disarms recovery.

The incident serial and session UUID must still match when the user clicks.
A dismissed, stale, stopped or already claimed incident cannot open a player.
The existing explicit resync path stops only owned handles, waits for completion
and creates a new session with the original launch settings. A 60-second prompt
cooldown covers the replacement. Two consecutive progress observations with
flow confirm recovery. The new monitor never drives a background window or
independently retries a reload.

The relay status includes per-connection video input count, elapsed milliseconds
since video and successful output, pending/last/maximum write durations and
write timeout count. Clocks use monotonic time within one process. Timings are
sampled without holding the relay lock during I/O. The local playback-health log
records incident counters (up to 60 observations over two minutes, newest first,
subject to the logger's message cap) and observed recovery duration.
No media address or player command line is part of a health sample.

The authenticated PotPlayer loopback URL selects HTTP/1.1 chunked transfer
coding. A separate diagnostic watches for a single connection crossing a
4 GiB multiple just before a sustained pause at a stationary seekable edge.
It requires prior progress, continued output and video arrival, and consistent
window readings. This is also a user-controlled prompt. It never sends a
window command or clears a pause on the user's behalf.

## Optional unattended recovery

PotPlayer's per-process Ctrl+R helper can additionally monitor a launcher's
authenticated relay when the user explicitly opts in for new sessions. The
setting defaults off and is never serialized. The worker does not change
focus or inject keystrokes. It requires a single identifiable connection,
previous progress, measured video starvation, a frozen pause within 350 ms of
the seekable edge for at least eight seconds and three consecutive observations
of renewed flow. A change in the system input timestamp, unavailable data,
a seek or a new connection disarms pending recovery. No key contents are read.
The worker checks the process handle, creation time, HWND owner, current sample
and input timestamp before using the native reopen command. It attempts at most
once per connection and waits at least 60 seconds between actions. Byte count
alone cannot trigger this worker.

## Clock loss and moving windows

The mpv subscription can also reload its own source when the clock disappears
continuously for 20 seconds after proven progress. A fixed numeric position is
not a missing clock. This path shares the existing reload guard and waits at
least 60 seconds before another clock-loss evaluation. Seeking, user pause,
media switches, long timer gaps and blocked room states clear the timer.
PotPlayer's observed duration must plateau while a moving position shows
non-linear progression. Losing the duration, changing connections or resizing
the window discards the estimate. Never use the distance from the seekable
edge as an end-to-end latency metric.

## Validation

Run `lua tests/playback_health.lua` from the repository root for a separate
synthetic test of the two Lua scripts. It uses an in-memory mpv API stub and
no player process. Default Rust tests also cover the incident timer, session
ownership, the headless prompt and the relay timing wire format.

The default contracts use injected launch backends, temporary values and synthetic
child processes. They do not open real player windows, read user credentials or
contact platforms. Contracts cover parallel sessions, UUID addressing, cancel and
stop separation, late results, interrupted relays, room-state distinction, bounded
rows, notifications and cleanup. Playback unit tests also exercise actual
synthetic READY-wait cancellation and owned-child cleanup.

Real player end-to-end playback, account login and long-duration streams require
the separately documented acceptance procedure; passing these contracts alone
does not establish those outcomes.
