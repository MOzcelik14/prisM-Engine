[English](README.md) | [Türkçe](README.tr.md)

<p align="center">
  <img src="assets/prism-engine-logo.svg" alt="prisM. Engine Logo" width="160" />
</p>

# prisM. Engine

> **Durum: Aktif Geliştirme (Faz 0–6 Tamamlandı, Faz 7 Devam Ediyor).**  
> **prisM. Engine** artık yerel MP4/MOV/fMP4/MKV demuxing, H.264 (Baseline/Main/High) & AAC-LC/PCM çözme/kodlama, A/V senkronizasyonu ve sıfır-kopya GPU düzlem aktarımını desteklemekte olup `triM`, `steM` ve `beaM` entegrasyonları sürmektedir.

**prisM. Engine**, yüksek performanslı medya işleme için tasarlanmış modüler ve bağımsız bir multimedya motorudur. Öncelikli olarak Rust ile geliştirilmekte olup, **prisM Suite** ekosistemindeki uygulamalar (**triM** — video kurgu, **steM** — ses prodüksiyonu, **beaM** — görüntü işleme) için ortak medya altyapısını sağlamak üzere tasarlanmıştır; uygulamaya özgü iş mantığından tamamen bağımsızdır.

---

## Felsefe

- **Rust-öncelikli (Rust-first):** Bellek güvenliği, güçlü tip sistemi, açık sahiplik (ownership) modeli ve öngörülebilir eşzamanlılık (concurrency) ana mimari katmanı oluşturur.
- **FFI-dostu:** Teknik olarak gerekçelendirildiğinde yerel C/C++ veya platforma özgü hızlandırma kütüphaneleri güvenli Rust sınırları arkasında entegre edilebilir.
- **FFmpeg-bağımsız:** FFmpeg bir çalışma zamanı (runtime) bağımlılığı **değildir**. Motor hiçbir zaman `ffmpeg`, `ffprobe` veya `ffplay` alt süreçleri (subprocess) başlatmaz.
- **Modüler ve Çapraz Platform:** Linux, Windows ve macOS üzerinde temiz crate sınırları.

---

## Mimari Genel Bakış

```text
Uygulama (triM / steM / beaM / ...)
    |
    v
prisM. Engine Genel API (planlanan)
    |
    +---- media-container (Demuxer / Muxer / Probe arayüzleri)
    +---- media-codecs    (Decoder / Encoder / Registry)
    +---- media-video     (VideoFrame / Plane / PixelFormat)
    +---- media-audio     (AudioFrame / AudioBuffer / SampleFormat)
    +---- media-io        (MediaSource / FileSource / MemorySource / ByteReader)
    |
    v
media-core (Packet / Frame / TimeBase / Timestamp / Stream / MediaInfo / MediaError)
```

Ayrıntılı teknik açıklamalar için [ARCHITECTURE.tr.md](ARCHITECTURE.tr.md) belgesine bakınız.

### Workspace Crate'leri

| Crate | Sorumluluk | Mevcut Durum |
| :--- | :--- | :--- |
| `media-core` | Temel tipler (`Packet`, `Frame`, `TimeBase`, `Timestamp`, `Stream`, `MediaInfo`, `MediaError`) | Faz 0 tamamlandı |
| `media-io` | G/Ç arayüzleri, okuyucular ve bit akışı ayrıştırıcı (`MediaSource`, `FileSource`, `MemorySource`, `StreamSource`, `ByteReader`, `BitReader`) | Faz 1 tamamlandı |
| `media-engine` | Üst seviye oturum arayüzü (`MediaSession`, kare-hassas arama, `CancellationToken`) | Faz 4 tamamlandı |
| `media-container` | Kapsayıcı arayüzleri ve MP4/MOV demuxer (`Demuxer`, `Muxer`, `ProbeResult`, `Mp4Demuxer`, `probe_mp4`) | Faz 2 tamamlandı |
| `media-video` | Video tamponları ve formatları (`VideoFrame`, `Plane`, `PixelFormat`, `ColorSpace`) | Faz 0 tamamlandı |
| `media-audio` | Ses tamponları ve formatları (`AudioFrame`, `AudioBuffer`, `SampleFormat`, `ChannelLayout`) | Faz 0 tamamlandı |
| `media-codecs` | Kodek arayüzleri ve kayıt defteri (`Decoder`, `Encoder`, `CodecRegistry`) | Faz 0 arayüzleri |

> Not: `media-ffi` crate'i, somut bir yabancı kütüphane entegrasyon ihtiyacı doğana kadar bilinçli olarak ertelenmiştir.

---

## Mevcut Uygulama Durumu

- **Tamamlananlar:** Cargo workspace (Rust edition 2024), temel veri tipleri, taşma korumalı zaman tabanı (`TimeBase`) dönüştürme, sınırlı bellek tahsisli G/Ç okuyucuları, boyut doğrulamalı video/ses çerçeve (frame) tahsisi, kapsayıcı/kodek arayüz sınırları, birim/entegrasyon testleri ve Linux CI.
- **Henüz geliştirilmemiş olanlar:** MP4/MOV demuxing, H.264/AVC çözme (decoding), ses çözme, kodlama (encoding), piksel/renk uzayı dönüşüm hatları ve donanım hızlandırma.

---

## Derleme ve Test

### Gereksinimler

- Kararlı (Stable) Rust araç zinciri (MSRV 1.85+, `rust-toolchain.toml` ile `stable`)
- `rustfmt` ve `clippy`

### Komutlar

```bash
# Biçimlendirme kontrolü
cargo fmt --all -- --check

# Uyarıları hata kabul ederek Clippy çalıştırma
cargo clippy --workspace --all-targets -- -D warnings

# Tüm workspace crate'lerini derleme
cargo build --workspace --all-targets

# Birim ve entegrasyon testlerini çalıştırma
cargo test --workspace --all-targets

# Dokümantasyon testlerini çalıştırma
cargo test --doc --workspace
```

---

## Yol Haritası

**Faz 1 (Medya G/Ç)**, **Faz 2 (MP4/MOV Demuxing)** ve **Faz 3 (H.264/AVC 8-bit 4:2:0 Decoding)** adımlarını içeren aşamalı geliştirme planı için [ROADMAP.tr.md](ROADMAP.tr.md) belgesine bakınız.

---

## Katkıda Bulunma

Katkılar hem İngilizce hem de Türkçe olarak memnuniyetle karşılanır. Pull request açmadan önce lütfen [CONTRIBUTING.tr.md](CONTRIBUTING.tr.md) ve [SECURITY.tr.md](SECURITY.tr.md) belgelerini okuyunuz.

---

## Lisans

Bu proje, tercihinize göre aşağıdaki iki lisanstan biri altında lisanslanmıştır:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT License ([LICENSE-MIT](LICENSE-MIT))
