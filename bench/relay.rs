#![allow(dead_code)]
#[path = "../src/flv.rs"]
mod flv;
use std::{hint::black_box, io::Cursor, time::Instant};

fn fixture(reset: bool) -> Vec<u8> {
    let mut input = Vec::new();
    for i in 0..4096 {
        let mut body = vec![1; if i % 2 == 0 { 256 } else { 4096 }];
        body[0] = if i % 2 == 0 { 0xaf } else { 0x27 };
        let t = if reset { i % 512 } else { i };
        let tag = flv::FlvTag::new(8 + (i % 2) as u8, t / 2 * 20, &body).unwrap();
        input.extend_from_slice(tag.as_bytes());
    }
    input
}

fn process(input: &[u8], reset: bool) -> u64 {
    let mut reader = Cursor::new(input);
    let mut scratch = Vec::new();
    let mut clock = flv::ReconnectTimeline::default();
    let mut last = [0; 2];
    let mut sum = 0;
    for i in 0..4096 {
        if reset && i > 0 && i % 512 == 0 {
            clock.begin_reconnect();
        }
        let mut tag = flv::read_tag_reusing(&mut reader, &mut scratch)
            .unwrap()
            .unwrap();
        assert!(clock.accept(&mut tag));
        let ts = tag.timestamp();
        assert!(i < 2 || ts > last[i % 2]);
        last[i % 2] = ts;
        sum += ts as u64;
        scratch = tag.into_bytes();
    }
    assert_eq!(reader.position(), input.len() as u64);
    assert_eq!(clock.epochs(), if reset { 7 } else { 0 });
    sum
}

fn main() {
    let cases = [fixture(false), fixture(true)];
    for round in 0..36 {
        for j in 0..2 {
            let index = (round + j) % 2;
            let start = Instant::now();
            let mut check = 0;
            for _ in 0..16 {
                check += black_box(process(black_box(&cases[index]), index == 1));
            }
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            if round >= 5 {
                println!(
                    "{},{},{:.6},{}",
                    round - 4,
                    ["steady", "reconnect"][index],
                    ms,
                    check
                );
            }
        }
    }
}
