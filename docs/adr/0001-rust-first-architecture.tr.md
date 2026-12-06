[English](0001-rust-first-architecture.md) | [Türkçe](0001-rust-first-architecture.tr.md)

# ADR 0001: Rust-Öncelikli, FFI-Dostu Mimari

## Durum
Kabul Edildi

## Bağlam
**prisM. Engine**, Linux, Windows ve macOS üzerinde yüksek performanslı video kurgu, oynatma ve medya dönüştürme uygulamalarına (örneğin **triM**) güç verirken güvenilmeyen ikili medya akışlarını güvenli biçimde işlemelidir.

## Karar
1. **Rust birincil uygulama dilidir:** Tüm temel tipler, G/Ç, kapsayıcı ayrıştırma, çerçeve tamponları ve yerel kodekler Rust ile geliştirilir.
2. **FFI iyi tanımlanmış sınırlarda desteklenir:** Dogmatik olarak reddedilmez. Bir C/C++ kütüphanesi veya platform SDK'sı açık bir teknik avantaj sağladığında (ör. donanım hızlandırma), güvenli Rust arayüzleri (`media-codecs::Decoder` / `Encoder`) arkasında özel bir `media-ffi` crate'i içinde sarmalanabilir.
3. **Spekülatif FFI yok:** `media-ffi`, somut bir entegrasyon ihtiyacı doğana kadar ertelenmiştir.

## Sonuçlar
- Çekirdek boru hattı boyunca güçlü bellek güvenliği ve açık kaynak sahipliği.
- Güvenli genel API'ler ile gelecekteki `unsafe` yabancı bağlamalar arasında net ayrım.
- Faz 0–2 süresince sıfır harici C/C++ derleme aracı karmaşıklığı.
