[English](ARCHITECTURE.md) | [Türkçe](ARCHITECTURE.tr.md)

# Mimari

## 1. Workspace Tasarımı

**prisM. Engine**, Rust edition 2024 kullanan modüler bir Cargo workspace olarak yapılandırılmıştır. Üst katmanların döngüsel bağımlılık olmadan bağımsız gelişebilmesi için her crate tek ve net bir sorumluluğa sahiptir.

```text
media-codecs  --->  media-video, media-audio  --->  media-core
media-container --> media-io                  --->  media-core
```

### Crate Sorumlulukları

- **`media-core`**: Dış bağımlılığı olmayan temel sözlük (`Packet`, `Frame`, `FrameInfo`, `TimeBase`, `Timestamp`, `Rational`, `Stream`, `StreamId`, `MediaInfo`, `Metadata`, `CodecId`, `CodecParameters`, `MediaError`).
- **`media-io`**: Bayt düzeyinde giriş soyutlamaları (`MediaSource`, `FileSource`, `MemorySource`) ve güvenilmeyen medya akışlarından okunan bellek tahsislerini sınırlayan `ByteReader`.
- **`media-container`**: Demuxing (`Demuxer`), muxing (`Muxer`), arama (`SeekMode`) ve format algılama (`ProbeResult`, `ProbeConfidence`) arayüzleri.
- **`media-video`**: Video çerçeve ve piksel temsilleri (`VideoFrame`, `PixelBuffer`, `Plane`, `PixelFormat`, `ChromaSubsampling`, `ColorSpace`, `ColorRange`).
- **`media-audio`**: Ses çerçeve ve örnek temsilleri (`AudioFrame`, `AudioBuffer`, `SampleFormat`, `SampleLayout`, `ChannelLayout`).
- **`media-codecs`**: Push/pull kodek arayüzleri (`Decoder`, `Encoder`), `DecodedFrame`, yetenek meta verileri (`CodecCapabilities`, `CodecDescriptor`) ve `CodecRegistry`.

### Ertelenen Crate: `media-ffi`

`media-ffi` crate'i Faz 0 aşamasında **oluşturulmamıştır**. Somut bir yabancı kütüphane hedefi olmadan spekülatif FFI sarmalayıcıları eklemek mimari değer katmadan bakım yükü oluşturur. Teknik olarak gerekçelendirilen bir C/C++ kodek veya platform SDK entegrasyonu gerektiğinde, `unsafe` bağlamaları izole etmek ve güvenli `media-codecs::Decoder` / `Encoder` uygulamaları sunmak üzere `media-ffi` eklenecektir.

---

## 2. Medya Veri Akışı

```text
MediaSource (FileSource / MemorySource)
    |
    v
Demuxer::next_packet()  --->  Packet (sıkıştırılmış baytlar + pts/dts + time_base)
    |
    v
Decoder::send_packet(&packet)
Decoder::receive_frame() ---> DecodedFrame::Video(VideoFrame) | DecodedFrame::Audio(AudioFrame)
```

---

## 3. Çerçeve (Frame) ve Paket Yaşam Döngüsü

1. **Demuxing**: Demuxer, `MediaSource` / `ByteReader` üzerinden kapsayıcı çerçevesini okur, temel akış verilerini sahipliği kendisine ait `Packet` tamponlarına çıkarır ve kapsayıcı düzeyindeki `pts`, `dts`, `duration`, `time_base` ile `PacketFlags` (ör. `KEYFRAME`) bayraklarını ekler.
2. **Decoding**: Çağıran taraf `Decoder::send_packet` ile `Packet` referanslarını iletir. H.264 gibi kodekler Çözülmüş Resim Tamponu (DPB) kullanarak çerçeveleri yeniden sıraladığı için, yeterli referans çerçeve veya AU sınırı oluşana kadar `receive_frame` `MediaError::NeedMoreData` döndürebilir.
3. **Boşaltma (Draining) ve Arama (Seeking)**: Akış sonunda `Decoder::flush`, tamponlanmış çerçevelerin `MediaError::EndOfStream` dönene kadar boşaltılmasını sağlar. Arama sırasında `Demuxer::seek` kapsayıcıyı konumlandırır ve `Decoder::reset` eski DPB durumunu temizler.

---

## 4. Kapsayıcı / Kodek Ayrımı

Kapsayıcılar (ör. MP4/MOV) ve kodekler (ör. H.264/AVC) kesin olarak ayrılmıştır:
- `media-container`, hiçbir zaman `media-codecs`, `media-video` veya `media-audio` crate'lerine bağımlı değildir.
- Demuxer'lar `CodecParameters` (MP4'teki `avcC` gibi bant dışı `extra_data` dahil) ve `Packet` değerleri üretir.
- Kodekler, kendilerine hangi kapsayıcının veri sağladığını bilmeden `CodecParameters` ve `Packet` değerlerini tüketir.

---

## 5. Rust / FFI Sınırları

- Tüm crate'lerdeki genel (public) API'ler %100 güvenli (safe) Rust ile yazılır.
- Workspace genelinde `unsafe_code = "warn"` etkindir.
- İleride eklenecek her `unsafe` blok (SIMD intrinsics veya C/C++ FFI) küçük, izole ve tüm değişmezleri (invariants) açıklayan bir `// SAFETY:` yorumu ile belgelenmiş olmalıdır.
- Yabancı kütüphane tipleri genel motor API'lerine asla sızdırılmaz.

---

## 6. Hata Yönetimi

Hata üretebilen tüm işlemler `media_core::Result<T>` (`Result<T, MediaError>`) döndürür.
- `std::io::ErrorKind::UnexpectedEof` doğrudan `MediaError::UnexpectedEof` hatasına dönüştürülür.
- Bozuk başlıklar, geçersiz stride değerleri, sıfır/taşan boyutlar ve aşırı büyük bellek tahsis istekleri paniklemek yerine deterministik olarak `InvalidData`, `InvalidDimensions` veya `BufferTooSmall` hatalarıyla reddedilir.
- Akış kontrolü durumları (`NeedMoreData`, `EndOfStream`) nöbetçi değerler veya panikler yerine açık hata varyantlarıdır.

---

## 7. Bellek Sahipliği ve Sınırlı Tahsis

- `Packet`, `VideoFrame` ve `AudioFrame`, arka plandaki `Vec<u8>` / `Plane` bellek tahsislerinin açık sahibidir.
- `ByteReader::read_vec_bounded(len, max_bytes)`, bozuk veya kötü niyetli kapsayıcı kutu boyutlarının bellek taşmasına (OOM) yol açmasını engeller.
- `Plane::new`, `VideoFrame::allocate` ve `AudioFrame::allocate` tamsayı taşmasını önlemek için denetimli aritmetik (`checked_mul`, `div_ceil`) kullanır.

---

## 8. Eşzamanlılık (Concurrency) Stratejisi

- Temel arayüzler (`MediaSource`, `Demuxer`, `Decoder`, `Encoder`) `Send` gerektirir; böylece boru hatları demuxer ve decoder örneklerini özel işçi iş parçacıklarına (worker threads) taşıyabilir.
- `CodecRegistry` fabrika fonksiyonları `Send + Sync` gerektirir; paylaşılan bir kayıt defteri farklı iş parçacıklarında bağımsız decoder örnekleri oluşturabilir.
- Gelecekteki çok iş parçacıklı çözme (çerçeve ve slice düzeyinde paralellik), genel `Decoder` arayüzünü karmaşıklaştırmadan kodek uygulamalarının içinde kapsüllenecektir.

---

## 9. Gelecekteki Donanım Hızlandırma

Donanım hızlandırma arka uçları (ör. VA-API, VideoToolbox, Direct3D/MediaFoundation, Vulkan Video), `CodecCapabilities { hardware_accelerated: true, .. }` ile `CodecRegistry` üzerinden entegre edilecektir. Uygulamalar boru hattı kodunu değiştirmeden `CodecDescriptor` aracılığıyla arka uçları sorgulayabilecek veya önceliklendirebilecektir.
