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

/// Controles de la barra que, si no caben, pasan al menú «⋯». Van en el orden en que se
/// quedan en la barra: los primeros son los últimos en salir (±10 s también van con las
/// flechas y son lo primero que sobra). ▶/⏸, silencio, estado, ⚙ y pantalla completa no
/// están aquí: no salen nunca de la barra.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Theater,
    Chat,
    Listen,
    Speed,
    Pip,
    Clip,
    Volume,
    Skip,
}

impl Control {
    /// Todos, por prioridad.
    pub const ALL: [Control; 8] = [
        Control::Theater,
        Control::Chat,
        Control::Listen,
        Control::Speed,
        Control::Pip,
        Control::Clip,
        Control::Volume,
        Control::Skip,
    ];

    /// Sitio aproximado que ocupa en la barra, con su separación.
    fn width(self) -> f32 {
        match self {
            Control::Volume => VOLUME_W + 10.0,
            Control::Skip => 2.0 * BUTTON_W,
            Control::Speed => SPEED_W,
            _ => BUTTON_W,
        }
    }

    fn bit(self) -> u16 {
        1 << self as u16
    }
}

/// Conjunto de controles (sin reservar memoria: se calcula en cada fotograma).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Controls(u16);

impl Controls {
    pub fn with(self, c: Control, on: bool) -> Self {
        if on { Self(self.0 | c.bit()) } else { self }
    }

    pub fn has(self, c: Control) -> bool {
        self.0 & c.bit() != 0
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Los controles del conjunto, por prioridad.
    pub fn iter(self) -> impl Iterator<Item = Control> {
        Control::ALL.into_iter().filter(move |c| self.has(*c))
    }
}

/// Reparto de los controles entre la barra y el menú «⋯» para un ancho de barra.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ControlSet {
    pub bar: Controls,
    pub overflow: Controls,
    /// Hay sitio para el nombre de la calidad junto a ⚙.
    pub quality_label: bool,
}

/// Ancho de la barra de volumen.
pub const VOLUME_W: f32 = 80.0;
/// Botón de icono de la barra con su separación.
const BUTTON_W: f32 = 42.0;
/// Botón de velocidad («1,25×»).
const SPEED_W: f32 = 60.0;
/// Lo que nunca sale de la barra con algo en marcha: ▶/⏸, silencio, estado o tiempo
/// («● EN DIRECTO», «01:02:03 / 02:00:00»), el indicador de carga, el separador y
/// pantalla completa. El ⚙, si la barra lo lleva, va aparte (`QUALITY_BUTTON_W`).
const ACTIVE_FIXED_W: f32 = 2.0 * BUTTON_W + 124.0 + 24.0 + 13.0 + BUTTON_W;
/// El ⚙ de calidad, que en el mosaico va en la cabecera de cada recuadro y no en la barra.
const QUALITY_BUTTON_W: f32 = BUTTON_W;
/// Lo que añade el nombre de la calidad («⚙ 1080p60» frente a «⚙»).
const QUALITY_LABEL_W: f32 = 60.0;

impl ControlSet {
    /// Reparte `present` para una barra de `width` puntos: por prioridad, mientras quepan;
    /// en cuanto uno no cabe, ese y los siguientes van a «⋯» (que sólo aparece entonces).
    /// `active`: hay algo en marcha (si no, en la barra sólo está pantalla completa).
    /// `quality_button`: la barra lleva el ⚙ (un solo directo o «ver solo este»); en el
    /// mosaico no lo lleva y su ancho queda para los demás controles.
    pub fn for_width(width: f32, present: Controls, active: bool, quality_button: bool) -> Self {
        let fixed = match (active, quality_button) {
            (false, _) => BUTTON_W,
            (true, true) => ACTIVE_FIXED_W + QUALITY_BUTTON_W,
            (true, false) => ACTIVE_FIXED_W,
        };
        let room = width - fixed;
        let wanted: f32 = present.iter().map(Control::width).sum();
        if wanted <= room {
            return Self {
                bar: present,
                overflow: Controls::default(),
                quality_label: active && quality_button && room - wanted >= QUALITY_LABEL_W,
            };
        }
        let mut left = room - BUTTON_W;
        let (mut bar, mut overflow) = (Controls::default(), Controls::default());
        for c in present.iter() {
            if overflow.is_empty() && c.width() <= left {
                left -= c.width();
                bar = bar.with(c, true);
            } else {
                overflow = overflow.with(c, true);
            }
        }
        Self {
            bar,
            overflow,
            quality_label: false,
        }
    }

    /// Hay que mostrar «⋯»: algún control no cabe.
    pub fn more(&self) -> bool {
        !self.overflow.is_empty()
    }
}

/// Alto de la franja de información bajo el vídeo: 8 de margen arriba y abajo y 80 dentro,
/// donde caben las tres filas de la izquierda (nombre y categoría de 28, título y 2 de
/// separación entre filas: 78) y las dos de botones de la derecha (28 + 6 + 28).
pub const INFO_H: f32 = 96.0;
/// Barra de controles: línea de tiempo (arriba) y fila de botones.
pub const CONTROLS_H: f32 = 50.0;
/// Hueco bajo el vídeo por debajo del cual no se recoloca nada (redondeos de la proporción).
const MIN_SPARE_H: f32 = 2.0;

/// Alto que sobra bajo un vídeo de proporción `aspect` (ancho/alto) en una zona de
/// `width`×`room`: en vez de franjas negras, la información se pone justo debajo del vídeo
/// y ese hueco lo ocupa «Acerca de».
pub fn spare_below_video(width: f32, room: f32, aspect: f32) -> f32 {
    if !(aspect.is_finite() && aspect > 0.1) || width <= 0.0 {
        return 0.0;
    }
    let spare = room - width / aspect;
    if spare >= MIN_SPARE_H { spare } else { 0.0 }
}

/// Altos, de arriba abajo, de la página del reproductor: vídeo, barra fija de controles,
/// franja de información y «Acerca de». Suman siempre el alto de la zona: bajo la franja
/// nunca queda un hueco vacío.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WatchSplit {
    pub video: f32,
    pub controls: f32,
    pub info: f32,
    pub about: f32,
}

/// Qué va bajo el vídeo en la página del reproductor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WatchParts {
    /// Modo cine: sin franja de información ni «Acerca de».
    pub theater: bool,
    /// Barra de controles de egui bajo el vídeo (sin la capa sobre el vídeo).
    pub fixed_controls: bool,
    /// Alto de «Acerca de» si está abierto y cabe ([`about_height_for`]).
    pub about: Option<f32>,
    /// Proporción (ancho/alto) del vídeo cuando hay uno solo; `None` en el mosaico.
    pub aspect: Option<f32>,
}

impl WatchSplit {
    /// Reparte el alto `height` de una zona de ancho `width`. Si el vídeo es más estrecho
    /// que la zona, lo que sobra debajo lo aprovecha «Acerca de» si está abierto; si no, se
    /// queda en la zona del vídeo.
    pub fn compute(width: f32, height: f32, parts: WatchParts) -> Self {
        let info = if parts.theater { 0.0 } else { INFO_H };
        let controls = if parts.fixed_controls {
            CONTROLS_H
        } else {
            0.0
        };
        let about = parts.about.filter(|_| !parts.theater).unwrap_or(0.0);
        let room = height - info - controls - about;
        let spare = match parts.aspect {
            Some(aspect) if about > 0.0 => spare_below_video(width, room, aspect),
            _ => 0.0,
        };
        Self {
            video: room - spare,
            controls,
            info,
            about: about + spare,
        }
    }
}
/// Límites de la sección «Acerca de» y vídeo mínimo que debe quedar encima.
const ABOUT_MIN_H: f32 = 150.0;
const ABOUT_MAX_H: f32 = 300.0;
const MIN_VIDEO_H_WITH_ABOUT: f32 = 220.0;

/// Alto de la sección «Acerca de» bajo el vídeo en una zona de reproducción de `watch_h`;
/// `None` si no cabe dejando un vídeo usable.
#[cfg(test)]
pub fn about_height(watch_h: f32) -> Option<f32> {
    about_height_for(watch_h, true)
}

/// Variante de [`about_height`] que permite descontar o no la barra fija de controles según
/// si se muestran los controles superpuestos sobre el vídeo.
pub fn about_height_for(watch_h: f32, fixed_controls: bool) -> Option<f32> {
    let controls = if fixed_controls { CONTROLS_H } else { 0.0 };
    let room = watch_h - INFO_H - controls - MIN_VIDEO_H_WITH_ABOUT;
    let h = (watch_h * 0.36).clamp(ABOUT_MIN_H, ABOUT_MAX_H).min(room);
    (h >= ABOUT_MIN_H).then_some(h.round())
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
        let chrome = TOP_BAR_H + CONTROLS_H + INFO_H;
        assert!(
            (height - (900.0 - chrome - 636.0 * 9.0 / 16.0)).abs() < 0.5,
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

    fn every_control() -> Controls {
        Control::ALL
            .into_iter()
            .fold(Controls::default(), |set, c| set.with(c, true))
    }

    #[test]
    fn every_control_is_in_the_bar_or_in_more_exactly_once() {
        let speed_less = every_control().with(Control::Speed, false);
        let presents = [
            every_control(),
            speed_less,
            Controls::default().with(Control::Theater, true),
        ];
        for present in presents {
            for active in [true, false] {
                for w in (280..=1800).step_by(20) {
                    let set = ControlSet::for_width(w as f32, present, active, true);
                    for c in Control::ALL {
                        let places = [set.bar.has(c), set.overflow.has(c)];
                        let count = places.iter().filter(|p| **p).count();
                        let expected = usize::from(present.has(c));
                        assert_eq!(count, expected, "{c:?} a {w} (activo {active})");
                    }
                    assert_eq!(set.more(), !set.overflow.is_empty());
                }
            }
        }
    }

    #[test]
    fn controls_leave_the_bar_in_priority_order_and_more_shows_only_when_needed() {
        let wide = ControlSet::for_width(1600.0, every_control(), true, true);
        assert_eq!(wide.bar, every_control());
        assert!(!wide.more() && wide.quality_label);
        let narrow = ControlSet::for_width(420.0, every_control(), true, true);
        assert!(narrow.more() && !narrow.quality_label);
        // ±10 s es lo primero que sale y el modo cine lo último.
        assert!(narrow.overflow.has(Control::Skip));
        let mid = ControlSet::for_width(700.0, every_control(), true, true);
        assert!(mid.bar.has(Control::Theater) && mid.overflow.has(Control::Skip));
        // Al estrechar, la barra sólo pierde controles (nunca recupera uno que ya salió).
        let mut prev = wide.bar;
        for w in (280..=1600).rev().step_by(10) {
            let bar = ControlSet::for_width(w as f32, every_control(), true, true).bar;
            assert!(
                Control::ALL.iter().all(|c| !bar.has(*c) || prev.has(*c)),
                "{w}"
            );
            prev = bar;
        }
    }

    #[test]
    fn mosaic_bar_without_quality_button_gives_its_width_to_the_other_controls() {
        // Todos los controles piden 444 puntos; lo fijo son 329 con el ⚙ y 287 sin él. A 760
        // puntos, con el ⚙ ±10 s pasa a «⋯» (como en el mosaico antes de este cambio) y sin él
        // caben todos.
        let width = 760.0;
        let with_gear = ControlSet::for_width(width, every_control(), true, true);
        assert!(with_gear.more() && with_gear.overflow.has(Control::Skip));
        let mosaic = ControlSet::for_width(width, every_control(), true, false);
        assert_eq!(mosaic.bar, every_control());
        assert!(!mosaic.more(), "sin ⚙ en la barra no hace falta «⋯»");
        // Sin ⚙ no hay nombre de calidad que poner, aunque sobre sitio.
        assert!(!ControlSet::for_width(1600.0, every_control(), true, false).quality_label);
        // Sin nada en marcha la barra sólo lleva pantalla completa, con ⚙ o sin él.
        assert_eq!(
            ControlSet::for_width(width, every_control(), false, true),
            ControlSet::for_width(width, every_control(), false, false)
        );
    }

    #[test]
    fn spare_space_moves_below_a_width_limited_video() {
        // 900 px de ancho a 16:9 son 506 px de vídeo: sobran 194 de los 700.
        let spare = spare_below_video(900.0, 700.0, 16.0 / 9.0);
        assert!((spare - 193.75).abs() < 0.01, "{spare}");
        // Sin franja negra entre el vídeo y la barra aunque el hueco sea pequeño.
        let small = spare_below_video(900.0, 520.0, 16.0 / 9.0);
        assert!((small - 13.75).abs() < 0.01, "{small}");
        // Vídeo limitado por el alto (franjas a los lados) o redondeo: nada que mover.
        assert_eq!(spare_below_video(1600.0, 700.0, 16.0 / 9.0), 0.0);
        assert_eq!(spare_below_video(900.0, 507.0, 16.0 / 9.0), 0.0);
        assert_eq!(spare_below_video(900.0, 700.0, 0.0), 0.0);
        assert_eq!(spare_below_video(900.0, 700.0, f32::NAN), 0.0);
    }

    fn parts(fixed_controls: bool, about: Option<f32>, aspect: Option<f32>) -> WatchParts {
        WatchParts {
            theater: false,
            fixed_controls,
            about,
            aspect,
        }
    }

    /// El reparto de una zona de `w`×`h` suma el total, la franja conserva su alto, el vídeo
    /// sigue siendo usable y «Acerca de» sólo ocupa sitio si está abierto.
    fn assert_full_split(w: f32, h: f32, fixed: bool, open: bool, aspect: Option<f32>) {
        let about = about_height_for(h, fixed).filter(|_| open);
        let s = WatchSplit::compute(w, h, parts(fixed, about, aspect));
        let case = format!("{w}×{h}, barra {fixed}, «Acerca de» {open}, {aspect:?}");
        let total = s.video + s.controls + s.info + s.about;
        assert!((total - h).abs() < 0.01, "{case}: {s:?}");
        assert_eq!(s.info, INFO_H, "{case}");
        assert!(s.video >= MIN_VIDEO_H_WITH_ABOUT, "{case}: {s:?}");
        match about {
            None => assert_eq!(s.about, 0.0, "{case}"),
            Some(a) => assert!(s.about >= a, "{case}: {s:?}"),
        }
    }

    #[test]
    fn strip_keeps_its_height_and_nothing_is_left_empty_below_it() {
        // 1600×900 con la capa sobre el vídeo y «Acerca de» cerrado: lo que sobra bajo el
        // vídeo (antes, unos 68 px vacíos bajo la franja) es de la zona del vídeo.
        let s = WatchSplit::compute(1178.0, 810.0, parts(false, None, Some(16.0 / 9.0)));
        let expected = WatchSplit {
            video: 714.0,
            controls: 0.0,
            info: INFO_H,
            about: 0.0,
        };
        assert_eq!(s, expected);
        // Zonas de 1280×720, 1600×900, 1920×1080 y maximizada; con y sin la capa, con y sin
        // «Acerca de», con un vídeo (16:9 y 4:3) y en el mosaico.
        let zones = [
            (684.0, 631.0),
            (1178.0, 810.0),
            (1324.0, 991.0),
            (1640.0, 1342.0),
        ];
        for (w, h) in zones {
            for fixed in [false, true] {
                for open in [false, true] {
                    for aspect in [Some(16.0 / 9.0), Some(4.0 / 3.0), None] {
                        assert_full_split(w, h, fixed, open, aspect);
                    }
                }
            }
        }
    }

    #[test]
    fn open_about_takes_the_room_left_below_a_narrow_video() {
        let about = about_height_for(810.0, false);
        assert_eq!(about, Some(292.0));
        let s = WatchSplit::compute(700.0, 810.0, parts(false, about, Some(16.0 / 9.0)));
        // El vídeo se queda con su alto justo (700 / 16 × 9) y «Acerca de» con el resto.
        assert!((s.video - 393.75).abs() < 0.01, "{s:?}");
        assert!((s.about - (810.0 - INFO_H - 393.75)).abs() < 0.01, "{s:?}");
        // En el mosaico no se recoloca nada.
        let mosaic = WatchSplit::compute(700.0, 810.0, parts(false, about, None));
        assert_eq!(mosaic.about, 292.0);
    }

    #[test]
    fn theater_mode_gives_the_strip_and_about_room_to_the_video() {
        let theater = WatchParts {
            theater: true,
            ..parts(false, Some(292.0), Some(16.0 / 9.0))
        };
        let s = WatchSplit::compute(1178.0, 810.0, theater);
        let expected = WatchSplit {
            video: 810.0,
            controls: 0.0,
            info: 0.0,
            about: 0.0,
        };
        assert_eq!(s, expected);
        let bar = WatchParts {
            fixed_controls: true,
            ..theater
        };
        let s = WatchSplit::compute(1178.0, 810.0, bar);
        assert_eq!((s.video, s.controls), (810.0 - CONTROLS_H, CONTROLS_H));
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
