//! Icono de Purpura generado en código (un rombo violeta con borde claro): ventana, bandeja
//! del sistema, notificaciones y el propio .exe (`build.rs`) usan el mismo dibujo.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use anyhow::Context;

/// Lado del icono en píxeles.
pub const SIZE: u32 = 64;

/// Píxeles RGBA del icono (`SIZE`×`SIZE`).
pub fn rgba() -> Vec<u8> {
    crate::icon_art::render(SIZE)
}

/// Devuelve el icono de ventana cacheado en memoria para evitar copiar píxeles en cada fotograma.
pub fn egui_icon() -> Arc<eframe::egui::IconData> {
    static ICON: OnceLock<Arc<eframe::egui::IconData>> = OnceLock::new();
    Arc::clone(ICON.get_or_init(|| {
        Arc::new(eframe::egui::IconData {
            rgba: rgba(),
            width: SIZE,
            height: SIZE,
        })
    }))
}

/// Guarda el icono como PNG (las notificaciones de Windows lo leen de un archivo).
pub fn write_png(path: &Path) -> anyhow::Result<()> {
    let img =
        image::RgbaImage::from_raw(SIZE, SIZE, rgba()).context("tamaño de icono incoherente")?;
    img.save_with_format(path, image::ImageFormat::Png)
        .with_context(|| format!("guardar {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_has_transparent_corners_and_violet_center() {
        let px = rgba();
        assert_eq!(px.len(), (SIZE * SIZE * 4) as usize);
        assert_eq!(&px[0..4], &[0, 0, 0, 0]);
        let center = ((SIZE / 2 * SIZE + SIZE / 2) * 4) as usize;
        assert_eq!(&px[center..center + 4], &[139, 92, 246, 255]);
    }

    #[test]
    fn icon_scales_with_soft_edges() {
        for size in [16, 32, 256] {
            let px = crate::icon_art::render(size);
            assert_eq!(px.len(), (size * size * 4) as usize);
            // Algún píxel del contorno queda a medias: bordes suavizados.
            assert!(px.chunks(4).any(|p| p[3] > 0 && p[3] < 255), "{size}");
        }
    }

    #[test]
    fn png_round_trips() {
        let dir = std::env::temp_dir().join(format!("purpura-icon-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("icono.png");
        write_png(&path).unwrap();
        let back = image::open(&path).unwrap().to_rgba8();
        assert_eq!(back.dimensions(), (SIZE, SIZE));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn egui_icon_is_cached_without_cloning_pixels() {
        let first = egui_icon();
        let second = egui_icon();
        assert!(
            std::sync::Arc::ptr_eq(&first, &second),
            "egui_icon debe devolver el mismo Arc cacheado"
        );
        assert_eq!(first.width, SIZE);
        assert_eq!(first.height, SIZE);
    }
}
