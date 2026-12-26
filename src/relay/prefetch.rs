//! One warm upstream per explicitly launched FLV session. The relay socket
//! remains available while DNS, TLS and the first media request are in flight.
//! No upstream cache is shared between rooms, players or reconnect attempts.
use super::*;
use std::io::Cursor;

pub(super) type Body = Box<dyn Read + Send>;
const EDGE_BYTES: usize = 2 * 1024 * 1024;
const EDGE_WINDOW: Duration = Duration::from_millis(150);
const PROBE_BYTES: usize = 4 * 1024 * 1024;
const PROBE_WINDOW: Duration = Duration::from_secs(2);
const MAX_AGE: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrefetchMode {
    Mpv,
    PotPlayer,
    FollowLive,
}

pub(super) struct Prepared {
    pub stream: ResolvedStream,
    pub body: Result<Body>,
}

enum Slot {
    Opening(mpsc::Sender<()>, mpsc::Receiver<Prepared>),
    Probing,
    Returned(Prepared),
    Closed,
}

pub(super) struct Warmup {
    mode: Option<PrefetchMode>,
    started: Instant,
    slot: Mutex<Slot>,
    pub trace: Option<Arc<crate::startup::Trace>>,
}

impl Warmup {
    pub fn start(config: &RelayConfig, resolver: Arc<dyn StreamResolver>) -> Arc<Self> {
        let mut slot = Slot::Closed;
        let trace = config
            .prefetch
            .and_then(|_| crate::startup::Trace::inherit())
            .map(Arc::new);
        if let Some(t) = &trace {
            t.mark("relay_listening");
        }
        if let Some(mode) = config.prefetch {
            let (wake, request) = mpsc::channel();
            let (ready, rx) = mpsc::sync_channel(1);
            let config = config.clone();
            if thread::Builder::new()
                .name("relay-prefetch".into())
                .spawn(move || {
                    if mode == PrefetchMode::PotPlayer {
                        // PotPlayer normally opens its probe about two seconds after
                        // launch. Do not buffer two extra seconds of old video. An
                        // earlier GET wakes us immediately instead of paying a timer.
                        if matches!(
                            request.recv_timeout(Duration::from_millis(1500)),
                            Err(mpsc::RecvTimeoutError::Disconnected)
                        ) {
                            return;
                        }
                    }
                    let Ok(stream) = resolver.resolve() else {
                        return;
                    };
                    // The player can disconnect or miss the warmup window.
                    // Evict a failed address even if no one claims the error.
                    let result = open_upstream(&stream, &config)
                        .inspect_err(|_| resolver.discard_failed_stream(&stream));
                    if mode == PrefetchMode::FollowLive {
                        match result {
                            Ok(response) => {
                                let (tx, rx) = mpsc::channel();
                                let body = Box::new(EdgeReader::new(rx)) as Body;
                                if ready
                                    .send(Prepared {
                                        stream,
                                        body: Ok(body),
                                    })
                                    .is_ok()
                                {
                                    collect(response, tx);
                                }
                            }
                            Err(error) => {
                                let _ = ready.send(Prepared {
                                    stream,
                                    body: Err(error),
                                });
                            }
                        }
                    } else {
                        let body = result.map(|response| Box::new(response) as Body);
                        let _ = ready.send(Prepared { stream, body });
                    }
                })
                .is_ok()
            {
                slot = Slot::Opening(wake, rx);
            }
        }
        Arc::new(Self {
            mode: config.prefetch,
            started: Instant::now(),
            slot: Mutex::new(slot),
            trace,
        })
    }

    pub fn expire(&self) -> bool {
        if self.mode.is_none() {
            return true;
        }
        if self.started.elapsed() >= MAX_AGE {
            *self.slot.lock().unwrap_or_else(|e| e.into_inner()) = Slot::Closed;
            return true;
        }
        false
    }

    pub fn take(
        self: &Arc<Self>,
        player: &TcpStream,
        stats: &StreamStatistics,
    ) -> Option<Prepared> {
        if self.mode.is_none() || self.started.elapsed() >= MAX_AGE || stats.id > 2 {
            return None;
        }
        let pot = stats.chunked && self.mode == Some(PrefetchMode::PotPlayer);
        let (wake, rx) = {
            let mut guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
            match std::mem::replace(&mut *guard, Slot::Closed) {
                Slot::Opening(wake, rx) => {
                    if pot {
                        *guard = Slot::Probing;
                    }
                    (wake, rx)
                }
                Slot::Returned(prepared) if pot => {
                    stats.log(diag::Level::Info, "startup: resumed PotPlayer probe");
                    return Some(prepared);
                }
                _ => return None,
            }
        };
        let _ = wake.send(());
        let mut prepared = loop {
            match rx.recv_timeout(RESOLVE_POLL_INTERVAL) {
                Ok(result) => break result,
                Err(mpsc::RecvTimeoutError::Timeout)
                    if !client_gone(player) && self.started.elapsed() < RESOLVE_DEADLINE =>
                {
                    continue;
                }
                _ => return None,
            }
        };
        if pot && let Ok(body) = prepared.body {
            prepared.body = Ok(Box::new(Probe {
                warmup: Arc::downgrade(self),
                stats: stats.store.clone(),
                id: stats.id,
                stream: prepared.stream.clone(),
                source: Some(body),
                prefix: Some(Vec::new()),
                start: Instant::now(),
            }));
        }
        stats.log(diag::Level::Info, "startup: claimed warm upstream");
        Some(prepared)
    }
}

// A short *closed* PotPlayer probe may surrender its upstream. Replay every
// byte fetched into BufReader (including unread bytes) before continuing the
// exact same HTTP response. A concurrent client uses the ordinary resolver.
struct Probe {
    warmup: std::sync::Weak<Warmup>,
    stats: Arc<Mutex<RelayStatistics>>,
    id: u64,
    stream: ResolvedStream,
    source: Option<Body>,
    prefix: Option<Vec<u8>>,
    start: Instant,
}

impl Read for Probe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let result = self.source.as_mut().unwrap().read(buf);
        if let Some(bytes) = self.prefix.as_mut() {
            match &result {
                Ok(n)
                    if *n > 0
                        && bytes.len() + n <= PROBE_BYTES
                        && self.start.elapsed() < PROBE_WINDOW =>
                {
                    bytes.extend_from_slice(&buf[..*n])
                }
                _ => self.prefix = None,
            }
        }
        result
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        let Some(prefix) = self.prefix.take() else {
            return;
        };
        if self.start.elapsed() >= PROBE_WINDOW || prefix.is_empty() {
            return;
        }
        let Some(warm) = self.warmup.upgrade() else {
            return;
        };
        if warm.started.elapsed() >= MAX_AGE {
            return;
        }
        let closed = self
            .stats
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .connections
            .iter()
            .any(|r| {
                r.id == self.id
                    && r.upstream_attempts == 1
                    && r.forwarded_bytes > 0
                    && matches!(
                        r.state,
                        RelayConnectionState::PlayerDisconnected
                            | RelayConnectionState::WriteFailed
                    )
            });
        if !closed {
            return;
        }
        let mut slot = warm.slot.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*slot, Slot::Probing) {
            let body = PrefixReader::new(prefix, self.source.take().unwrap());
            *slot = Slot::Returned(Prepared {
                stream: self.stream.clone(),
                body: Ok(Box::new(body)),
            });
        }
    }
}

// Read::chain keeps its exhausted first reader until the CDN response ends.
// Release the probe buffer as soon as its last byte has been handed over.
struct PrefixReader<R> {
    prefix: Cursor<Vec<u8>>,
    rest: R,
}

impl<R: Read> PrefixReader<R> {
    fn new(bytes: Vec<u8>, rest: R) -> Self {
        Self {
            prefix: Cursor::new(bytes),
            rest,
        }
    }
}

impl<R: Read> Read for PrefixReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.prefix.get_ref().is_empty() {
            return self.rest.read(buf);
        }
        let n = self.prefix.read(buf)?;
        if self.prefix.position() == self.prefix.get_ref().len() as u64 {
            self.prefix = Cursor::default();
        }
        Ok(n)
    }
}

// A blocking HTTP read must never extend the observation window. Hand off
// the prefix separately from the in-flight read and then return the response
// itself. After the handoff the normal relay has no producer thread.
enum Part {
    Bytes(Instant, Vec<u8>),
    Rest(Body),
    End(io::Result<()>),
}

fn collect(mut response: impl Read + Send + 'static, tx: mpsc::Sender<Part>) {
    let mut remaining = EDGE_BYTES;
    let mut first = None;
    let mut buffer = vec![0; UPSTREAM_READ_BUFFER];
    for _ in 0..1024 {
        let limit = remaining.min(buffer.len());
        if limit == 0 || first.is_some_and(|t: Instant| t.elapsed() >= EDGE_WINDOW) {
            break;
        }
        match response.read(&mut buffer[..limit]) {
            Ok(0) => {
                let _ = tx.send(Part::End(Ok(())));
                return;
            }
            Ok(n) => {
                let now = Instant::now();
                if first.is_some_and(|at| now.duration_since(at) >= EDGE_WINDOW) {
                    buffer.truncate(n);
                    let _ = tx.send(Part::Rest(Box::new(PrefixReader::new(buffer, response))));
                    return;
                }
                first.get_or_insert(now);
                remaining -= n;
                if tx.send(Part::Bytes(now, buffer[..n].to_vec())).is_err() {
                    return;
                }
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => {
                let _ = tx.send(Part::End(Err(e)));
                return;
            }
        }
    }
    let _ = tx.send(Part::Rest(Box::new(response)));
}

struct EdgeReader {
    rx: mpsc::Receiver<Part>,
    prefix: Cursor<Vec<u8>>,
    rest: Option<Body>,
    end: Option<io::Result<()>>,
    initialized: bool,
}

impl EdgeReader {
    fn new(rx: mpsc::Receiver<Part>) -> Self {
        Self {
            rx,
            prefix: Cursor::new(Vec::new()),
            rest: None,
            end: None,
            initialized: false,
        }
    }
    fn receive(&mut self, deadline: Option<Instant>) -> io::Result<Option<Instant>> {
        let part = match deadline {
            None => self.rx.recv().ok(),
            Some(at) => match self
                .rx
                .recv_timeout(at.saturating_duration_since(Instant::now()))
            {
                Ok(p) => Some(p),
                Err(mpsc::RecvTimeoutError::Timeout) => return Ok(None),
                Err(mpsc::RecvTimeoutError::Disconnected) => None,
            },
        }
        .ok_or_else(|| io::Error::new(ErrorKind::UnexpectedEof, "startup reader closed"))?;
        match part {
            Part::Bytes(at, bytes) => {
                self.prefix.get_mut().extend_from_slice(&bytes);
                return Ok(Some(at));
            }
            Part::Rest(body) => self.rest = Some(body),
            Part::End(end) => self.end = Some(end),
        }
        Ok(None)
    }
}

impl Read for EdgeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if !self.initialized {
            self.initialized = true;
            if let Some(first) = self.receive(None)? {
                let deadline = first + EDGE_WINDOW;
                while self.prefix.get_ref().len() < EDGE_BYTES {
                    let Some(at) = self.receive(Some(deadline))? else {
                        break;
                    };
                    if at >= deadline {
                        break;
                    }
                }
                if let Some(ms) = super::keyframe::trim(self.prefix.get_mut()) {
                    diag::log(
                        "relay",
                        diag::Level::Info,
                        &format!("startup: AVC random access advanced_ms={ms}"),
                    );
                }
            }
        }
        loop {
            let n = self.prefix.read(buf)?;
            if n > 0 {
                return Ok(n);
            }
            self.prefix = Cursor::default();
            if let Some(rest) = self.rest.as_mut() {
                return rest.read(buf);
            }
            if let Some(end) = self.end.take() {
                end?;
                self.end = Some(Ok(()));
                return Ok(0);
            }
            self.receive(None)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn probe_fixture(data: Vec<u8>) -> (Arc<Warmup>, StreamStatistics, Probe) {
        let warm = Arc::new(Warmup {
            mode: Some(PrefetchMode::PotPlayer),
            started: Instant::now(),
            slot: Mutex::new(Slot::Probing),
            trace: None,
        });
        let stats = StreamStatistics::begin(Arc::new(Mutex::new(RelayStatistics::default())), None);
        stats.attempt(false);
        stats.forwarded(13, false);
        let source = Probe {
            warmup: Arc::downgrade(&warm),
            stats: stats.store.clone(),
            id: stats.id,
            stream: ResolvedStream {
                url: "https://example.test/live.flv".into(),
                title: String::new(),
                headers: Default::default(),
            },
            source: Some(Box::new(Cursor::new(data))),
            prefix: Some(Vec::new()),
            start: Instant::now(),
        };
        (warm, stats, source)
    }

    #[test]
    fn replay_prefix_releases_its_capacity_before_waiting_for_live_bytes() {
        let mut prefix = Vec::with_capacity(PROBE_BYTES);
        prefix.extend_from_slice(&[10, 20, 30]);
        let mut source = PrefixReader::new(prefix, Cursor::new([40, 50]));
        let mut buf = [0; 8];
        source.read_exact(&mut buf[..1]).unwrap();
        assert_eq!(source.read(&mut []).unwrap(), 0);
        assert!(source.prefix.get_ref().capacity() >= PROBE_BYTES);
        assert_eq!(source.read(&mut buf[1..]).unwrap(), 2);
        assert_eq!(source.rest.position(), 0);
        assert_eq!(source.prefix.get_ref().capacity(), 0);
        source.read_exact(&mut buf[3..5]).unwrap();
        assert_eq!(&buf[..5], &[10, 20, 30, 40, 50]);
        assert_eq!(source.read(&mut buf).unwrap(), 0);
    }

    #[test]
    fn failed_warmup_discards_address_before_a_player_claims_it() {
        struct InvalidAddress(mpsc::Sender<String>);
        impl StreamResolver for InvalidAddress {
            fn resolve(&self) -> Result<ResolvedStream> {
                Ok(ResolvedStream {
                    url: "invalid-media-url".into(),
                    title: String::new(),
                    headers: Default::default(),
                })
            }

            fn discard_failed_stream(&self, failed: &ResolvedStream) {
                let _ = self.0.send(failed.url.clone());
            }
        }
        let (tx, rx) = mpsc::channel();
        let _warmup = Warmup::start(
            &RelayConfig {
                prefetch: Some(PrefetchMode::Mpv),
                ..RelayConfig::default()
            },
            Arc::new(InvalidAddress(tx)),
        );
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(3)).unwrap(),
            "invalid-media-url"
        );
    }

    #[test]
    fn only_a_finished_short_probe_can_surrender_an_unbroken_response() {
        let input = vec![10, 20, 30, 40, 50, 60];
        let (warm, stats, mut probe) = probe_fixture(input.clone());
        probe.read_exact(&mut [0; 4]).unwrap();
        assert!(matches!(*warm.slot.lock().unwrap(), Slot::Probing));
        stats.finish(
            RelayConnectionState::PlayerDisconnected,
            Some(RelayFailure::PlayerDisconnected),
        );
        drop(probe);
        let Slot::Returned(prepared) =
            std::mem::replace(&mut *warm.slot.lock().unwrap(), Slot::Closed)
        else {
            panic!("response not returned")
        };
        let mut replay = Vec::new();
        prepared.body.unwrap().read_to_end(&mut replay).unwrap();
        assert_eq!(input, replay);
        for reason in [
            "eof",
            "too_large",
            "timeout",
            "concurrent",
            "retry",
            "invalid",
        ] {
            let (warm, stats, mut probe) = probe_fixture(if reason == "too_large" {
                vec![0; PROBE_BYTES + 2]
            } else {
                input.clone()
            });
            probe.read_exact(&mut [0; 2]).unwrap();
            match reason {
                "eof" => {
                    probe.read_to_end(&mut Vec::new()).unwrap();
                }
                "too_large" => {
                    probe.read_exact(&mut vec![0; PROBE_BYTES]).unwrap();
                }
                "timeout" => probe.start = Instant::now() - PROBE_WINDOW,
                "concurrent" => *warm.slot.lock().unwrap() = Slot::Closed,
                "retry" => stats.attempt(true),
                _ => {}
            }
            if reason != "invalid" {
                stats.finish(
                    RelayConnectionState::WriteFailed,
                    Some(RelayFailure::PlayerWriteFailed),
                );
            }
            drop(probe);
            assert!(
                !matches!(*warm.slot.lock().unwrap(), Slot::Returned(_)),
                "{reason}"
            );
        }
    }

    #[test]
    fn a_silent_upstream_cannot_hold_an_available_prefix_past_the_timer() {
        let (tx, rx) = mpsc::channel();
        let first = Instant::now();
        tx.send(Part::Bytes(first, b"FLV".to_vec())).unwrap();
        let (done, received) = mpsc::channel();
        let worker = thread::spawn(move || {
            let mut reader = EdgeReader::new(rx);
            let mut head = [0; 3];
            reader.read_exact(&mut head).unwrap();
            done.send((head, first.elapsed())).unwrap();
            let mut tail = Vec::new();
            reader.read_to_end(&mut tail).unwrap();
            tail
        });
        let (head, elapsed) = received.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(&head, b"FLV");
        assert!(elapsed >= EDGE_WINDOW);
        tx.send(Part::Bytes(Instant::now(), b"abc".to_vec()))
            .unwrap();
        tx.send(Part::Rest(Box::new(Cursor::new(b"def")))).unwrap();
        assert_eq!(worker.join().unwrap(), b"abcdef");
    }

    #[test]
    fn oversized_or_unrecognized_input_is_passed_once_with_the_original_error() {
        let (tx, rx) = mpsc::channel();
        let input = vec![42; EDGE_BYTES + 5000];
        collect(Cursor::new(input.clone()), tx);
        let mut output = Vec::new();
        EdgeReader::new(rx).read_to_end(&mut output).unwrap();
        assert_eq!(input, output);
        let (tx, rx) = mpsc::channel();
        tx.send(Part::Bytes(Instant::now(), vec![2, 3, 4])).unwrap();
        tx.send(Part::End(Err(ErrorKind::TimedOut.into()))).unwrap();
        output.clear();
        let error = EdgeReader::new(rx).read_to_end(&mut output).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::TimedOut);
        assert_eq!(output, vec![2, 3, 4]);
    }
}
