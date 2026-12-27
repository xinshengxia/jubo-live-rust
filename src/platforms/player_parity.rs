//! Common offline acceptance vectors. Keep the fixture in sync with the other desktop client.
use super::parse_bili_play_for_qn;
use crate::{chat_pipeline, core::Target, player_metrics::PotProgressGate};
use serde_json::json;

fn selected(qn: &str, levels: &str) -> String {
    let formats: Vec<_> = levels.split(',').enumerate().map(|(i, level)| {
        json!({"format_name":"flv","codec":[{"codec_name":"avc","current_qn":level.parse::<i64>().unwrap(),
            "base_url":format!("/{level}-{i}.flv"),"url_info":[{"host":"https://cdn.bilivideo.com","extra":"?fixture=1"}]}]})
    }).collect();
    let root =
        json!({"code":0,"data":{"playurl_info":{"playurl":{"stream":[{"format":formats}]}}}});
    let stream = parse_bili_play_for_qn(&root, "fixture", Some(qn.parse().unwrap()), true).unwrap();
    stream
        .url
        .rsplit('/')
        .next()
        .unwrap()
        .split('-')
        .next()
        .unwrap()
        .to_owned()
}

#[test]
fn player_parity() {
    let mut counts = std::collections::HashMap::new();
    for entry in include_str!("../../tests/fixtures/player-parity.txt").lines() {
        if entry.is_empty() || entry.starts_with('#') {
            continue;
        }
        let v: Vec<_> = entry.split('|').collect();
        let result = match v[0] {
            "room" => Target::parse(v[1])
                .map(|t| format!("{}:{}", t.platform, t.room))
                .unwrap_or_else(|_| "reject".into()),
            "quality" => selected(v[1], v[2]),
            "progress" => {
                let mut gate = PotProgressGate::default();
                let mut confirmed = false;
                for sample in v[1].split(';') {
                    let f: Vec<_> = sample.split(',').collect();
                    confirmed = gate.observe(
                        f[0].parse().unwrap(),
                        f[1].parse().unwrap(),
                        f[2].parse().unwrap(),
                        f[3].parse().unwrap(),
                    );
                }
                u8::from(confirmed).to_string()
            }
            "capacity" => chat_pipeline::adaptive_chat_capacity(
                v[1].parse().unwrap(),
                v[2].parse().unwrap(),
                v[3].parse().unwrap(),
            )
            .to_string(),
            "delay" => {
                chat_pipeline::fine_delay(v[1].parse().unwrap(), v[2].parse().unwrap()).to_string()
            }
            _ => panic!("unknown vector: {entry}"),
        };
        assert_eq!(result, *v.last().unwrap(), "{entry}");
        *counts.entry(v[0]).or_insert(0) += 1;
    }
    for (kind, min) in [
        ("room", 10),
        ("quality", 5),
        ("progress", 9),
        ("capacity", 5),
        ("delay", 4),
    ] {
        assert!(counts[kind] >= min, "{kind}");
    }
}
