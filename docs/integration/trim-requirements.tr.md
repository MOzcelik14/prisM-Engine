[English](trim-requirements.md) | [Türkçe](trim-requirements.tr.md)

# triM. Entegrasyon Gereksinimleri ve Boşluk Analizi

Bu belge, **triM.** (Rust ile geliştirilen doğrusal olmayan video kurgu uygulaması) incelenerek çıkarılan teknik gereksinimleri **prisM. Engine** (Faz 0) ile karşılaştırır.  
**Kısıt:** **prisM. Engine**, **triM.**'den kesinlikle bağımsız kalır; uygulamaya özgü iş mantığı veya GPL-3.0 kodu motora aktarılmaz.

---

## 1. triM.'in Mevcut Mimari Özeti (Gözlemlenen)

| Alan | Mevcut triM. Mekanizması | Öncelikli Formatlar / Hedefler |
| :--- | :--- | :--- |
| **Medya Analizi (Probe)** | `ffprobe` çalıştırır (`trim-media/src/analyzer.rs`) | Süre, boyut, fps, kodekler, ses kanal/örnek hızı, opsiyonel SMPTE `timecode_start` |
| **Tarama (Scrubbing) / Tek Kare** | `ffmpeg` çalıştırır (`-ss ... -vframes 1 -pix_fmt rgba`) | `FrameBufferPool` içine `RGBA8` (`640x360` önizleme veya ölçekli) |
| **Oynatma Döngüsü** | Arka planda `ffmpeg` rawvideo stdout borusu (`PlaybackStreamer`) -> `mpsc::sync_channel` | `Arc<RgbaImage>` + `LruCache<(path, ms), Arc<RgbaImage>>` |
| **GPU Aktarımı** | `trim-render` (`glow` OpenGL 3.3 / GLES 3.0) | `glow::RGBA8` ile `tex_image_2d` / `tex_sub_image_2d` |
| **Ses Oynatma** | `AudioStreamPlayer` (`pw-cat`/`paplay`/`aplay` veya `ffplay`) | **48 kHz, 16-bit işaretli LE (`s16le`), stereo interleaved PCM** |
| **Proxy / Küçük Resim / Dalga Formu** | `trim-media/src/{proxy,thumbnail,waveform}.rs` | `>=1440p` için 720p proxy, zaman çizelgesi küçük resimleri, ses tepe değerleri |
| **Dışa Aktarım (Export)** | `trim-export` (`ffmpeg` filtre grafiği + önayarlar) | MP4 (`H.264` + `AAC`), donanım hızlandırma seçenekleri, iptal, loudness norm |

---

## 2. Gereksinimler ve Boşluk Analizi

### 2.1 Kare-Hassas Arama (Frame-Accurate Seeking) ve Rastgele Erişim
- **triM. İhtiyacı:** Zaman çizelgesi kesmeleri ve scrubbing, yalnızca bir önceki keyframe'e değil tam hedef kareye ulaşmayı gerektirir. Çok kanallı oynatma, harici süreç başlatmadan hızlı GOP-duyarlı arama ister.
- **Motordaki Mevcut Durum:** `Demuxer::seek(stream_id, timestamp, SeekMode)` (`KeyframeBefore` / `KeyframeAfter`) arayüzü mevcuttur. Henüz keyframe indeksi veya hedefe kadar çözme yardımcısı yoktur.
- **Boşluk:** Faz 2 demuxer'ları bellek içi keyframe indeksi (ör. MP4 `stss`) oluşturmalı; Faz 3 üst katman yardımcısı ise önceki keyframe'den ileri doğru çözüp hedef öncesi kareleri atabilmelidir.

### 2.2 Uçtan Uca Tam Sayı Zamanlama (Float Sapması Olmadan)
- **triM. İhtiyacı:** `trim-core` içinde `FrameRate { num, den }` ve `RationalTime { frames, rate }` bulunmasına rağmen `MediaItem` ve `PlaybackStreamer` hâlâ `f64` saniye kullanır (`(src_t * 1000.0).round() as u64`); bu da NTSC hızlarında (`24000/1001`, `30000/1001`, `60000/1001`) kayma riski taşır.
- **Motordaki Mevcut Durum:** `TimeBase`, `Rational` ve `Timestamp::rescale_to` 128-bit tam sayı aritmetiği (`i128`) kullanır.
- **Boşluk:** `TimeBase` <-> `Rational` dönüşümleri ve denetimli `Timestamp` aritmetiği (`checked_add` / `checked_sub`) eklenmelidir.

### 2.3 Decoder Oturum Yaşam Döngüsü ve Scrubbing Yeniden Kullanımı
- **triM. İhtiyacı:** Sürekli oynatma ve hızlı scrubbing, her aramada yeni süreç başlatmak yerine tek bir açık demuxer/decoder oturumunu (`open`, `seek`, `decode_next`, `flush`, `cancel`) yeniden kullanmalıdır.
- **Motordaki Mevcut Durum:** `Decoder` üzerinde `send_packet`, `receive_frame`, `flush` ve `reset` mevcuttur.
- **Boşluk:** Birleşik medya oturumu ve iptal tutamacı henüz yoktur (Faz 2/3 boru hattı katmanı için önerilmiştir).

### 2.4 Çerçeve Tampon Havuzu ve Sıfır-Kopya GPU Aktarımı
- **triM. İhtiyacı:** `FrameBufferPool`, kare başına bellek tahsisini önlemek için `Vec<u8>` tamponlarını geri dönüştürür. `trim-render` şu anda `RGBA8` dokuları bekler.
- **Motordaki Mevcut Durum:** `VideoFrame` ve `Plane`, `stride` ve `row_bytes` ile `Vec<u8>` sahipliği taşır; H.264 hedefi `PixelFormat::Yuv420p`'dir.
- **Boşluk:**
  1. `Plane` / `PixelBuffer`, harici havuzların `Vec<u8>` tamponlarını kopyalamadan geri alabilmesi için `into_vec()` / `into_planes()` sunmalıdır.
  2. `media-video` içinde `Yuv420p -> Rgba8` dönüşümü sağlanmalı (veya `trim-render` `Plane::stride()` ve `ColorSpace`/`ColorRange` kullanarak `Y/U/V` düzlemlerini doğrudan GPU'ya yüklemelidir).

### 2.5 Ses Çözme ve Örnek-Hassas A/V Senkronizasyonu
- **triM. İhtiyacı:** `AudioStreamPlayer`, `48 kHz`, `s16le` (`SampleFormat::I16`), stereo (`ChannelLayout::Stereo`), `SampleLayout::Interleaved` PCM bekler.
- **Motordaki Mevcut Durum:** `AudioFrame` `I16`/`F32`, `Interleaved`/`Planar`, `ChannelLayout` ve `FrameInfo` zaman damgalarını destekler.
- **Boşluk:** Ses decoder'ları (AAC/PCM) ve örnek hızı/format dönüştürücüsü (`F32 Planar -> I16 Interleaved 48kHz`) Faz 4'te uygulanacaktır.

### 2.6 Eşzamanlılık, İptal, İlerleme ve Hata Sınıflandırması
- **triM. İhtiyacı:** Çözme, proxy üretimi ve dışa aktarım arka plan iş parçacıklarında (`Send + Sync`) çalışır; görev iptali, ilerleme bildirimi ve kurtarılabilir/ölümcül hata ayrımı gerektirir.
- **Motordaki Mevcut Durum:** `MediaSource`, `Demuxer`, `Decoder`, `Encoder` `Send`'dir; `CodecRegistry` fabrikaları `Send + Sync`'dir.
- **Boşluk:** Şimdi `MediaError::is_recoverable()` / `is_unsupported_codec()` yardımcıları eklenmeli; hafif bir `CancellationToken` + `ProgressCallback` tasarımı ADR ile kayıt altına alınmalıdır.

### 2.7 Proxy, Küçük Resim ve Dalga Formu Kancaları
- **triM. İhtiyacı:** 720p proxy, zaman çizelgesi küçük resimleri ve ses dalga formu üretimi.
- **Motordaki Mevcut Durum:** Özel kanca henüz yok; `Demuxer` + `Decoder` üzerine (ör. yalnızca keyframe adımlama, yalnızca ses akışı çözme) temiz biçimde inşa edilebilir.

### 2.8 Dışa Aktarım (Encode / Mux) İhtiyaçları
- **triM. İhtiyacı:** `MP4` içinde `H.264` + `AAC`, preset/CRF kontrolü, donanım kodlayıcı seçimi, meta veri koruma ve iptal.
- **Motordaki Mevcut Durum:** `Muxer` ve `Encoder` arayüzleri Faz 0'da tanımlıdır; uygulama Faz 5'tedir.

### 2.9 Geri Dönüş (Fallback) Stratejisi (Strangler Yaklaşımı)
- **triM. İhtiyacı:** Aşamalı geçiş sırasında **triM.** önce **prisM. Engine**'i deneyecek, desteklenmeyen kapsayıcı veya kodeklerde (ör. H.265, ProRes, MKV) eski arka uca temiz biçimde düşecektir.
- **Motordaki Mevcut Durum:** `CodecRegistry::create_decoder` `MediaError::UnsupportedCodec(CodecId)` döndürür.
- **Boşluk:** Ana uygulamanın boru hattını açmadan önce desteği sorgulayabilmesi için `CodecRegistry::supports_decoder(&CodecId) -> bool` ve `MediaError::is_unsupported_codec()` eklenmelidir.
