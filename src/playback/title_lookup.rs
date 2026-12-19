//! Optional PotPlayer metadata must never queue behind or delay media work.
use super::*;
use platforms::StreamHints;

const GRACE: Duration = Duration::from_millis(80);
const MAX_TITLES: usize = 4;
static ACTIVE: AtomicUsize = AtomicUsize::new(0);

struct Permit;
impl Drop for Permit {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(super) struct Pending(mpsc::Receiver<StreamHints>);

impl Pending {
    pub(super) fn start(target: &Target, vault: Option<&CookieVault>) -> Option<Self> {
        if target.platform == Platform::Douyin {
            return None;
        }
        // Saturation drops decoration, never an actual playback request.
        ACTIVE
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < MAX_TITLES).then_some(n + 1)
            })
            .ok()?;
        let permit = Permit;
        let (tx, rx) = mpsc::sync_channel(1);
        let target = target.clone();
        let vault = vault.cloned();
        thread::Builder::new()
            .name("pot-title".into())
            .spawn(move || {
                let _permit = permit;
                let _ = tx.send(platforms::playback_title_hints(&target, vault.as_ref()));
            })
            .ok()?;
        Some(Self(rx))
    }

    pub(super) fn finish(
        pending: &mut Option<Self>,
        known: &StreamHints,
        favorite: Option<&str>,
        control: &PlaybackControl,
    ) -> Result<StreamHints> {
        if known.anchor.is_some() && known.room_title.is_some() {
            *pending = None;
            return Ok(StreamHints::default());
        }
        let fallback = favorite.map(sanitize_title_text).filter(|s| !s.is_empty());
        let mut extra = StreamHints::default();
        if let Some(Self(rx)) = pending {
            let deadline = Instant::now()
                + if fallback.is_some() {
                    Duration::ZERO
                } else {
                    GRACE
                };
            loop {
                control.check_start()?;
                let left = deadline.saturating_duration_since(Instant::now());
                match rx.recv_timeout(left.min(Duration::from_millis(10))) {
                    Ok(hints) => {
                        extra = hints;
                        *pending = None;
                        break;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        *pending = None;
                        break;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() >= deadline => break,
                    _ => {}
                }
            }
        }
        extra.anchor = extra.anchor.or(fallback);
        Ok(extra)
    }

    pub(super) fn publish_late(
        self,
        known: StreamHints,
        title: String,
        control: PlaybackControl,
        observer: PlaybackObserver,
    ) {
        // The OS player title is fixed at launch. A late result may still
        // improve the workbench, never reopen or rename a different player.
        let _ = thread::Builder::new()
            .name("pot-title-follow".into())
            .spawn(move || {
                let Ok(extra) = self.0.recv_timeout(Duration::from_secs(5)) else {
                    return;
                };
                if control.is_running()
                    && !control.is_stop_requested()
                    && (extra.anchor.is_some() || extra.room_title.is_some())
                {
                    let updated = potplayer_base_title(&title, &known, &extra);
                    if updated != title {
                        notify(&observer, PlaybackEvent::PlayerTitle { title: updated });
                    }
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incomplete_title_does_not_hold_up_media_and_can_be_published_later() {
        let c = PlaybackControl::default();
        let (tx, rx) = mpsc::channel();
        let mut p = Some(Pending(rx));
        let start = Instant::now();
        let h = Pending::finish(&mut p, &StreamHints::default(), None, &c).unwrap();
        assert_eq!(h, StreamHints::default());
        assert!(start.elapsed() < Duration::from_millis(400));
        c.commit_running().unwrap();
        let (events, receiver) = mpsc::channel();
        p.unwrap().publish_late(
            StreamHints::default(),
            "fallback".into(),
            c,
            Arc::new(move |e| {
                let _ = events.send(e);
            }),
        );
        tx.send(StreamHints {
            anchor: Some("主播".into()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            receiver.recv_timeout(Duration::from_secs(2)).unwrap(),
            PlaybackEvent::PlayerTitle {
                title: "主播".into()
            }
        );
    }

    #[test]
    fn favorite_is_a_fallback_and_cancelled_requests_stop_waiting() {
        let c = PlaybackControl::default();
        let (tx, rx) = mpsc::channel();
        let mut pending = Some(Pending(rx));
        let h =
            Pending::finish(&mut pending, &StreamHints::default(), Some("  常看  "), &c).unwrap();
        assert_eq!(h.anchor.as_deref(), Some("常看"));
        tx.send(StreamHints {
            anchor: Some("实时".into()),
            ..Default::default()
        })
        .unwrap();
        let h = Pending::finish(&mut pending, &StreamHints::default(), Some("常看"), &c).unwrap();
        assert_eq!(h.anchor.as_deref(), Some("实时"));
        let (_tx, rx) = mpsc::channel();
        assert!(c.cancel_start());
        assert!(
            Pending::finish(&mut Some(Pending(rx)), &StreamHints::default(), None, &c).is_err()
        );
    }
}
