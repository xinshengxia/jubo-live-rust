//! Conservative startup-only splice for AVC/AAC. The normal FLV reader still
//! validates the resulting stream. Nothing is changed until a complete prefix
//! proves a later random access point with playable audio and video after it.
use crate::flv::{self, FlvTag};

const MIN_TAIL_MS: u32 = 1_500;
const MAX_TAGS: usize = 2_048;
const MAX_GAP_MS: u32 = 500;

pub(super) fn video_pts(tag: &FlvTag) -> Option<u32> {
    let p = tag.payload();
    if tag.kind() != 9 || p.len() <= 5 || !matches!(p[0], 0x17 | 0x27) || p[1] != 1 {
        return None;
    }
    let offset = i32::from_be_bytes([0, p[2], p[3], p[4]]) << 8 >> 8;
    (offset.unsigned_abs() <= 1_000).then(|| tag.timestamp().checked_add_signed(offset))?
}

fn next_nal<'a>(bytes: &mut &'a [u8], width: usize) -> Option<&'a [u8]> {
    let (size, body) = bytes.split_at_checked(width)?;
    let length = size.iter().fold(0usize, |n, b| n * 256 + usize::from(*b));
    if length < 2 {
        return None;
    }
    let (nal, rest) = body.split_at_checked(length)?;
    if nal[0] & 0x80 != 0 {
        return None;
    }
    *bytes = rest;
    Some(nal)
}

#[derive(Clone, Copy)]
struct Avc<'a> {
    width: usize,
    sps: &'a [u8],
    pps: &'a [u8],
}

impl<'a> Avc<'a> {
    fn parse(p: &'a [u8]) -> Option<Self> {
        if !p.starts_with(&[0x17, 0, 0, 0, 0, 1]) {
            return None;
        }
        let mut record = p.get(5..)?;
        let width = usize::from(record.get(4)? & 3) + 1;
        if width == 3 || (record.get(5)? & 31) != 1 {
            return None;
        }
        record = record.get(6..)?;
        let sps = next_nal(&mut record, 2)?;
        if sps[0] & 31 != 7 || sps.len() < 4 || record.first() != Some(&1) {
            return None;
        }
        record = &record[1..];
        let pps = next_nal(&mut record, 2)?;
        if pps[0] & 31 != 8 {
            return None;
        }
        Some(Self { width, sps, pps })
    }

    fn is_idr(self, p: &[u8]) -> Option<bool> {
        let mut bytes = p.get(5..)?;
        let mut idr = None;
        let mut count = 0;
        while !bytes.is_empty() {
            count += 1;
            if count > 256 {
                return None;
            }
            let nal = next_nal(&mut bytes, self.width)?;
            match nal[0] & 31 {
                1 | 5 => {
                    let random_access = nal[0] & 31 == 5;
                    if idr.is_some_and(|v| v != random_access) {
                        return None;
                    }
                    idr = Some(random_access);
                }
                7 if nal == self.sps => {}
                8 if nal == self.pps => {}
                6 | 9 | 12 => {}
                _ => return None,
            }
        }
        idr
    }
}

fn aac_lc(p: &[u8]) -> bool {
    p.len() >= 4
        && p[0] >> 4 == 10
        && p[1] == 0
        && p[2] >> 3 == 2
        && ((p[2] & 7) << 1 | p[3] >> 7) < 13
        && (1..=7).contains(&((p[3] >> 3) & 15))
}

// Includes a possible trailing fragment. Never read beyond the byte budget
// just to finish another tag. The receiver will read the partial tag normally.
pub(super) fn trim(prefix: &mut Vec<u8>) -> Option<u32> {
    let mut input = prefix.as_slice();
    let header = flv::read_header(&mut input).ok()?;
    if header[4] != 5 {
        return None;
    }
    let mut video = None;
    let mut audio = None;
    let mut clocks: [Option<u32>; 2] = [None; 2];
    let mut last_pts = 0;
    let mut keys = Vec::new();
    let mut frames = Vec::new();
    let mut scratch = Vec::new();
    while input.len() >= 11 {
        let len = u32::from_be_bytes([0, input[1], input[2], input[3]]) as usize + 15;
        if input.len() < len {
            break;
        }
        if frames.len() >= MAX_TAGS {
            return None;
        }
        let from = prefix.len() - input.len();
        let p = &input[11..len - 4];
        let tag = flv::read_tag_reusing(&mut input, &mut scratch).ok()??;
        let ts = tag.timestamp();
        let mut media = None;
        match tag.kind() {
            18 if clocks == [None, None] => (),
            9 if tag.is_codec_header() => {
                if video.is_some_and(|previous| previous != p) {
                    return None;
                }
                Avc::parse(p)?;
                video = Some(p);
            }
            8 if tag.is_codec_header() => {
                if !aac_lc(p) || audio.is_some_and(|previous| previous != p) {
                    return None;
                }
                audio = Some(p);
            }
            8 if audio.is_some() && p.len() > 2 && p[0] >> 4 == 10 && p[1] == 1 => {
                media = Some(0);
            }
            9 => {
                let pts = video_pts(&tag)?;
                let idr = Avc::parse(video?)?.is_idr(p)?;
                if idr != (p[0] == 0x17) {
                    return None;
                }
                if idr {
                    if (ts.abs_diff(pts) > 250) || (keys.is_empty() && clocks[1].is_some()) {
                        return None;
                    }
                    keys.push((from, pts));
                }
                last_pts = last_pts.max(pts);
                media = Some(1);
            }
            _ => return None,
        }
        if let Some(slot) = media {
            if let Some(last) = clocks[slot]
                && ts.checked_sub(last)? > MAX_GAP_MS
            {
                return None;
            }
            clocks[slot] = Some(ts);
            if let [Some(a), Some(v)] = clocks
                && a.abs_diff(v) > MAX_GAP_MS
            {
                return None;
            }
        }
        frames.push((from, len, media, ts));
        scratch = tag.into_bytes();
    }
    let origin = keys.first()?.1;
    let tail = last_pts.min(clocks[0]?);
    let (cut, pts) = keys.into_iter().rev().find(|&(_, pts)| {
        (1_500..=4_000).contains(&pts.saturating_sub(origin))
            && tail.saturating_sub(pts) >= MIN_TAIL_MS
    })?;
    let delta = pts.checked_sub(origin)?;
    let first_audio = frames
        .iter()
        .find(|(_, _, track, t)| *track == Some(0) && *t >= pts)?
        .3;
    if first_audio - pts > 100 {
        return None;
    }
    let fragment = prefix.len() - input.len();
    let mut dest = header.len();
    for (from, len, track, ts) in frames {
        let keep = match track {
            Some(0) => ts >= pts,
            Some(_) => from >= cut,
            None => true,
        };
        if keep {
            prefix.copy_within(from..from + len, dest);
            dest += len;
        }
    }
    prefix.copy_within(fragment.., dest);
    prefix.truncate(dest + prefix.len() - fragment);
    Some(delta)
}

#[cfg(test)]
mod tests {
    use super::*;
    const HEADER: &[u8] = b"FLV\x01\x05\0\0\0\x09\0\0\0\0";
    const AVC: &[u8] = &[
        0x17, 0, 0, 0, 0, 1, 100, 0, 40, 255, 225, 0, 4, 103, 100, 0, 40, 1, 0, 2, 104, 42,
    ];
    const AAC: &[u8] = &[0xaf, 0, 0x12, 0x10];

    fn push(out: &mut Vec<u8>, kind: u8, ms: u32, bytes: &[u8]) {
        out.extend_from_slice(FlvTag::new(kind, ms, bytes).unwrap().as_bytes());
    }

    fn fixture(upper: u32, avc: &[u8], aac: &[u8], key: u8) -> Vec<u8> {
        let mut data = HEADER.to_vec();
        push(&mut data, 18, 0, b"metadata");
        push(&mut data, 9, 0, avc);
        push(&mut data, 8, 0, aac);
        for t in (0..=upper).step_by(50) {
            let idr = t % 2000 == 0;
            let frame = if idr { 0x17 } else { 0x27 };
            let nal = if !idr {
                0x41
            } else if t == 0 {
                0x65
            } else {
                key
            };
            push(
                &mut data,
                9,
                t + 5000,
                &[frame, 1, 0, 0, 50, 0, 0, 0, 2, nal, 42],
            );
            push(&mut data, 8, t + 5000, &[0xaf, 1, 42]);
        }
        data
    }

    #[test]
    fn selects_latest_safe_idr_aligns_cts_and_preserves_partial_tail() {
        let mut data = fixture(5600, AVC, AAC, 0x65);
        let tail = FlvTag::new(8, 10700, &[0xaf, 1, 55]).unwrap();
        data.extend_from_slice(&tail.as_bytes()[..13]);
        assert_eq!(trim(&mut data), Some(4000));
        data.extend_from_slice(&tail.as_bytes()[13..]);
        let mut bytes = data.as_slice();
        assert_eq!(flv::read_header(&mut bytes).unwrap(), HEADER);
        let mut frames = Vec::new();
        while let Some(t) = flv::read_tag(&mut bytes).unwrap() {
            frames.push(t);
        }
        assert_eq!(frames[0].payload(), b"metadata");
        assert_eq!(frames[1].payload(), AVC);
        assert_eq!(frames[2].payload(), AAC);
        assert_eq!(frames[3].timestamp(), 9000);
        assert_eq!(frames[3].payload()[9], 0x65);
        assert_eq!(
            frames
                .iter()
                .find(|f| f.kind() == 8 && !f.is_codec_header())
                .unwrap()
                .timestamp(),
            9050
        );
        assert_eq!(frames.last(), Some(&tail));
    }

    #[test]
    fn never_splices_unsupported_changed_or_discontinuous_media() {
        let valid = || fixture(4000, AVC, AAC, 0x65);
        let mut bad = vec![
            fixture(3500, AVC, AAC, 0x65), // 50 ms CTS leaves too little audio
            fixture(4000, AVC, AAC, 0x41), // key flag on a non-IDR
            fixture(4000, &AVC[..15], AAC, 0x65),
            fixture(4000, &[0x1c, 0, 0, 0, 0, 1], AAC, 0x65),
            fixture(4000, AVC, &[0xaf, 0], 0x65),
            fixture(4000, AVC, &[0xaf, 0, 0xff, 0xff], 0x65),
        ];
        for (kind, t, p) in [
            (8, 0, AAC),
            (9, 0, AVC),
            (8, 800, &[0xaf, 1, 3][..]),
            (8, 12000, &[0xaf, 1, 4][..]),
        ] {
            let mut data = valid();
            let mut changed = p.to_vec();
            if t == 0 {
                *changed.last_mut().unwrap() ^= 1;
            }
            push(&mut data, kind, t, &changed);
            bad.push(data);
        }
        let mut malformed = valid();
        *malformed.last_mut().unwrap() ^= 1;
        bad.push(malformed);
        for mut data in bad {
            let copy = data.clone();
            assert_eq!(trim(&mut data), None);
            assert_eq!(copy, data);
        }
    }

    #[test]
    fn presentation_clock_sign_extends_cts_and_rejects_overflow() {
        let pts = |at, cts: &[u8]| {
            let mut p = vec![0x27, 1];
            p.extend_from_slice(cts);
            p.push(1);
            video_pts(&FlvTag::new(9, at, &p).unwrap())
        };
        assert_eq!(pts(100, &[0xff, 0xff, 0xd8]), Some(60));
        assert_eq!(pts(0, &[0xff, 0xff, 0xd8]), None);
        assert_eq!(pts(u32::MAX, &[0, 0, 40]), None);
        assert_eq!(pts(100, &[0, 0, 40]), Some(140));
    }
}
