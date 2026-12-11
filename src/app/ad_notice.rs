//! Aviso de pausa publicitaria en el reproductor: en el OSD de mpv sobre el fotograma congelado
//! (la ventana del vídeo es nativa y `egui` no pinta encima) y en `egui` cuando no hay vídeo
//! (pre-roll, sólo audio).

use std::time::{Duration, Instant};

use eframe::egui;

use super::App;
use super::tile::{Tile, TileStatus};
use crate::ad_break::{self, AdWatch, Countdown};

/// Identificador del overlay de Purpura en el OSD de mpv.
const OSD_ID: u32 = 1;
/// Alto del lienzo ASS; el ancho sigue la proporción del vídeo.
const OSD_RES_Y: f32 = 720.0;
/// Tamaño de letra: proporcional al alto del recuadro, entre estos píxeles.
const FONT_PER_HEIGHT: f32 = 0.065;
const FONT_MIN_PX: f32 = 12.0;
const FONT_MAX_PX: f32 = 48.0;
/// Ancho medio de un carácter de Segoe UI respecto al tamaño de letra.
const GLYPH_W: f32 = 0.35;
/// Margen horizontal de la caja (los dos lados), en tamaños de letra.
const BOX_PAD: f32 = 1.6;
/// Parte del ancho del vídeo que puede ocupar la caja.
const BOX_MAX_W: f32 = 0.96;

/// Lo que cada recuadro sabe de sus anuncios.
#[derive(Default)]
pub(super) struct TileAd {
    /// El del Streamlink que le sirve el directo (sólo cuenta mientras el recuadro lo tiene).
    pub(super) watch: AdWatch,
    /// Último OSD mandado y a qué mpv (generación).
    sent: Option<(u64, OsdNotice)>,
}

/// Overlay ASS listo para mandar a mpv.
#[derive(Debug, Clone, PartialEq)]
struct OsdNotice {
    ass: String,
    res_x: u32,
    res_y: u32,
}

/// El aviso que toca según el estado del recuadro. A mitad de directo sólo con el vídeo
/// congelado (`stalled`): mientras suena lo que quedaba en el búfer no se tapa.
fn tile_notice(status: &TileStatus, stalled: bool, countdown: Option<Countdown>) -> Option<String> {
    let countdown = countdown?;
    match status {
        TileStatus::Starting => Some(ad_break::notice_text(countdown, true)),
        TileStatus::Playing if stalled => Some(ad_break::notice_text(countdown, false)),
        _ => None,
    }
}

/// Caja oscura semitransparente con el texto en blanco, centrada en un vídeo de `w`×`h` píxeles.
/// En recuadros estrechos va en dos líneas y, si aún no cabe, con la letra más pequeña.
fn osd_notice(text: &str, w: i32, h: i32) -> OsdNotice {
    let (w, h) = (w.max(1) as f32, h.max(1) as f32);
    // Unidades del lienzo ASS por píxel.
    let units = OSD_RES_Y / h;
    let res_x = (w * units).round();
    let max_w = res_x * BOX_MAX_W;
    let box_width = |chars: usize, font: f32| font * (chars as f32 * GLYPH_W + BOX_PAD);

    let wanted = (h * FONT_PER_HEIGHT).clamp(FONT_MIN_PX, FONT_MAX_PX) * units;
    let lines = match text.split_once(" · ") {
        Some((first, second)) if box_width(text.chars().count(), wanted) > max_w => {
            vec![first, second]
        }
        _ => vec![text],
    };
    let longest = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
    let rows = lines.len() as f32 + 1.0;
    let font = wanted
        .min(max_w / box_width(longest, 1.0))
        .min(OSD_RES_Y / rows);
    let (box_w, box_h) = (box_width(longest, font), font * rows);

    let (cx, cy) = (res_x / 2.0, OSD_RES_Y / 2.0);
    let (left, top) = (cx - box_w / 2.0, cy - box_h / 2.0);
    let background = format!(
        "{{\\an7\\pos({left:.0},{top:.0})\\bord0\\shad0\\1c&H000000&\\1a&H50&\\p1}}\
         m 0 0 l {box_w:.0} 0 {box_w:.0} {box_h:.0} 0 {box_h:.0}{{\\p0}}"
    );
    let label = format!(
        "{{\\an5\\pos({cx:.0},{cy:.0})\\fnSegoe UI\\fs{font:.0}\\bord0\\shad0\\1c&HFFFFFF&}}{}",
        lines.join("\\N")
    );
    OsdNotice {
        ass: format!("{background}\n{label}"),
        res_x: res_x as u32,
        res_y: OSD_RES_Y as u32,
    }
}

/// Texto centrado y partido en líneas, para los huecos pequeños (flotante y mini reproductor).
pub(super) fn paint_centered(
    painter: &egui::Painter,
    rect: egui::Rect,
    text: &str,
    size: f32,
    color: egui::Color32,
) {
    let font = egui::FontId::proportional(size);
    let wrap = (rect.width() - 16.0).max(1.0);
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, color, wrap);
    job.halign = egui::Align::Center;
    let galley = painter.layout_job(job);
    let top = rect.center().y - galley.size().y / 2.0;
    painter.galley(egui::pos2(rect.center().x, top), galley, color);
}

impl Tile {
    fn ad_countdown(&self, now: Instant) -> Option<Countdown> {
        // Sin su Streamlink el estado guardado ya no vale (otro canal, VOD, aparcado…).
        self.server.as_ref()?;
        self.ad.watch.lock().ok()?.countdown(now)
    }

    /// El aviso de pausa publicitaria que le toca ahora, si le toca alguno.
    pub(super) fn ad_notice(&self) -> Option<String> {
        let countdown = self.ad_countdown(Instant::now());
        tile_notice(&self.status, self.props().buffering, countdown)
    }
}

impl App {
    /// Pone al día el aviso sobre el vídeo de cada recuadro. Sólo manda algo a mpv cuando cambia
    /// (una vez por segundo durante la pausa) y nada con la ventana minimizada.
    pub(super) fn ad_notice_tick(&mut self) {
        let ctx = self.bridge.ctx.clone();
        if self.hidden || ctx.input(|i| i.viewport().minimized == Some(true)) {
            return;
        }
        let now = Instant::now();
        let mut next_change: Option<Duration> = None;
        for t in &mut self.tiles {
            let props = t.props();
            if let Ok(mut ads) = t.ad.watch.lock() {
                ads.observe_video(props.buffering, props.time_pos);
            }
            let countdown = t.ad_countdown(now);
            if let Some(Countdown::In { next, .. }) = countdown {
                next_change = Some(next_change.map_or(next, |n| n.min(next)));
            }
            let want = tile_notice(&t.status, props.buffering, countdown)
                .filter(|_| Self::shows_video(t))
                .zip(t.last_rect)
                .map(|(text, r)| (t.mpv_gen, osd_notice(&text, r.w, r.h)));
            if want != t.ad.sent
                && let Some(mpv) = &t.mpv
            {
                let overlay = want
                    .as_ref()
                    .map(|(_, o)| (o.ass.as_str(), o.res_x, o.res_y));
                mpv.osd_overlay(OSD_ID, overlay);
                t.ad.sent = want;
            }
        }
        if let Some(next) = next_change {
            ctx.request_repaint_after(next);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ad_break::AdLine;
    use crate::app::tile::tests::new_for_test as test_live_tile;

    const IN_12: Option<Countdown> = Some(Countdown::In {
        secs: 12,
        next: Duration::from_secs(1),
    });

    /// Valor de la etiqueta ASS `\tag` en `ass`.
    fn tag(ass: &str, tag: &str) -> f32 {
        let (_, rest) = ass.split_once(tag).expect("etiqueta presente");
        let end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        rest[..end].parse().expect("número")
    }

    /// Ancho y alto de la caja dibujada.
    fn box_size(ass: &str) -> (f32, f32) {
        let (_, path) = ass.split_once("m 0 0 l ").expect("caja dibujada");
        let mut numbers = path
            .split_whitespace()
            .map(|n| n.split('{').next().unwrap_or(n));
        let mut next = || numbers.next().unwrap().parse::<f32>().unwrap();
        let (w, _, _, h) = (next(), next(), next(), next());
        (w, h)
    }

    #[test]
    fn shows_the_notice_before_the_video_and_over_the_frozen_frame_only() {
        let starting = TileStatus::Starting;
        let playing = TileStatus::Playing;
        assert_eq!(
            tile_notice(&starting, false, Some(Countdown::Unknown)).as_deref(),
            Some("Pausa publicitaria de Twitch antes del directo…")
        );
        assert_eq!(
            tile_notice(&playing, true, IN_12).as_deref(),
            Some("Pausa publicitaria de Twitch · vuelve en ~12 s")
        );
        assert_eq!(
            tile_notice(&playing, false, IN_12),
            None,
            "aún suena el búfer"
        );
        assert_eq!(tile_notice(&playing, true, None), None, "sin pausa");
        for status in [TileStatus::Offline, TileStatus::Ended, TileStatus::Idle] {
            assert_eq!(tile_notice(&status, true, IN_12), None, "{status:?}");
        }
    }

    #[test]
    fn the_notice_lasts_while_the_tile_has_its_streamlink() {
        let mut tile = test_live_tile(1, "ibai");
        tile.status = TileStatus::Starting;
        tile.ad
            .watch
            .lock()
            .unwrap()
            .apply(AdLine::Preroll, Instant::now());
        // Mosaico ligero, VOD o directo recién cerrado: aunque el estado diga pausa.
        assert_eq!(tile.ad_notice(), None);

        // Un proceso cualquiera hace de Streamlink.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _guard = rt.enter();
        tile.server = Some(
            tokio::process::Command::new("cmd")
                .args(["/C", "exit"])
                .kill_on_drop(true)
                .spawn()
                .expect("lanzar proceso hijo"),
        );
        assert_eq!(
            tile.ad_notice().as_deref(),
            Some("Pausa publicitaria de Twitch antes del directo…")
        );
    }

    #[test]
    fn the_osd_box_is_centred_and_grows_with_the_video() {
        let text = "Pausa publicitaria de Twitch · vuelve en ~12 s";
        let small = osd_notice(text, 640, 360);
        assert_eq!((small.res_x, small.res_y), (1280, 720));
        assert!(small.ass.contains("\\an5\\pos(640,360)"), "{}", small.ass);
        assert!(small.ass.contains("\\fnSegoe UI"), "{}", small.ass);
        assert!(small.ass.ends_with(text), "{}", small.ass);
        // En píxeles, la letra crece con el recuadro.
        let big = osd_notice(text, 1280, 720);
        let px = |o: &OsdNotice, h: f32| tag(&o.ass, "\\fs") * h / OSD_RES_Y;
        assert!(px(&big, 720.0) > px(&small, 360.0) * 1.5);
    }

    #[test]
    fn the_osd_text_fits_in_narrow_and_tiny_tiles() {
        let text = "Pausa publicitaria de Twitch · vuelve enseguida";
        for (w, h) in [
            (200, 112),
            (320, 180),
            (300, 600),
            (3840, 2160),
            (2000, 200),
        ] {
            let o = osd_notice(text, w, h);
            let (box_w, box_h) = box_size(&o.ass);
            assert!(box_w <= o.res_x as f32, "{w}×{h}: caja de {box_w}");
            assert!(box_h <= o.res_y as f32, "{w}×{h}: caja de alto {box_h}");
        }
        let narrow = osd_notice(text, 300, 600);
        assert!(
            narrow.ass.contains("Twitch\\Nvuelve"),
            "en un recuadro estrecho va en dos líneas: {}",
            narrow.ass
        );
    }
}
