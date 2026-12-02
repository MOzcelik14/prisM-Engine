//! Zero-dependency release performance benchmarks for **prisM. Engine**.
//!
//! Run with: `cargo bench -p media-engine`

use std::hint::black_box;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use media_core::{FrameInfo, MediaType, TimeBase, Timestamp};
use media_engine::MediaSession;
use media_video::{
    ColorRange, ColorSpace, FramePool, PixelFormat, ScaleAlgorithm, VideoFrame, VideoFramePool,
    scale_video_frame, scale_video_frame_pooled, yuv420p_to_rgba8, yuv420p_to_rgba8_pooled,
};

fn bench_op<F: FnMut()>(name: &str, iters: u32, mut f: F) {
    // Warmup
    for _ in 0..3 {
        f();
    }
    let start = Instant::now();
    for _ in 0..iters {
        f();
    }
    let elapsed = start.elapsed();
    let per_iter_us = elapsed.as_secs_f64() * 1_000_000.0 / f64::from(iters);
    println!("{name:<42} {iters:>6} iters | {per_iter_us:>10.2} us/iter");
}

fn main() {
    println!("=== prisM. Engine Release Benchmarks ===");

    let info = FrameInfo::new(TimeBase::MICROSECONDS);
    let pool = Arc::new(VideoFramePool::new(8, 256 * 1024 * 1024));

    bench_op("1080p Yuv420p VideoFrame::allocate", 100, || {
        let f = VideoFrame::allocate(1920, 1080, PixelFormat::Yuv420p, info).expect("alloc");
        black_box(f);
    });

    bench_op("1080p Yuv420p VideoFramePool acquire/drop", 1000, || {
        let f = VideoFramePool::acquire_guarded(&pool, 1920, 1080, PixelFormat::Yuv420p, info)
            .expect("pool acquire");
        black_box(&*f);
    });

    let mut src_yuv =
        VideoFrame::allocate(1920, 1080, PixelFormat::Yuv420p, info).expect("src yuv");
    src_yuv.color_space = ColorSpace::Bt709;
    src_yuv.color_range = ColorRange::Limited;

    bench_op("1080p Yuv420p -> Rgba8 (BT.709)", 50, || {
        let rgba = yuv420p_to_rgba8(&src_yuv).expect("convert");
        black_box(rgba);
    });

    bench_op("1080p Yuv420p -> Rgba8 (Pooled)", 50, || {
        let rgba = yuv420p_to_rgba8_pooled(&src_yuv, pool.as_ref()).expect("convert pooled");
        black_box(&rgba);
        pool.release(rgba);
    });

    bench_op("1080p -> 540p Yuv420p Bilinear scale", 50, || {
        let scaled =
            scale_video_frame(&src_yuv, 960, 540, ScaleAlgorithm::Bilinear).expect("scale");
        black_box(scaled);
    });

    bench_op("1080p -> 540p Yuv420p Bilinear (Pooled)", 50, || {
        let scaled =
            scale_video_frame_pooled(&src_yuv, 960, 540, ScaleAlgorithm::Bilinear, pool.as_ref())
                .expect("scale pooled");
        black_box(&scaled);
        pool.release(scaled);
    });

    bench_op("1080p -> 540p Yuv420p Bicubic scale", 25, || {
        let scaled = scale_video_frame(&src_yuv, 960, 540, ScaleAlgorithm::Bicubic).expect("scale");
        black_box(scaled);
    });

    let asset = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-assets/synth_64x64_main_cabac_bframes.mp4");
    if asset.exists() {
        let mut session = MediaSession::open_path_builtin(&asset).expect("open asset");
        let stream = session
            .media_info()
            .streams
            .iter()
            .find(|s| s.media_type == MediaType::Video)
            .expect("video stream");
        let sid = stream.id;
        let target = Timestamp::new(500, TimeBase::MILLIS)
            .rescale_to(stream.time_base)
            .expect("rescale");

        bench_op("64x64 CABAC B-frame seek_frame_accurate", 50, || {
            let f = session
                .seek_frame_accurate(sid, target, None)
                .expect("seek");
            black_box(f);
        });
    }
}
