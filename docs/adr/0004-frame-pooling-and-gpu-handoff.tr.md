[English](0004-frame-pooling-and-gpu-handoff.md) | [Türkçe](0004-frame-pooling-and-gpu-handoff.tr.md)

# ADR 0004: Çerçeve Tampon Havuzlama ve GPU Aktarım Stratejisi

## Durum
Kabul Edildi (Faz 0 sahiplik kancaları) / Önerildi (Faz 3/6 için `FramePool` ve renk dönüşümü)

## Bağlam
Video kurgu uygulamaları 24–60+ fps hızında sürekli kare çözer ve GPU'ya yükler. Her karede megabaytlarca bellek tahsis edip serbest bırakmak bellek ayırıcı yükü oluşturur; ayrıca **prisM. Engine**'in H.264 decoder'ı `PixelFormat::Yuv420p` üretirken **triM.**'in `GpuCompositor` bileşeni şu anda `RGBA8` doku yükler.

## Karar
1. **Sıfır-kopya tampon geri kazanımı (Uygulandı):** `Plane::into_vec(self)` ve `PixelBuffer::into_planes(self)`, tüketicilerin sahipli `Vec<u8>` tamponlarını ek kopyalama yapmadan kendi sınırlı havuzlarına geri alabilmesini sağlar.
2. **Renk dönüşümü ve GPU aktarımı (Faz 3 için önerildi):**
   - Yalnızca `RGBA8` destekleyen GPU işleyicilerin doğrudan çalışabilmesi için `media-video` içinde (`ColorSpace` ve `ColorRange` uyumlu) `Yuv420p -> Rgba8` dönüştürücüsü sağlanacaktır.
   - `Plane::stride()` ve `Plane::row_bytes()` açık tutularak GPU işleyicilerin CPU dönüşümü olmadan `Y`, `U`, `V` düzlemlerini doğrudan fragment shader'a (`GL_UNPACK_ROW_LENGTH`) yükleyebilmesi desteklenir.
3. **Motor düzeyinde `FramePool` arayüzü (Faz 6 için önerildi):** DPB referans karelerinin ve çıktı karelerinin önceden ayrılmış bellek bloklarını yeniden kullanabilmesi için decoder'lara geçirilebilen opsiyonel bir `FramePool` / `BufferAllocator` arayüzü eklenecektir.

## Sonuçlar
- Faz 0'da harici havuz bağımlılığı veya kilit çekişmesi dayatılmaz.
- CPU `Yuv420p -> Rgba8` yolundan doğrudan düzlemsel GPU doku yüklemesine pürüzsüz geçiş sağlanır.
