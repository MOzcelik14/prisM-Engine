[English](README.md) | [Türkçe](README.tr.md)

<p align="center">
  <img src="assets/prism-engine-logo.svg" alt="prisM. Engine Logo" width="148" />
</p>

<h1 align="center">prisM. Engine</h1>

<p align="center">
  <strong>Yüksek performanslı demuxing, decoding, encoding, A/V senkronizasyonu ve gerçek zamanlı dışa aktarım için sıfır-FFmpeg, saf Rust tabanlı modüler multimedya motoru.</strong>
</p>

<p align="center">
  <a href="https://github.com/MOzcelik14/prisM-Engine/actions/workflows/ci.yml"><img src="https://github.com/MOzcelik14/prisM-Engine/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <img src="https://img.shields.io/badge/rust-1.85%2B-orange.svg" alt="MSRV 1.85+" />
  <img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg" alt="Lisans: MIT OR Apache-2.0" />
  <img src="https://img.shields.io/badge/ffmpeg-gerekmez-brightgreen.svg" alt="Sıfır FFmpeg Bağımlılığı" />
</p>

---

**prisM. Engine**, Rust (Edition 2024) ile geliştirilmiş bağımsız ve modüler bir multimedya altyapısıdır. Harici `ffmpeg`, `ffprobe` veya `ffplay` alt süreçleri başlatmadan başta [**triM**](https://github.com/MOzcelik14/triM) (doğrusal olmayan video düzenleyici) olmak üzere video kurgu, oynatma ve medya dönüştürme uygulamalarına güç verir. (**steM** gibi özel DAW/ses üretim uygulamaları ve **beaM** gibi fotoğraf düzenleyiciler kendi uzmanlaşmış motorlarını kullanır.)

## Temel Yetenekler

- **Sıfır FFmpeg Çalışma Zamanı Bağımlılığı** — Yerleşik demuxer, muxer, decoder, encoder, resampler ve renk uzayı dönüştürücüleri belirlenimci hata yönetimi ve işbirlikçi iptal (`CancellationToken`) desteğiyle doğrudan süreç içinde çalışır.
- **Kare Hassasiyetinde Arama (Frame-Accurate Seek) & A/V Senkronizasyonu** — `MediaSession` ve `PlaybackController`, anahtar kare + hedefe çözme (decode-to-target) araması, ana saat tabanlı ses/video senkronizasyonu ve geç kare atlama yönetimi sunar.
- **Sıfır-Kopya GPU Aktarımı & Havuzlu Bellek** — `VideoFramePool` ve `UploadView`, kareler arasında YUV/RGBA düzlemlerini yeniden kullanarak scrubbing ve oynatma sırasında bellek ayırma yükünü ortadan kaldırır.
- **SIMD Hızlandırmalı Renk Dönüşümü ve Ölçekleme** — Çalışma zamanında algılanan AVX2 destekli `yuv420p_to_rgba8` (BT.601, BT.709, BT.2020 dar/tam aralık) ile nearest, bilinear ve bicubic ölçekleme.
- **Sınırlandırılmış & Panic-Güvenli G/Ç** — Sıkı bellek limitleri, taşma kontrollü zaman tabanı hesaplamaları ve tüm çalışma alanında `missing_docs` + `clippy::pedantic` uyumluluğu.

---

## Desteklenen Formatlar & Kodekler

### Konteynerler

| Format | Demux | Mux | Probe | Notlar |
| :--- | :---: | :---: | :---: | :--- |
| **MP4 / MOV / M4A / fMP4** | Evet | Evet | Evet | `Mp4Demuxer`, `Mp4Muxer`, parçalı `moof`/`traf` desteği, kayıpsız remux |
| **Matroska / WebM** | Evet | — | Evet | `MkvDemuxer` (EBML/Cluster ayrıştırma, Cues arama, MKV → MP4 remux) |
| **WAV** | Evet | — | Evet | `WavDemuxer` (tam sayı PCM & IEEE float) |
| **FLAC** | Evet | — | Evet | `FlacDemuxer` |
| **Ogg** | Evet | — | Evet | `OggDemuxer` (Vorbis, FLAC, Opus paketleme & granule arama) |
| **MP3** | Evet | — | Evet | `Mp3Demuxer` (ID3v2 atlama + MPEG kare/Xing/VBRI başlık ayrıştırma) |

### Video Kodekleri

| Kodek | Çözme | Kodlama | Detaylar |
| :--- | :---: | :---: | :--- |
| **H.264 / AVC** | Evet | Evet | Yerleşik Baseline, Main & High profil çözücü (CAVLC & CABAC, B-kareler, 8×8 dönüşüm, deblocking, havuzlu DPB) + yerleşik H.264 kodlayıcı |

### Ses Kodekleri

| Kodek | Çözme | Kodlama | Detaylar |
| :--- | :---: | :---: | :--- |
| **AAC-LC** | Evet | Evet | Yerleşik AAC-LC çözücü (MDCT/IMDCT, TNS, Huffman tabloları) + yerleşik AAC-LC kodlayıcı |
| **PCM** | Evet | Evet | S16LE, S24LE, S32LE, F32LE planar ve interleaved |
| **FLAC** | Evet | — | Yerleşik saf Rust FLAC çözücü |
| **MP3** | Evet | — | Saf Rust MPEG-1/2 Layer III çözücü (`symphonia-bundle-mp3`) |
| **Vorbis** | Evet | — | Saf Rust Ogg & Matroska Vorbis çözücü (`symphonia-codec-vorbis`) |
| **ALAC** | Evet | — | Saf Rust Apple Lossless çözücü (`symphonia-codec-alac`) |

---

## Mimari

```text
Uygulama (triM / video araçları / ...)
    │
    ▼
media-engine      Üst düzey MediaSession, ExportSession, PlaybackController, Remuxer, CancellationToken
    ├── media-container   Demuxer / Muxer / Probe arayüzleri (MP4, MOV, fMP4, MKV, WAV, FLAC, Ogg, MP3)
    ├── media-codecs      Decoder / Encoder / CodecRegistry (H.264, AAC, PCM, FLAC, MP3, Vorbis, ALAC)
    ├── media-video       VideoFrame, VideoFramePool, UploadView, PixelFormat, AVX2 YUV→RGBA, Ölçekleyici
    ├── media-audio       AudioFrame, AudioBuffer, SampleFormat, ChannelLayout, Windowed-Sinc Resampler
    └── media-io          MediaSource, FileSource, MemorySource, StreamSource, ByteReader, BitReader
    │
    ▼
media-core        Packet, FrameInfo, TimeBase, Timestamp, Stream, MediaInfo, MediaError
```

### Çalışma Alanı Paketleri (Crates)

| Paket | Sorumluluk |
| :--- | :--- |
| [`media-core`](crates/media-core) | Konteyner ve kodek bağımsız temel tipler (`Packet`, `CodecId`, `TimeBase`, `Timestamp`, `MediaInfo`, `MediaError`) |
| [`media-io`](crates/media-io) | Aranabilir/akış tabanlı G/Ç kaynakları (`FileSource`, `MemorySource`, `StreamSource`), `ByteReader`, `BitReader` |
| [`media-container`](crates/media-container) | Format algılama (`probe_container`), `Demuxer`/`Muxer` trait'leri, MP4/MOV/fMP4/MKV/WAV/FLAC/Ogg/MP3 |
| [`media-video`](crates/media-video) | Video düzlemleri, `VideoFramePool`, sıfır-kopya `UploadView`, AVX2 YUV420p → RGBA8, ölçekleme |
| [`media-audio`](crates/media-audio) | Interleaved/planar ses kareleri, format dönüşümü, windowed-sinc yeniden örnekleme |
| [`media-codecs`](crates/media-codecs) | `Decoder`/`Encoder` trait'leri, `CodecRegistry`, yerleşik H.264/AAC/PCM/FLAC + Symphonia MP3/Vorbis/ALAC |
| [`media-engine`](crates/media-engine) | Birleşik `MediaSession`, `ExportSession`, `PlaybackController`, `remux_to_mp4`, `CancellationToken` |

Detaylı teknik mimari için [ARCHITECTURE.md](ARCHITECTURE.md) dosyasına göz atabilirsiniz.

---

## Hızlı Başlangıç

Gerekli paketleri `Cargo.toml` dosyanıza ekleyin:

```toml
[dependencies]
media-core = { git = "https://github.com/MOzcelik14/prisM-Engine.git", branch = "main" }
media-engine = { git = "https://github.com/MOzcelik14/prisM-Engine.git", branch = "main" }
media-video = { git = "https://github.com/MOzcelik14/prisM-Engine.git", branch = "main" }
```

### Medya Dosyası Açma, Kare Hassasiyetinde Arama ve Çözme

```rust
use std::time::Duration;
use media_core::{MediaType, Timestamp};
use media_engine::MediaSession;
use media_video::VideoFramePool;

fn main() -> media_core::Result<()> {
    let mut session = MediaSession::open_path_builtin("sample.mp4")?;
    let video_stream = session
        .media_info()
        .streams
        .iter()
        .find(|s| s.media_type == MediaType::Video)
        .expect("video stream");

    let stream_id = video_stream.id;
    let target = Timestamp::from_duration(Duration::from_secs(5), video_stream.time_base)?;
    session.seek_frame_accurate(stream_id, target, None)?;

    let pool = VideoFramePool::default();
    let rgba_frame = session.next_video_frame_rgba_pooled(&pool, None)?;
    println!("Çözülen RGBA kare: {}x{}", rgba_frame.width(), rgba_frame.height());
    Ok(())
}
```

### MP4 Kodlama ve Dışa Aktarım

```rust
use media_core::{FrameInfo, TimeBase};
use media_engine::{ExportConfig, ExportSession};
use media_video::{PixelFormat, VideoFrame};

fn export_clip(path: &str) -> media_core::Result<()> {
    let mut config = ExportConfig::new(1280, 720, 30, 1);
    config.audio = None; // veya AAC/PCM ses dışa aktarımı yapılandırın

    let mut export = ExportSession::create(path, config)?;
    let tb = TimeBase::new(1, 30)?;

    for pts in 0..30_i64 {
        let mut info = FrameInfo::new(tb);
        info.pts = Some(pts);
        info.duration = Some(1);
        let frame = VideoFrame::allocate(1280, 720, PixelFormat::Yuv420p, info)?;
        export.push_video(&frame, None)?;
    }

    let stats = export.finish(None)?;
    println!("{} video karesi dışa aktarıldı", stats.video_frames);
    Ok(())
}
```

---

## Derleme ve Test

**Gereksinimler:** Kararlı Rust araç zinciri (MSRV **1.85+**, Edition 2024), `rustfmt` ve `clippy`.

```bash
# Format kontrolü
cargo fmt --all -- --check

# Tüm hedeflerde sıkı Clippy denetimi
cargo clippy --workspace --all-targets -- -D warnings

# Birim, entegrasyon ve gerçek medya testleri
cargo test --workspace --all-targets

# Dokümantasyon testleri
cargo test --doc --workspace
```

---

## Katkıda Bulunma & Güvenlik

Katkılar hem İngilizce hem Türkçe olarak kabul edilir. Pull request açmadan önce [CONTRIBUTING.md](CONTRIBUTING.md) ve [SECURITY.md](SECURITY.md) belgelerini inceleyin.

## Lisans

Aşağıdaki lisanslardan dilediğiniz biri kapsamında çift lisanslıdır:

- **Apache License, Version 2.0** ([LICENSE-APACHE](LICENSE-APACHE))
- **MIT License** ([LICENSE-MIT](LICENSE-MIT))
