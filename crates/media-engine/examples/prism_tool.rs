//! Minimal zero-dependency CLI tool demonstrating `prisM. Engine` container probing,
//! lossless MP4 remuxing, and full A/V decoding.

use std::env;
use std::error::Error;
use std::time::Instant;

use media_codecs::DecodedFrame;
use media_container::open_demuxer;
use media_core::MediaError;
use media_engine::{MediaSession, remux_path_to_mp4};
use media_io::FileSource;

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = env::args().collect();
    if args.len() < 3 {
        print_usage();
        return Err("missing command or input path".into());
    }

    match args[1].as_str() {
        "probe" => cmd_probe(&args[2])?,
        "remux" => {
            if args.len() < 4 {
                print_usage();
                return Err("remux requires <input> <output.mp4>".into());
            }
            cmd_remux(&args[2], &args[3])?;
        }
        "decode-stats" => cmd_decode_stats(&args[2])?,
        other => {
            print_usage();
            return Err(format!("unknown subcommand: {other}").into());
        }
    }

    Ok(())
}

fn print_usage() {
    println!("Usage:");
    println!("  prism_tool probe <input>");
    println!("  prism_tool remux <input> <output.mp4>");
    println!("  prism_tool decode-stats <input>");
}

fn cmd_probe(path: &str) -> Result<(), Box<dyn Error>> {
    let demuxer = open_demuxer(FileSource::open(path)?)?;
    let info = demuxer.media_info();
    let dur_secs = info.duration.map_or(0.0, |d| d.as_secs_f64());
    println!(
        "format={} duration={dur_secs:.3}s streams={}",
        info.format_name,
        info.streams.len()
    );
    for stream in &info.streams {
        let extra = if let Some(v) = &stream.codec.video {
            format!("{}x{}", v.width, v.height)
        } else if let Some(a) = &stream.codec.audio {
            format!("{}Hz/{}ch", a.sample_rate, a.channels)
        } else {
            "-".to_owned()
        };
        println!(
            "  stream#{} type={:?} codec={} time_base={} {}",
            stream.id.0, stream.media_type, stream.codec.codec_id, stream.time_base, extra
        );
    }
    Ok(())
}

fn cmd_remux(input: &str, output: &str) -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let stats = remux_path_to_mp4(input, output)?;
    println!(
        "remuxed {} streams, {} packets ({} bytes) -> {} in {:.2?}",
        stats.streams,
        stats.packets,
        stats.bytes,
        output,
        start.elapsed()
    );
    Ok(())
}

fn cmd_decode_stats(path: &str) -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let mut session = MediaSession::open_path_builtin(path)?;
    let mut video_frames = 0_usize;
    let mut audio_frames = 0_usize;
    loop {
        match session.next_frame() {
            Ok((_id, DecodedFrame::Video(_))) => video_frames += 1,
            Ok((_id, DecodedFrame::Audio(_))) => audio_frames += 1,
            Err(MediaError::EndOfStream) => break,
            Err(err) => return Err(err.into()),
        }
    }
    println!(
        "decoded video_frames={video_frames} audio_frames={audio_frames} elapsed={:.2?}",
        start.elapsed()
    );
    Ok(())
}
