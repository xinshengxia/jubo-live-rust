//! Compressed media time, using the real production state machines.
use crate::{
    core::Player,
    flv::{FlvTag, ReconnectTimeline},
    playback_health::{Mode, Monitor, Reading, Sample},
    relay::RelayConnectionState as State,
};
use std::time::{Duration, Instant};

#[test]
fn eight_hour_media_clock_and_reconnects() {
    let start = Instant::now();
    let mut timeline = ReconnectTimeline::default();
    let mut audio = FlvTag::new(8, 0, &[0xaf, 1, 0, 0]).unwrap();
    let mut video = FlvTag::new(9, 0, &[0x17, 1, 0, 0]).unwrap();
    let (mut last_audio, mut last_video, mut resets, mut tags) = (0, 0, 0, 0);
    for ms in (0..28_800_000_u32).step_by(20) {
        let reset = ms >= 18_000_000 && ms % 60_000 == 0;
        let raw = if ms < 18_000_000 {
            ms + 5000
        } else {
            ms % 60_000
        };
        if reset {
            timeline.begin_reconnect();
            resets += 1;
        }
        if ms % 40 == 0 {
            video.set_timestamp(raw);
            assert!(
                timeline.accept(&mut video) && video.timestamp() > last_video,
                "{ms}"
            );
            last_video = video.timestamp();
            tags += 1;
        }
        if reset {
            audio.set_timestamp(59980);
            assert!(!timeline.accept(&mut audio), "stale audio accepted at {ms}");
        }
        audio.set_timestamp(raw);
        assert!(
            timeline.accept(&mut audio) && audio.timestamp() > last_audio,
            "{ms}"
        );
        last_audio = audio.timestamp();
        assert_eq!(last_audio - last_video, ms % 40);
        tags += 1;
    }
    assert_eq!((tags, resets), (2_160_000, 180));
    assert_eq!(last_audio, 28_800_000 - 20 + 5000 - resets * 19);
    assert_eq!(timeline.epochs(), 180);
    assert_eq!(timeline.discarded_epoch_tail(), 180);
    assert!(!timeline.exhausted());
    eprintln!(
        "media_ms=28800000 tags={tags} resets={resets} elapsed_ms={}",
        start.elapsed().as_millis()
    );
}

#[test]
fn eight_hour_health_trace() {
    let mut monitor = Monitor::default();
    let start = Instant::now();
    let (mut alerts, mut restored) = (0, 0);
    for s in (0..=28_800_u64).step_by(2) {
        let phase = s % 600;
        let stuck = (10..40).contains(&phase);
        let disconnected = (180..212).contains(&phase);
        let paused = (300..420).contains(&phase);
        let position = match phase {
            10..40 => 8,
            40 | 42 => phase - 30,
            212 | 214 => phase - 32,
            180..212 => 178,
            300..420 => 298,
            _ => phase,
        };
        let now = start + Duration::from_secs(s);
        let sample = Reading {
            connection: 1,
            state: if disconnected {
                State::PlayerDisconnected
            } else {
                State::Streaming
            },
            reason: None,
            video: 1 + s * 25,
            bytes: s << 20,
            video_age_ms: Some(100),
            write_age_ms: Some(10),
            writing_ms: None,
            max_write_ms: 1,
            timeouts: 0,
            player: Sample {
                mode: if paused {
                    Mode::Paused
                } else if phase == 460 {
                    Mode::Seeking
                } else {
                    Mode::Running
                },
                position: Some(position * 1000),
                cache_ms: Some(if disconnected { 0 } else { 1500 }),
                ..Default::default()
            },
        };
        if let Some(line) = monitor.observe(Player::Mpv, now, (phase != 500).then_some(sample)) {
            if line.contains("issue=") {
                assert!(matches!(phase, 30 | 200), "unexpected prompt at {s}");
                alerts += 1;
            }
            if line.contains("recovery_ms=") {
                assert!(matches!(phase, 42 | 214), "unexpected recovery at {s}");
                restored += 1;
            }
        }
        if !stuck && !disconnected {
            assert!(monitor.view(now).alert.is_none(), "stale alert at {s}");
        }
    }
    assert_eq!((alerts, restored), (96, 96));
}
