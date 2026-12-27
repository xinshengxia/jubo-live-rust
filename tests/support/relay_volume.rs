//! Explicitly requested loopback test. About 8 GiB cross both sockets;
//! neither the synthetic source nor the client accumulates the media.
use super::*;

#[test]
#[ignore = "large local transfer; run with --ignored --nocapture"]
fn one_chunked_response_crosses_4_and_8_gib() -> Result<()> {
    const PACKETS: u32 = 131_200;
    const SIZE: usize = 65_536;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}/fixture.flv", listener.local_addr()?);
    let start_time = Instant::now();
    let worker = thread::spawn(move || -> Result<()> {
        let mut upstream = listener.accept()?.0;
        upstream.set_read_timeout(Some(Duration::from_secs(8)))?;
        upstream.set_write_timeout(Some(Duration::from_secs(30)))?;
        let mut req = Vec::new();
        let mut ch = [0];
        while !req.ends_with(b"\r\n\r\n") && req.len() < 16384 {
            upstream.read_exact(&mut ch)?;
            req.push(ch[0]);
        }
        write!(
            upstream,
            "HTTP/1.1 200 OK\r\nContent-Type: video/x-flv\r\nConnection: close\r\n\r\n"
        )?;
        upstream.write_all(HEADER)?;
        let mut payload = vec![0; SIZE - 15];
        payload[1] = 1;
        let mut packet = FlvTag::new(9, 0, &payload)?.as_bytes().to_vec();
        let pace = Instant::now();
        for n in 0..PACKETS {
            let ms = (n + 1) * 220;
            packet[0] = if n % 2 == 0 { 9 } else { 8 };
            packet[11] = if n % 2 == 0 { 0x17 } else { 0xaf };
            packet[4..7].copy_from_slice(&ms.to_be_bytes()[1..]);
            packet[7] = (ms >> 24) as u8;
            packet[SIZE - 5] = n as u8;
            upstream.write_all(&packet)?;
            if (n + 1) % 64 == 0 {
                let due = Duration::from_millis(u64::from(n + 1) * 1000 / 2048);
                if let Some(wait) = due.checked_sub(pace.elapsed()) {
                    thread::sleep(wait);
                }
            }
        }
        Ok(())
    });
    let (address, relay, count) = start(
        RelayConfig {
            upstream_timeout: Duration::from_secs(8),
            write_timeout: RelayConfig::default().write_timeout,
            idle_timeout: Duration::from_secs(2),
            max_reconnects: 0,
            ..config()
        },
        url,
    );
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(300))
        .build()?;
    let mut stream = client
        .get(format!(
            "http://{address}/live.flv?t=synthetic-session&player=potplayer"
        ))
        .send()?
        .error_for_status()?;
    assert_eq!(stream.headers()["transfer-encoding"], "chunked");
    let mut data = vec![0u8; SIZE];
    stream.read_exact(&mut data[..HEADER.len()])?;
    assert_eq!(&data[..HEADER.len()], HEADER);
    for n in 0..PACKETS {
        // Exceed the upstream track deadline but stay under the production
        // player write timeout. A paused reader must not starve the tracks.
        if n == 65_536 {
            thread::sleep(Duration::from_secs(13));
        }
        stream.read_exact(&mut data)?;
        let ms = u32::from_be_bytes([data[7], data[4], data[5], data[6]]);
        assert_eq!(ms, (n + 1) * 220);
        assert_eq!(data[0], if n % 2 == 0 { 9 } else { 8 });
        assert_eq!(data[SIZE - 5], n as u8);
    }
    let bytes = u64::from(PACKETS) * SIZE as u64 + HEADER.len() as u64;
    assert!(bytes > (8_u64 << 30));
    drop(stream);
    worker.join().unwrap()?;
    relay.join().unwrap()?;
    assert_eq!(count.load(Ordering::SeqCst), 1);
    eprintln!(
        "relay_bytes={bytes} tags={PACKETS} paused_ms=13000 elapsed_ms={}",
        start_time.elapsed().as_millis()
    );
    Ok(())
}
