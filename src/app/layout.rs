//! Distribución adaptable: qué cabe en la ventana según su tamaño (en puntos lógicos).
//! Son funciones puras para poder probarlas sin dibujar nada.

/// Ancho mínimo que se reserva al vídeo cuando el chat va al lado.
pub const MIN_VIDEO_W: f32 = 420.0;
/// Barra lateral reducida a avatares.
pub const RAIL_W: f32 = 64.0;
pub const MIN_CHAT_W: f32 = 240.0;
pub const MAX_CHAT_W: f32 = 680.0;
/// Por debajo de este ancho de ventana la barra lateral pasa a ser sólo avatares.
pub const RAIL_BELOW: f32 = 1100.0;
/// Alto mínimo del chat cuando va debajo del vídeo.
pub const MIN_BOTTOM_CHAT_H: f32 = 240.0;
/// Alto mínimo de vídeo para que merezca la pena poner el chat debajo.
const MIN_VIDEO_H: f32 = 180.0;
/// El chat sólo baja si así el vídeo gana al menos un 10 % de ancho (al lado se lee mejor).
const BOTTOM_GAIN: f32 = 1.1;
/// Barra superior de la app.
const TOP_BAR_H: f32 = 50.0;
const VIDEO_ASPECT: f32 = 16.0 / 9.0;

/// Dónde va el chat en la página del reproductor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ChatPlace {
    /// A la derecha, con este ancho máximo.
    Side {
        max_width: f32,
    },
    /// Debajo del vídeo, con esta altura.
    Bottom {
        height: f32,
    },
    Hidden,
}

/// Preferencias del usuario que influyen en la distribución.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Prefs {
    pub sidebar_width: f32,
    pub sidebar_collapsed: bool,
    pub chat_wanted: bool,
    /// Ancho elegido para el chat cuando va al lado.
    pub chat_width: f32,
    /// Modo cine activo (sólo en la página del reproductor).
    pub theater: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    /// Se dibujan la barra superior y la lateral (no en modo cine).
    pub chrome: bool,
    /// Barra lateral reducida a avatares.
    pub rail: bool,
    /// La ventana es demasiado estrecha para la barra lateral completa.
    pub rail_forced: bool,
    pub chat: ChatPlace,
    /// Mostrar el nombre «Purpura» junto al logotipo.
    pub wordmark: bool,
    /// Mostrar el nombre de usuario junto a su avatar.
    pub username: bool,
}

impl Layout {
    pub fn compute(width: f32, height: f32, prefs: Prefs) -> Self {
        let rail_forced = width < RAIL_BELOW;
        let rail = rail_forced || prefs.sidebar_collapsed;
        let side = if prefs.theater {
            0.0
        } else if rail {
            RAIL_W
        } else {
            prefs.sidebar_width
        };
        let chat = if prefs.chat_wanted {
            place_chat(
                width - side,
                video_room_h(height, prefs.theater),
                prefs.chat_width,
            )
        } else {
            ChatPlace::Hidden
        };
        Self {
            chrome: !prefs.theater,
            rail,
            rail_forced,
            chat,
            wordmark: width >= 760.0,
            username: width >= 960.0,
        }
    }
}

/// Alto disponible para vídeo y chat: la ventana menos la barra superior, los controles y la
/// franja de información (en modo cine sólo quedan los controles).
fn video_room_h(height: f32, theater: bool) -> f32 {
    let chrome = if theater {
        CONTROLS_H
    } else {
        TOP_BAR_H + CONTROLS_H + INFO_H
    };
    height - chrome
}

/// Ancho del vídeo (16:9) con el chat al lado.
fn side_video_width(area_w: f32, room_h: f32, chat_w: f32) -> f32 {
    (area_w - chat_w).min(room_h * VIDEO_ASPECT)
}

/// Con el chat debajo: el vídeo ocupa todo el ancho si puede y el chat se queda el resto del
/// alto (al menos `MIN_BOTTOM_CHAT_H`). Devuelve (ancho del vídeo, alto del chat), o `None` si
/// el vídeo quedaría demasiado bajo.
fn bottom_split(area_w: f32, room_h: f32) -> Option<(f32, f32)> {
    let chat_h = (room_h - area_w / VIDEO_ASPECT).max(MIN_BOTTOM_CHAT_H);
    let video_h = room_h - chat_h;
    (video_h >= MIN_VIDEO_H).then(|| (area_w.min(video_h * VIDEO_ASPECT), chat_h))
}

/// Al lado mientras el vídeo conserve su tamaño; debajo cuando así el vídeo queda claramente
/// más grande (ventana estrecha); oculto si no cabe de ninguna forma.
fn place_chat(area_w: f32, room_h: f32, chat_width: f32) -> ChatPlace {
    let room = area_w - MIN_VIDEO_W;
    let side = (room >= MIN_CHAT_W).then(|| {
        let max_width = room.min(MAX_CHAT_W);
        let chat_w = chat_width.clamp(MIN_CHAT_W, max_width);
        (side_video_width(area_w, room_h, chat_w), max_width)
    });
    match (side, bottom_split(area_w, room_h)) {
        (Some((side_w, _)), Some((bottom_w, height))) if bottom_w > side_w * BOTTOM_GAIN => {
            ChatPlace::Bottom { height }
        }
        (Some((_, max_width)), _) => ChatPlace::Side { max_width },
        (None, Some((_, height))) => ChatPlace::Bottom { height },
        (None, None) => ChatPlace::Hidden,
    }
}

/// Qué controles del reproductor caben en la barra (ancho de la barra en puntos).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ControlSet {
    pub skip: bool,
    pub volume_slider: bool,
    pub quality_label: bool,
    pub pip: bool,
    pub clip: bool,
}

/// Ancho de la barra de volumen.
pub const VOLUME_W: f32 = 80.0;

impl ControlSet {
    pub fn for_width(width: f32) -> Self {
        Self {
            // ±10 s también van con las flechas: son lo primero que sobra.
            skip: width >= 760.0,
            volume_slider: width >= 540.0,
            quality_label: width >= 600.0,
            pip: width >= 420.0,
            clip: width >= 470.0,
        }
    }
}

/// Alto de la franja de información bajo el vídeo y de la barra de controles.
pub const INFO_H: f32 = 66.0;
/// Barra de controles: línea de tiempo (arriba) y fila de botones.
pub const CONTROLS_H: f32 = 50.0;
/// Hueco mínimo bajo el vídeo que merece la pena recolocar (por debajo, se deja como franja).
const MIN_SPARE_H: f32 = 24.0;

/// Alto que sobra bajo un vídeo de proporción `aspect` (ancho/alto) en una zona de
/// `width`×`room`: en vez de franjas negras, la información se pone justo debajo del vídeo
/// y ese hueco queda al final (o lo ocupa «Acerca de»).
pub fn spare_below_video(width: f32, room: f32, aspect: f32) -> f32 {
    if !(aspect.is_finite() && aspect > 0.1) || width <= 0.0 {
        return 0.0;
    }
    let spare = room - width / aspect;
    if spare >= MIN_SPARE_H { spare } else { 0.0 }
}
/// Límites de la sección «Acerca de» y vídeo mínimo que debe quedar encima.
const ABOUT_MIN_H: f32 = 150.0;
const ABOUT_MAX_H: f32 = 300.0;
const MIN_VIDEO_H_WITH_ABOUT: f32 = 220.0;

/// Alto de la sección «Acerca de» bajo el vídeo en una zona de reproducción de `watch_h`;
/// `None` si no cabe dejando un vídeo usable.
pub fn about_height(watch_h: f32) -> Option<f32> {
    let room = watch_h - INFO_H - CONTROLS_H - MIN_VIDEO_H_WITH_ABOUT;
    let h = (watch_h * 0.36).clamp(ABOUT_MIN_H, ABOUT_MAX_H).min(room);
    (h >= ABOUT_MIN_H).then_some(h.round())
}

/// Qué datos y botones caben en la franja de información bajo el vídeo.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InfoSet {
    /// Botones «Acerca de», «Mosaico» y «Abrir en Twitch» sólo con icono.
    pub icon_buttons: bool,
    pub resolution: bool,
    pub uptime: bool,
    pub game: bool,
}

impl InfoSet {
    pub fn for_width(width: f32) -> Self {
        Self {
            icon_buttons: width < 560.0,
            resolution: width >= 820.0,
            uptime: width >= 600.0,
            game: width >= 480.0,
        }
    }

    /// Ancho reservado a la derecha para los botones.
    pub fn buttons_width(&self) -> f32 {
        if self.icon_buttons { 124.0 } else { 300.0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prefs() -> Prefs {
        Prefs {
            sidebar_width: 240.0,
            sidebar_collapsed: false,
            chat_wanted: true,
            chat_width: 340.0,
            theater: false,
        }
    }

    #[test]
    fn wide_window_keeps_full_sidebar_and_side_chat() {
        let l = Layout::compute(1920.0, 1040.0, prefs());
        assert!(!l.rail && !l.rail_forced && l.chrome);
        assert_eq!(l.chat, ChatPlace::Side { max_width: 680.0 });
        assert!(l.wordmark && l.username);
    }

    #[test]
    fn user_can_collapse_sidebar_on_wide_window() {
        let l = Layout::compute(
            1920.0,
            1040.0,
            Prefs {
                sidebar_collapsed: true,
                ..prefs()
            },
        );
        assert!(l.rail && !l.rail_forced);
    }

    #[test]
    fn laptop_window_forces_rail_and_narrower_side_chat() {
        let l = Layout::compute(1024.0, 680.0, prefs());
        assert!(l.rail && l.rail_forced);
        // 1024 − 64 − 420 = 540 de sitio para el chat.
        assert_eq!(l.chat, ChatPlace::Side { max_width: 540.0 });
    }

    #[test]
    fn theater_hides_chrome_and_gives_its_room_to_the_chat() {
        let normal = Layout::compute(1280.0, 720.0, prefs());
        let theater = Layout::compute(
            1280.0,
            720.0,
            Prefs {
                theater: true,
                ..prefs()
            },
        );
        assert!(normal.chrome && !theater.chrome);
        // 1280 − 240 − 420 = 620 con la barra lateral; sin ella, el máximo (680).
        assert_eq!(normal.chat, ChatPlace::Side { max_width: 620.0 });
        assert_eq!(theater.chat, ChatPlace::Side { max_width: 680.0 });
    }

    #[test]
    fn narrow_tall_window_moves_chat_below_video() {
        let l = Layout::compute(700.0, 900.0, prefs());
        // Vídeo a todo el ancho (636 × 358) y el resto para el chat.
        let ChatPlace::Bottom { height } = l.chat else {
            panic!("{:?}", l.chat)
        };
        assert!(
            (height - (900.0 - 166.0 - 636.0 * 9.0 / 16.0)).abs() < 0.5,
            "{height}"
        );
        assert!(!l.wordmark && !l.username);
    }

    #[test]
    fn shrinking_the_window_moves_chat_below_when_the_video_gains() {
        // Ventana mediana: al lado el vídeo quedaría en 496 px de ancho; debajo, en ~771.
        let l = Layout::compute(900.0, 800.0, prefs());
        let ChatPlace::Bottom { height } = l.chat else {
            panic!("{:?}", l.chat)
        };
        assert!(height >= MIN_BOTTOM_CHAT_H);
        // La de un portátil sigue con el chat al lado.
        assert!(matches!(
            Layout::compute(1296.0, 800.0, prefs()).chat,
            ChatPlace::Side { .. }
        ));
    }

    #[test]
    fn video_width_beside_and_below_chat() {
        // Al lado: 1232 − 340 = 892 de ancho, y la altura (633) no limita.
        assert!((side_video_width(1232.0, 633.0, 340.0) - 892.0).abs() < 0.5);
        // Debajo: el chat se queda con su mínimo y el vídeo con el resto del alto.
        let (w, chat_h) = bottom_split(1232.0, 633.0).unwrap();
        assert!((chat_h - MIN_BOTTOM_CHAT_H).abs() < 0.5);
        assert!((w - (633.0 - MIN_BOTTOM_CHAT_H) * 16.0 / 9.0).abs() < 0.5);
        // Sin alto para un vídeo usable, no hay chat debajo.
        assert!(bottom_split(600.0, 300.0).is_none());
    }

    #[test]
    fn tiny_window_hides_chat_and_user_can_hide_it() {
        assert_eq!(
            Layout::compute(660.0, 440.0, prefs()).chat,
            ChatPlace::Hidden
        );
        let hidden = Prefs {
            chat_wanted: false,
            ..prefs()
        };
        assert_eq!(
            Layout::compute(1920.0, 1040.0, hidden).chat,
            ChatPlace::Hidden
        );
    }

    #[test]
    fn controls_drop_secondary_buttons_when_narrow() {
        let wide = ControlSet::for_width(900.0);
        assert!(wide.skip && wide.volume_slider && wide.quality_label && wide.pip && wide.clip);
        let narrow = ControlSet::for_width(400.0);
        assert!(!narrow.skip && !narrow.volume_slider && !narrow.pip && !narrow.clip);
    }

    #[test]
    fn spare_space_moves_below_a_width_limited_video() {
        // 900 px de ancho a 16:9 son 506 px de vídeo: sobran 194 de los 700.
        let spare = spare_below_video(900.0, 700.0, 16.0 / 9.0);
        assert!((spare - 193.75).abs() < 0.01, "{spare}");
        // Vídeo limitado por el alto (franjas a los lados) o hueco pequeño: nada que mover.
        assert_eq!(spare_below_video(1600.0, 700.0, 16.0 / 9.0), 0.0);
        assert_eq!(spare_below_video(900.0, 520.0, 16.0 / 9.0), 0.0);
        assert_eq!(spare_below_video(900.0, 700.0, 0.0), 0.0);
        assert_eq!(spare_below_video(900.0, 700.0, f32::NAN), 0.0);
    }

    #[test]
    fn info_strip_hides_details_before_title() {
        let narrow = InfoSet::for_width(420.0);
        assert!(narrow.icon_buttons && !narrow.resolution && !narrow.uptime && !narrow.game);
        let wide = InfoSet::for_width(1000.0);
        assert!(!wide.icon_buttons && wide.resolution && wide.uptime && wide.game);
        assert!(narrow.buttons_width() < wide.buttons_width());
    }

    #[test]
    fn about_section_leaves_a_usable_video_or_is_skipped() {
        // Ventana grande: alto máximo y el vídeo conserva más de la mitad.
        let big = about_height(990.0).unwrap();
        assert_eq!(big, ABOUT_MAX_H);
        assert!(990.0 - INFO_H - CONTROLS_H - big > 500.0);
        // Portátil: proporcional.
        let laptop = about_height(710.0).unwrap();
        assert!(laptop > ABOUT_MIN_H && laptop < ABOUT_MAX_H, "{laptop}");
        // Ventana baja: no cabe.
        assert_eq!(about_height(450.0), None);
        for h in [480.0_f32, 600.0, 800.0, 1400.0] {
            if let Some(a) = about_height(h) {
                assert!(h - INFO_H - CONTROLS_H - a >= MIN_VIDEO_H_WITH_ABOUT, "{h}");
            }
        }
    }
}
