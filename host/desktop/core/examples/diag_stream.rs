use std::fs;
use std::time::{Duration, Instant};

use zanshin_host_core::stream::capture::DesktopCapture;
use zanshin_host_core::stream::encoder::new_h264_encoder;
use zanshin_host_core::stream::nv12::bgra_to_nv12;

fn main() {
    let out_dir = std::env::var("DIAG_OUT")
        .unwrap_or_else(|_| "C:/Users/artem/AppData/Local/Temp/opencode/diag".to_string());
    fs::create_dir_all(&out_dir).unwrap();

    let mut capture = DesktopCapture::new().expect("capture");
    let info = capture.info().clone();
    println!("capture info: {info:?}");
    let mut bgra = Vec::new();
    let mut pitch = 0usize;
    let mut seen = false;
    for _ in 0..20 {
        match capture.next_frame(Duration::from_millis(200), |data, p, _w, _h| {
            pitch = p;
            bgra = data.to_vec();
            seen = true;
        }) {
            Ok(true) if seen => break,
            _ => continue,
        }
    }
    println!("frame seen={seen} pitch={pitch} bytes={}", bgra.len());
    let w = info.width as usize;
    let h = info.height as usize;
    fs::write(format!("{out_dir}/frame.bgra"), &bgra).unwrap();

    let mut nv12 = Vec::new();
    let written = bgra_to_nv12(&bgra, pitch, w, h, &mut nv12);
    println!("nv12 written={written} len={}", nv12.len());
    fs::write(format!("{out_dir}/frame.nv12"), &nv12).unwrap();

    for (label, prefer_hw) in [("hw", true), ("sw", false)] {
        match new_h264_encoder(info.width, info.height, 30, 8_000_000, prefer_hw) {
            Ok(mut encoder) => {
                println!("{label} encoder: {:?}", encoder.info());
                let mut bitstream = Vec::new();
                let mut total_packets = 0usize;
                let mut keyframes = 0usize;
                let start = Instant::now();
                let mut slowest = Duration::ZERO;
                for i in 0..30 {
                    let t = Instant::now();
                    let packets = encoder
                        .encode_frame(&nv12, i * 333_333, 333_333)
                        .expect("encode");
                    let dt = t.elapsed();
                    slowest = slowest.max(dt);
                    for packet in packets {
                        total_packets += 1;
                        if packet.keyframe {
                            keyframes += 1;
                        }
                        bitstream.extend_from_slice(&packet.data);
                    }
                    if i == 0 {
                        println!("{label} first frame took {dt:?}");
                    }
                }
                let elapsed = start.elapsed();
                println!(
                    "{label}: 30 frames in {elapsed:?} -> {:.1} fps, packets={total_packets} keyframes={keyframes} bytes={} slowest={slowest:?}",
                    30.0 / elapsed.as_secs_f64(),
                    bitstream.len()
                );
                fs::write(format!("{out_dir}/bitstream_{label}.h264"), &bitstream).unwrap();
            }
            Err(error) => println!("{label} encoder failed: {error}"),
        }
    }
}
