[English](0003-trim-alignment-and-fallback.md) | [Türkçe](0003-trim-alignment-and-fallback.tr.md)

# ADR 0003: Tüketici Hizalaması ve Strangler Geri Dönüş (Fallback) Sözleşmesi

## Durum
Kabul Edildi (Faz 0 hizalaması) / Faz 2–4 için öneriler kaydedildi

## Bağlam
**triM.** (GPL-3.0-or-later), bir arka uç arayüzünün arkasında strangler yaklaşımıyla aşamalı olarak geçecek şekilde **prisM. Engine**'in (MIT OR Apache-2.0) ilk gerçek tüketicisi olacaktır. Motor; **triM.**'e özgü hiçbir tip, iş mantığı veya GPL-3.0 kodu sızdırmadan NLE gereksinimlerini (tam sayı zamanlama, kare-hassas arama, temiz fallback) karşılamalıdır.

## Karar
1. **Kesin bağımsızlık:** **prisM. Engine** hiçbir zaman **triM.**'e bağımlı olmaz ve yalnızca alana özgü olmayan multimedya ilkelleri sunar.
2. **Deterministik geri dönüş (fallback) sözleşmesi:**
   - `CodecRegistry::supports_decoder(&CodecId)`, tüketicilerin boru hattı açmadan önce kodek desteğini kontrol etmesini sağlar.
   - `MediaError::is_unsupported()` / `is_unsupported_codec()` ve `is_recoverable()`, ana uygulamaya `UnsupportedCodec` / `UnsupportedFormat` durumunda eski arka uca temiz biçimde düşme sinyali verir.
3. **Tam sayı zamanlama:** `TimeBase::from_rational` / `as_rational` ve `Timestamp::checked_add` / `checked_sub`, `f64` kayması olmadan kayıpsız kare-PTS eşlemesi sağlar.
4. **Ertelenen öneriler (Faz 2–4 için):**
   - Kare-hassas GOP-duyarlı arama için bir `MediaSession` / `SeekablePipeline` yardımcısı (keyframe'den ileri çözüp hedef öncesi kareleri atma).
   - Uzun süren proxy/dışa aktarım işlemleri için hafif bir `CancellationToken` ve `ProgressCallback` arayüzü.

## Sonuçlar
- **triM.**, ya hep ya hiç şeklinde bir yeniden yazım gerektirmeden kodek/kapsayıcı bazında **prisM. Engine**'e geçebilir.
- Motor lisansı temiz biçimde `MIT OR Apache-2.0` olarak kalır.
