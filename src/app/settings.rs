//! Página de ajustes, incluido el inicio de sesión.

use eframe::egui::{self, RichText};

use super::{App, LoginState, style, widgets};
use crate::alerts::AlertRule;

const QUALITIES: &[(&str, &str)] = &[
    ("best", "Automática (la mejor)"),
    ("1080p60", "1080p60"),
    ("720p60", "720p60"),
    ("720p30", "720p30"),
    ("480p", "480p"),
    ("360p", "360p"),
    ("160p", "160p"),
    ("audio_only", "Sólo audio"),
];

const CODECS: &[(&str, &str)] = &[
    ("h264", "H.264 (máxima compatibilidad)"),
    ("h264,h265", "H.264 + HEVC (menos datos)"),
    (
        "h264,h265,av1",
        "H.264 + HEVC + AV1 (menos datos, GPU moderna)",
    ),
];

fn list_to_text(list: &[String]) -> String {
    list.join(", ")
}

fn text_to_list(text: &str) -> Vec<String> {
    text.split(',')
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ListField {
    IgnoredUsers,
    BotNames,
    HighlightWords,
    HiddenWords,
    MutedChannels,
}

impl ListField {
    const ALL: [Self; 5] = [
        Self::IgnoredUsers,
        Self::BotNames,
        Self::HighlightWords,
        Self::HiddenWords,
        Self::MutedChannels,
    ];

    fn list_mut(self, cfg: &mut crate::config::Config) -> &mut Vec<String> {
        match self {
            Self::IgnoredUsers => &mut cfg.ignored_users,
            Self::BotNames => &mut cfg.bot_names,
            Self::HighlightWords => &mut cfg.highlight_words,
            Self::HiddenWords => &mut cfg.hidden_words,
            Self::MutedChannels => &mut cfg.muted_channels,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct FieldState {
    has_focus: bool,
    lost_focus: bool,
    enter_pressed: bool,
    changed: bool,
}

fn draft_id(field: ListField) -> egui::Id {
    egui::Id::unique("settings_list_drafts").with(field)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ListDraft {
    text: String,
    base: Vec<String>,
}

impl ListDraft {
    /// Confirma el borrador sobre `list`, conservando elementos añadidos desde fuera
    /// mientras el campo estaba enfocado (presentes en `list` y no en `self.base`).
    fn commit(self, list: &mut Vec<String>) -> bool {
        let mut merged = text_to_list(&self.text);
        for item in list.iter() {
            if !self.base.iter().any(|b| b == item)
                && !merged.iter().any(|m| m.eq_ignore_ascii_case(item))
            {
                merged.push(item.clone());
            }
        }
        if merged != *list {
            *list = merged;
            true
        } else {
            false
        }
    }
}

fn take_buffer(draft: &mut Option<ListDraft>, list: &[String]) -> String {
    draft
        .as_mut()
        .map(|d| std::mem::take(&mut d.text))
        .unwrap_or_else(|| list_to_text(list))
}

fn step_list_draft(
    draft: Option<ListDraft>,
    list: &mut Vec<String>,
    text: String,
    state: FieldState,
) -> (Option<ListDraft>, bool) {
    let commit_on_enter = state.enter_pressed && (state.has_focus || state.lost_focus);
    if state.lost_focus || commit_on_enter {
        let base = draft.map_or_else(|| list.clone(), |d| d.base);
        let changed = ListDraft { text, base }.commit(list);
        return (None, changed);
    }
    if state.has_focus {
        let next = match draft {
            Some(mut d) => {
                d.text = text;
                d
            }
            None => ListDraft {
                text,
                base: list.clone(),
            },
        };
        return (Some(next), false);
    }
    if state.changed {
        let base = draft.map_or_else(|| list.clone(), |d| d.base);
        let changed = ListDraft { text, base }.commit(list);
        return (None, changed);
    }
    if let Some(mut d) = draft {
        d.text = text;
        let changed = d.commit(list);
        return (None, changed);
    }
    (None, false)
}

/// Vuelca todos los borradores pendientes de listas de Ajustes en `cfg` sin clonar.
fn flush_list_drafts(ctx: &egui::Context, cfg: &mut crate::config::Config) -> bool {
    let mut any_changed = false;
    ctx.data_mut(|d| {
        for field in ListField::ALL {
            if let Some(draft) = d.remove_temp::<ListDraft>(draft_id(field)) {
                any_changed |= draft.commit(field.list_mut(cfg));
            }
        }
    });
    any_changed
}

fn edit_list_field(
    ui: &mut egui::Ui,
    field: ListField,
    list: &mut Vec<String>,
    width: f32,
    hint: Option<&str>,
    hover: Option<&str>,
) -> bool {
    let id = draft_id(field);
    let mut draft = ui.ctx().data_mut(|d| d.remove_temp::<ListDraft>(id));
    let mut text = take_buffer(&mut draft, list);
    let mut edit = egui::TextEdit::singleline(&mut text).desired_width(width);
    if let Some(h) = hint {
        edit = edit.hint_text(h);
    }
    let mut resp = ui.add(edit);
    if let Some(tip) = hover {
        resp = resp.on_hover_text(tip);
    }
    let enter_pressed = ui.input(|i| i.key_pressed(egui::Key::Enter));
    let (next_draft, changed) = step_list_draft(
        draft,
        list,
        text,
        FieldState {
            has_focus: resp.has_focus(),
            lost_focus: resp.lost_focus(),
            enter_pressed,
            changed: resp.changed(),
        },
    );
    if let Some(next) = next_draft {
        ui.ctx().data_mut(|d| d.insert_temp(id, next));
    }
    changed
}

/// Texto del portapapeles de Windows, sin espacios alrededor.
fn clipboard_text() -> Option<String> {
    let text = arboard::Clipboard::new().ok()?.get_text().ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn group(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(style::surface())
        .stroke(egui::Stroke::new(1.0, style::border()))
        .corner_radius(style::R_CARD)
        .inner_margin(egui::Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width().min(780.0));
            ui.label(widgets::heading(title, 16.0));
            ui.add_space(8.0);
            add(ui);
        });
    ui.add_space(10.0);
}

impl App {
    /// Confirma borradores pendientes de listas de Ajustes al salir de esa página,
    /// ocultar a la bandeja o cerrar la app.
    pub(super) fn flush_settings_list_drafts(&mut self, ctx: &egui::Context) {
        if flush_list_drafts(ctx, &mut self.cfg) {
            self.mark_dirty();
        }
    }

    fn paste_client_id(&mut self) {
        match clipboard_text() {
            Some(text) => {
                self.client_id_input = text;
                self.login_state = LoginState::Idle;
            }
            None => {
                self.login_state = LoginState::Failed(
                    "El portapapeles está vacío: copia el Client ID en dev.twitch.tv y vuelve a pulsar «Pegar».".into(),
                );
            }
        }
    }

    pub(super) fn page_settings(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                widgets::section_title(ui, "Ajustes");
                self.settings_account(ui);
                self.settings_playback(ui);
                self.settings_chat(ui);
                self.settings_alerts(ui);
                self.settings_desktop(ui);
                self.settings_appearance(ui);
                self.settings_tools(ui);
                self.settings_shortcuts(ui);
            });
    }

    fn settings_account(&mut self, ui: &mut egui::Ui) {
        group(ui, "Cuenta de Twitch", |ui| {
            if let Some(s) = self.session() {
                ui.horizontal(|ui| {
                    ui.label(format!("Conectado como {}", s.login));
                    ui.label(RichText::new("●").color(style::OK));
                });
                ui.label(widgets::dim(format!("Permisos: {}", s.scopes.join(", "))).size(11.0));
                if ui.button("Cerrar sesión").clicked() {
                    self.logout();
                }
                return;
            }
            ui.label("Para usar la API oficial necesitas un Client ID propio (gratis, 2 minutos):");
            ui.label(widgets::dim(
                "1. Entra en dev.twitch.tv/console y pulsa «Register Your Application».",
            ));
            ui.label(widgets::dim("2. Nombre: el que quieras · OAuth Redirect URL: http://localhost · Categoría: Application Integration · Client Type: Public."));
            ui.label(widgets::dim("3. Copia el «Client ID» y pégalo aquí."));
            if ui.link("Abrir dev.twitch.tv/console").clicked() {
                let _ = open::that("https://dev.twitch.tv/console/apps/create");
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label("Client ID:");
                let field = ui.add(
                    egui::TextEdit::singleline(&mut self.client_id_input)
                        .desired_width(300.0)
                        .hint_text("Ctrl+V o botón «Pegar»"),
                );
                let mut paste = ui
                    .button("Pegar")
                    .on_hover_text("Pega lo que copiaste de dev.twitch.tv")
                    .clicked();
                field.context_menu(|ui| {
                    if ui.button("Pegar").clicked() {
                        paste = true;
                        ui.close();
                    }
                });
                if paste {
                    self.paste_client_id();
                }
            });
            ui.add_space(6.0);
            match &self.login_state {
                LoginState::Idle | LoginState::Failed(_) => {
                    if let LoginState::Failed(e) = &self.login_state {
                        ui.label(RichText::new(e).color(style::WARN));
                    }
                    if ui
                        .add(widgets::accent_button("Iniciar sesión con Twitch"))
                        .clicked()
                    {
                        self.start_login();
                    }
                }
                LoginState::Requesting => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Contactando con Twitch…");
                    });
                }
                LoginState::Waiting(code) => {
                    let code = code.clone();
                    ui.label("Se abrió el navegador. Autoriza la aplicación con este código:");
                    ui.label(
                        RichText::new(&code.user_code)
                            .size(28.0)
                            .family(style::bold())
                            .color(style::accent()),
                    );
                    ui.horizontal(|ui| {
                        if ui.button("Abrir twitch.tv/activate").clicked() {
                            let _ = open::that(&code.verification_uri);
                        }
                        if ui.button("Copiar código").clicked() {
                            ui.ctx().copy_text(code.user_code.clone());
                        }
                        ui.spinner();
                        ui.label(widgets::dim("Esperando la autorización…"));
                    });
                }
            }
        });
    }

    fn settings_playback(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        let mut secondary_changed = false;
        let preferred_before = self.cfg.preferred_quality.clone();
        group(ui, "Reproducción", |ui| {
            egui::Grid::new("play_grid").num_columns(2).spacing([16.0, 8.0]).show(ui, |ui| {
                ui.label("Calidad preferida");
                changed |= combo(ui, "q_pref", &mut self.cfg.preferred_quality, QUALITIES);
                ui.end_row();
                ui.label("Calidad de los demás en el mosaico");
                if combo(ui, "q_sec", &mut self.cfg.secondary_quality, QUALITIES) {
                    changed = true;
                    secondary_changed = true;
                }
                ui.end_row();
                ui.label("Códecs de vídeo");
                changed |= combo(ui, "codecs", &mut self.cfg.codecs, CODECS);
                ui.end_row();
                ui.label("Retroceso del directo");
                changed |= widgets::slider(ui,egui::Slider::new(&mut self.cfg.rewind_minutes, 1..=30).suffix(" min"))
                    .on_hover_text("Se guarda en disco, no en RAM. Permite volver atrás, ir a los momentos y guardar clips.")
                    .changed();
                ui.end_row();
                ui.label("Duración de los clips");
                changed |= widgets::slider(ui,egui::Slider::new(&mut self.cfg.clip_seconds, 5..=180).suffix(" s")).changed();
                ui.end_row();
                ui.label("Carpeta de clips");
                ui.horizontal(|ui| {
                    let mut dir = self.cfg.clips_dir().display().to_string();
                    if ui.add(egui::TextEdit::singleline(&mut dir).desired_width(300.0)).changed() {
                        self.cfg.clips_dir = dir;
                        changed = true;
                    }
                    if ui.button("Abrir").clicked() {
                        let d = self.cfg.clips_dir();
                        let _ = std::fs::create_dir_all(&d);
                        let _ = open::that(d);
                    }
                });
                ui.end_row();
            });
            changed |= ui
                .checkbox(
                    &mut self.cfg.low_latency,
                    "Baja latencia (menos retraso respecto al streamer)",
                )
                .changed();
            changed |= ui
                .checkbox(&mut self.cfg.hwdec, "Decodificación por hardware (GPU)")
                .changed();
            changed |= ui
                .checkbox(
                    &mut self.cfg.light_mosaic,
                    "Mosaico ligero: los directos secundarios usan ~50 MB menos (algo más de retraso)",
                )
                .changed();
            changed |= ui
                .checkbox(
                    &mut self.cfg.audio_only_when_minimized,
                    "Al minimizar la ventana, apagar el vídeo y dejar sólo el audio",
                )
                .changed();
            changed |= ui
                .checkbox(
                    &mut self.cfg.battery_saver,
                    "Con batería, limitar la calidad a 720p (se restaura al enchufar)",
                )
                .changed();
            ui.label(
                widgets::dim(
                    "Los cambios de retroceso y GPU se aplican al abrir un reproductor nuevo.",
                )
                .size(11.0),
            );
        });
        if changed {
            self.mark_dirty();
        }
        // Los directos que ya se están viendo cambian a la nueva calidad.
        if secondary_changed || self.cfg.preferred_quality != preferred_before {
            self.apply_roles();
        }
    }

    fn settings_chat(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        group(ui, "Chat", |ui| {
            changed |= widgets::slider(
                ui,
                egui::Slider::new(&mut self.cfg.chat_font_size, 10.0..=24.0)
                    .text("Tamaño de letra"),
            )
            .changed();
            changed |= ui
                .checkbox(&mut self.cfg.show_timestamps, "Mostrar la hora")
                .changed();
            changed |= ui
                .checkbox(
                    &mut self.cfg.chat_history,
                    "Cargar los mensajes recientes al abrir un chat",
                )
                .on_hover_text(
                    "Los pide a recent-messages.robotty.de, el servicio que usan Chatterino y \
                     DankChat. Sólo se envía el nombre del canal.",
                )
                .changed();
            changed |= ui
                .checkbox(&mut self.cfg.show_badges, "Mostrar insignias")
                .changed();
            if ui
                .checkbox(
                    &mut self.cfg.animated_emotes,
                    "Emotes animados (desactívalo para ahorrar CPU)",
                )
                .changed()
            {
                self.images.animate = self.cfg.animated_emotes;
                changed = true;
            }
            changed |= ui
                .checkbox(&mut self.cfg.hide_bots, "Ocultar bots")
                .changed();
            ui.horizontal(|ui| {
                ui.label("Densidad:");
                for (value, name) in super::chat_list::DENSITIES {
                    if ui
                        .selectable_label(self.cfg.chat_density == value, name)
                        .clicked()
                    {
                        self.cfg.chat_density = value;
                        changed = true;
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.label("Usuarios ignorados:");
                changed |= edit_list_field(
                    ui,
                    ListField::IgnoredUsers,
                    &mut self.cfg.ignored_users,
                    380.0,
                    Some("nadie"),
                    Some("Separados por comas. También: clic derecho en un nombre del chat → Ignorar."),
                );
            });
            ui.horizontal(|ui| {
                ui.label("Bots:");
                changed |= edit_list_field(
                    ui,
                    ListField::BotNames,
                    &mut self.cfg.bot_names,
                    480.0,
                    None,
                    None,
                );
            });
            ui.horizontal(|ui| {
                ui.label("Resaltar palabras:");
                changed |= edit_list_field(
                    ui,
                    ListField::HighlightWords,
                    &mut self.cfg.highlight_words,
                    380.0,
                    Some("p. ej. sorteo, pregunta"),
                    None,
                );
            });
            ui.horizontal(|ui| {
                ui.label("Ocultar mensajes con:");
                changed |= edit_list_field(
                    ui,
                    ListField::HiddenWords,
                    &mut self.cfg.hidden_words,
                    360.0,
                    Some("spoilers, palabras molestas…"),
                    None,
                );
            });
            ui.separator();
            changed |= ui
                .checkbox(
                    &mut self.cfg.moments_enabled,
                    "Detectar momentos destacados (picos de actividad del chat)",
                )
                .changed();
            if widgets::slider(
                ui,
                egui::Slider::new(&mut self.cfg.moments_sensitivity, 0.3..=3.0)
                    .text("Sensibilidad"),
            )
            .changed()
            {
                for c in self.chats.values_mut() {
                    c.detector.set_sensitivity(self.cfg.moments_sensitivity);
                }
                changed = true;
            }
        });
        if changed {
            self.mark_dirty();
        }
    }

    fn settings_alerts(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        group(ui, "Avisos", |ui| {
            changed |= ui
                .checkbox(&mut self.cfg.notifications, "Notificaciones de Windows")
                .changed();
            changed |= ui
                .checkbox(
                    &mut self.cfg.notify_all_live,
                    "Avisar cuando cualquier canal seguido entre en directo",
                )
                .changed();
            ui.horizontal(|ui| {
                ui.label("Canales silenciados:");
                changed |= edit_list_field(
                    ui,
                    ListField::MutedChannels,
                    &mut self.cfg.muted_channels,
                    380.0,
                    None,
                    None,
                );
            });
            ui.add_space(6.0);
            ui.label(RichText::new("Avisos inteligentes").family(style::bold()));
            ui.label(widgets::dim("Sólo se evalúan al empezar un directo nuevo (no si cambian el juego o el título en mitad del directo). Ejemplos: «ibai empiece con Minecraft» o «cualquier canal empiece con torneo en el título». Los campos vacíos valen para cualquiera.").size(12.0));
            let mut remove = None;
            egui::Grid::new("rules")
                .num_columns(5)
                .spacing([8.0, 6.0])
                .show(ui, |ui| {
                    ui.label(widgets::dim("Activa"));
                    ui.label(widgets::dim("Canal"));
                    ui.label(widgets::dim("Juego contiene"));
                    ui.label(widgets::dim("Título contiene"));
                    ui.label("");
                    ui.end_row();
                    for (i, r) in self.cfg.alert_rules.iter_mut().enumerate() {
                        changed |= ui.checkbox(&mut r.enabled, "").changed();
                        changed |= ui
                            .add(
                                egui::TextEdit::singleline(&mut r.channel)
                                    .hint_text("cualquiera")
                                    .desired_width(120.0),
                            )
                            .changed();
                        changed |= ui
                            .add(
                                egui::TextEdit::singleline(&mut r.game_contains)
                                    .desired_width(140.0),
                            )
                            .changed();
                        changed |= ui
                            .add(
                                egui::TextEdit::singleline(&mut r.title_contains)
                                    .desired_width(160.0),
                            )
                            .changed();
                        if ui.small_button("🗑").clicked() {
                            remove = Some(i);
                        }
                        ui.end_row();
                    }
                });
            if let Some(i) = remove {
                self.cfg.alert_rules.remove(i);
                changed = true;
            }
            ui.horizontal(|ui| {
                if ui.button("+ Añadir regla").clicked() {
                    self.cfg.alert_rules.push(AlertRule {
                        enabled: true,
                        ..Default::default()
                    });
                    changed = true;
                }
                if ui.button("Probar notificación").clicked() {
                    crate::notify::toast(
                        "Purpura".into(),
                        "Así se verán los avisos de directos.".into(),
                    );
                }
            });
            if !self.logged_in() {
                ui.label(
                    RichText::new("Los avisos necesitan sesión iniciada.")
                        .color(style::WARN)
                        .size(12.0),
                );
            }
        });
        if changed {
            self.mark_dirty();
        }
    }

    fn settings_desktop(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        group(ui, "Escritorio", |ui| {
            changed |= ui
                .checkbox(
                    &mut self.cfg.close_to_tray,
                    "Al cerrar la ventana, seguir en la bandeja del sistema para avisar de directos",
                )
                .on_hover_text(
                    "El directo con sonido sigue en sólo audio y los demás del mosaico se detienen; \
                     al abrir la ventana vuelve todo como estaba. Para salir del todo: clic derecho \
                     en el icono → Salir.",
                )
                .changed();
            changed |= ui
                .checkbox(
                    &mut self.cfg.media_keys,
                    "Teclas multimedia y panel de medios de Windows (reproducir/pausa, siguiente)",
                )
                .changed();
            ui.label(
                widgets::dim("Las teclas multimedia se activan o desactivan al reiniciar la app.")
                    .size(11.0),
            );
        });
        if changed {
            self.mark_dirty();
        }
    }

    fn settings_appearance(&mut self, ui: &mut egui::Ui) {
        let mut theme_changed = false;
        group(ui, "Apariencia", |ui| {
            ui.horizontal(|ui| {
                ui.label("Color de acento");
                ui.add_space(6.0);
                for (key, name, color) in style::ACCENTS {
                    let selected = self.cfg.accent == key;
                    let (rect, resp) =
                        ui.allocate_exact_size(egui::vec2(26.0, 26.0), egui::Sense::click());
                    let painter = ui.painter();
                    painter.circle_filled(rect.center(), 10.0, color);
                    if selected {
                        painter.circle_stroke(
                            rect.center(),
                            12.5,
                            egui::Stroke::new(2.0, egui::Color32::WHITE),
                        );
                    } else if resp.hovered() {
                        painter.circle_stroke(
                            rect.center(),
                            12.5,
                            egui::Stroke::new(1.5, style::border_hi()),
                        );
                    }
                    if resp.on_hover_text(name).clicked() && !selected {
                        self.cfg.accent = key.to_string();
                        theme_changed = true;
                    }
                }
            });
            theme_changed |= ui
                .checkbox(
                    &mut self.cfg.oled,
                    "Modo OLED: fondo negro puro (en pantallas OLED gasta menos batería)",
                )
                .changed();
        });
        if theme_changed {
            style::apply_theme(ui.ctx(), &self.cfg);
            self.color_window_frame();
            self.mark_dirty();
        }
    }

    fn settings_tools(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        let mut redetect = false;
        group(ui, "Herramientas e interfaz", |ui| {
            let sl = self
                .tools
                .streamlink
                .as_ref()
                .map(|p| p.display().to_string());
            let mpv = self.tools.mpv.as_ref().map(|p| p.display().to_string());
            for (name, found, path, install) in [
                (
                    "Streamlink",
                    sl,
                    &mut self.cfg.streamlink_path,
                    "winget install Streamlink.Streamlink",
                ),
                (
                    "mpv",
                    mpv,
                    &mut self.cfg.mpv_path,
                    "winget install shinchiro.mpv",
                ),
            ] {
                ui.horizontal(|ui| match &found {
                    Some(p) => {
                        ui.label(RichText::new("●").color(style::OK));
                        ui.label(format!("{name}: {p}"));
                    }
                    None => {
                        ui.label(RichText::new("●").color(style::LIVE));
                        ui.label(format!("{name}: no encontrado — instálalo con «{install}»"));
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(widgets::dim("Ruta manual:"));
                    changed |= ui
                        .add(
                            egui::TextEdit::singleline(path)
                                .hint_text("automática")
                                .desired_width(380.0),
                        )
                        .changed();
                });
            }
            if ui.button("Volver a detectar").clicked() {
                redetect = true;
            }
            ui.separator();
            let resp = widgets::slider(
                ui,
                egui::Slider::new(&mut self.cfg.ui_scale, 0.8..=1.6)
                    .text("Tamaño de la interfaz")
                    .update_while_editing(false),
            );
            if resp.drag_stopped() || (resp.changed() && !resp.dragged()) {
                ui.ctx().set_zoom_factor(self.cfg.ui_scale);
                changed = true;
            }
            ui.horizontal(|ui| {
                if ui.button("Abrir carpeta de registros").clicked() {
                    let _ = open::that(crate::paths::logs_dir());
                }
                if ui.button("Abrir carpeta de configuración").clicked() {
                    let _ = open::that(crate::paths::data_dir());
                }
            });
            ui.label(
                widgets::dim(format!(
                    "Purpura {} · cliente no oficial · imágenes en memoria: {}",
                    env!("CARGO_PKG_VERSION"),
                    self.images.loaded_count()
                ))
                .size(11.0),
            );
        });
        if redetect {
            self.tools.streamlink = crate::streamlink::find_streamlink(&self.cfg.streamlink_path);
            self.tools.mpv = crate::streamlink::find_mpv(&self.cfg.mpv_path);
        }
        if changed {
            self.mark_dirty();
        }
    }

    fn settings_shortcuts(&mut self, ui: &mut egui::Ui) {
        group(ui, "Atajos de teclado", |ui| {
            egui::Grid::new("keys")
                .num_columns(2)
                .spacing([24.0, 4.0])
                .show(ui, |ui| {
                    for (k, what) in [
                        (
                            "Espacio / clic en el vídeo",
                            "Pausa o reanuda (en el mosaico, el primer clic elige el directo)",
                        ),
                        (
                            "Clic derecho en el vídeo",
                            "Pausa o reanuda (en el mosaico: poner en principal o cuadrícula)",
                        ),
                        ("M", "Silenciar"),
                        (
                            "F / doble clic en el vídeo",
                            "Pantalla completa (en el mosaico, doble clic lo ve solo en grande o vuelve al mosaico)",
                        ),
                        ("P", "Ventana flotante siempre visible"),
                        ("← / →", "Retroceder / avanzar 10 s"),
                        ("↑ / ↓ / rueda sobre el vídeo", "Volumen"),
                        ("L", "Volver al directo"),
                        ("C", "Guardar clip local"),
                        ("T", "Modo cine"),
                        ("H", "Ocultar o mostrar el chat"),
                        ("A", "Modo escucha (sólo audio)"),
                        ("I", "Mostrar u ocultar «Acerca de» bajo el vídeo"),
                        (
                            "Esc",
                            "Salir de pantalla completa, flotante, vista sola del mosaico o modo cine",
                        ),
                        ("Retroceso", "Página anterior"),
                        ("Tab (en el chat)", "Completar emotes y nombres"),
                    ] {
                        ui.label(RichText::new(k).family(style::bold()));
                        ui.label(widgets::dim(what));
                        ui.end_row();
                    }
                });
        });
    }
}

fn combo(ui: &mut egui::Ui, id: &str, value: &mut String, options: &[(&str, &str)]) -> bool {
    let mut changed = false;
    let current = options
        .iter()
        .find(|(k, _)| *k == value.as_str())
        .map(|(_, l)| l.to_string())
        .unwrap_or_else(|| value.clone());
    egui::ComboBox::from_id_salt(id)
        .selected_text(current)
        .width(300.0)
        .show_ui(ui, |ui| {
            for (k, label) in options {
                if ui.selectable_label(value.as_str() == *k, *label).clicked() {
                    *value = k.to_string();
                    changed = true;
                }
            }
        });
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_conversion() {
        assert_eq!(text_to_list(" A, b ,,c "), vec!["a", "b", "c"]);
        assert_eq!(list_to_text(&["x".into(), "y".into()]), "x, y");
    }

    #[test]
    fn typing_trailing_comma_keeps_comma_in_draft() {
        let mut list = vec!["uno".to_string()];
        let (mut draft, changed) = step_list_draft(
            None,
            &mut list,
            "sorteo,".to_string(),
            FieldState {
                has_focus: true,
                lost_focus: false,
                enter_pressed: false,
                changed: true,
            },
        );
        assert!(!changed, "no debe confirmar mientras sigue enfocado");
        assert_eq!(list, vec!["uno"]);
        assert_eq!(take_buffer(&mut draft, &list), "sorteo,");
    }

    #[test]
    fn typing_space_preserves_space_in_draft() {
        let mut list = Vec::new();
        let (mut draft, _) = step_list_draft(
            None,
            &mut list,
            "gran ".to_string(),
            FieldState {
                has_focus: true,
                lost_focus: false,
                enter_pressed: false,
                changed: true,
            },
        );
        assert_eq!(take_buffer(&mut draft, &list), "gran ");
        let (mut draft, _) = step_list_draft(
            draft,
            &mut list,
            "gran final".to_string(),
            FieldState {
                has_focus: true,
                lost_focus: false,
                enter_pressed: false,
                changed: true,
            },
        );
        assert_eq!(take_buffer(&mut draft, &list), "gran final");
    }

    #[test]
    fn committing_draft_normalizes_commas_and_spaces() {
        let mut list = Vec::new();
        let (draft, _) = step_list_draft(
            None,
            &mut list,
            "a, b ,, c".to_string(),
            FieldState {
                has_focus: true,
                lost_focus: false,
                enter_pressed: false,
                changed: true,
            },
        );
        let (draft, changed) = step_list_draft(
            draft,
            &mut list,
            "a, b ,, c".to_string(),
            FieldState {
                has_focus: false,
                lost_focus: true,
                enter_pressed: false,
                changed: false,
            },
        );
        assert!(changed);
        assert_eq!(list, vec!["a", "b", "c"]);
        assert!(draft.is_none());

        // También confirma al pulsar Intro.
        let (draft, changed) = step_list_draft(
            None,
            &mut list,
            "x, y".to_string(),
            FieldState {
                has_focus: true,
                lost_focus: false,
                enter_pressed: true,
                changed: true,
            },
        );
        assert!(changed);
        assert_eq!(list, vec!["x", "y"]);
        assert!(draft.is_none());
    }

    #[test]
    fn external_list_change_is_reflected_when_unfocused() {
        let mut draft = None;
        let mut list = vec!["uno".to_string()];
        assert_eq!(take_buffer(&mut draft, &list), "uno");
        list.push("dos".to_string());
        assert_eq!(take_buffer(&mut draft, &list), "uno, dos");
    }

    #[test]
    fn focused_draft_is_not_overwritten_by_external_list_change() {
        let mut list = vec!["uno".to_string()];
        let (mut draft, _) = step_list_draft(
            None,
            &mut list,
            "uno, borrador,".to_string(),
            FieldState {
                has_focus: true,
                lost_focus: false,
                enter_pressed: false,
                changed: true,
            },
        );
        list.push("externo".to_string());
        assert_eq!(take_buffer(&mut draft, &list), "uno, borrador,");
    }

    #[test]
    fn explicit_flush_commits_pending_draft_from_context_without_losing_focus() {
        let ctx = egui::Context::default();
        let mut cfg = crate::config::Config::default();
        let (draft, changed) = step_list_draft(
            None,
            &mut cfg.ignored_users,
            "troll1, troll2,".to_string(),
            FieldState {
                has_focus: true,
                lost_focus: false,
                enter_pressed: false,
                changed: true,
            },
        );
        assert!(!changed);
        assert!(cfg.ignored_users.is_empty());
        ctx.data_mut(|d| d.insert_temp(draft_id(ListField::IgnoredUsers), draft.unwrap()));

        // Vuelca explícitamente (como al salir de Ajustes, cerrar o ir a bandeja).
        assert!(flush_list_drafts(&ctx, &mut cfg));
        assert_eq!(cfg.ignored_users, vec!["troll1", "troll2"]);
        assert!(
            ctx.data(|d| d.get_temp::<ListDraft>(draft_id(ListField::IgnoredUsers)))
                .is_none(),
            "el borrador debe retirarse del contexto tras el volcado"
        );
        assert!(!flush_list_drafts(&ctx, &mut cfg));
    }

    #[test]
    fn committing_draft_preserves_items_added_externally_without_duplicates() {
        let mut list = vec!["a".to_string()];
        let (draft, _) = step_list_draft(
            None,
            &mut list,
            "a, b".to_string(),
            FieldState {
                has_focus: true,
                lost_focus: false,
                enter_pressed: false,
                changed: true,
            },
        );
        // Mientras el campo está enfocado, se añade «c» desde fuera (p. ej. chat aparte).
        list.push("c".to_string());
        let (draft, changed) = step_list_draft(
            draft,
            &mut list,
            "a, b".to_string(),
            FieldState {
                has_focus: false,
                lost_focus: true,
                enter_pressed: false,
                changed: false,
            },
        );
        assert!(changed);
        assert!(draft.is_none());
        assert_eq!(list, vec!["a", "b", "c"]);

        // Si el borrador ya contenía «c», no se duplica.
        let mut list2 = vec!["a".to_string()];
        let (draft2, _) = step_list_draft(
            None,
            &mut list2,
            "a, b, c".to_string(),
            FieldState {
                has_focus: true,
                lost_focus: false,
                enter_pressed: false,
                changed: true,
            },
        );
        list2.push("c".to_string());
        let (_, changed2) = step_list_draft(
            draft2,
            &mut list2,
            "a, b, c".to_string(),
            FieldState {
                has_focus: false,
                lost_focus: true,
                enter_pressed: false,
                changed: false,
            },
        );
        assert!(changed2);
        assert_eq!(list2, vec!["a", "b", "c"]);
    }
}
