//! Página de ajustes, incluido el inicio de sesión.

use eframe::egui::{self, RichText};

use super::settings_lists::{ListField, edit_list_field};
use super::{App, LoginState, style, widgets};
use crate::alerts::AlertRule;
use crate::auth;
use crate::config::Config;

/// Ayuda de la fila «Retroceso del directo».
const REWIND_HELP: &str = "Graba en disco los últimos minutos para volver atrás, ir a los momentos \
                           y guardar clips. Apagado no graba nada";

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

/// Texto del portapapeles de Windows, sin espacios alrededor.
fn clipboard_text() -> Option<String> {
    let text = arboard::Clipboard::new().ok()?.get_text().ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

pub(super) fn group(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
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
    fn paste_client_id(&mut self) {
        match clipboard_text() {
            Some(text) => {
                self.client_id_input = text;
                self.cancel_login();
            }
            None => {
                self.login_state = LoginState::Failed(
                    "El portapapeles está vacío: copia el Client ID en dev.twitch.tv y vuelve a pulsar «Pegar».".into(),
                );
            }
        }
    }

    /// Muestra la confirmación de «Copiar código» (o el fallo) en la página de Ajustes.
    fn report_copied_code(&mut self, copied: Option<bool>) {
        match copied {
            Some(true) => self.notice("Código copiado"),
            Some(false) => self.notice("No se pudo copiar el código"),
            None => {}
        }
    }

    pub(super) fn page_settings(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                widgets::section_title(ui, "Ajustes");
                self.settings_about(ui);
                self.settings_install(ui);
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

    fn moderation_checkbox(&mut self, ui: &mut egui::Ui, in_progress: bool) -> bool {
        let mut enabled = self.moderation_enabled();
        if draw_moderation_checkbox(ui, &mut enabled, in_progress).changed() {
            self.cfg.moderation_tools = Some(enabled);
            self.mark_dirty();
            self.cancel_login();
        }
        enabled
    }

    fn settings_account(&mut self, ui: &mut egui::Ui) {
        group(ui, "Cuenta de Twitch", |ui| {
            let session = self.session();
            let in_progress = matches!(
                self.login_state,
                LoginState::Requesting | LoginState::Waiting(_)
            );
            let mut start_login = false;
            let mut cancel = false;
            if let Some(s) = &session {
                ui.horizontal(|ui| {
                    ui.label(format!("Conectado como {}", s.login));
                    ui.label(RichText::new("●").color(style::OK));
                });
                ui.label(widgets::dim(format!("Permisos: {}", s.scopes.join(", "))).size(11.0));
                if ui.button("Cerrar sesión").clicked() {
                    self.logout();
                    return;
                }
                ui.add_space(6.0);
                let enabled = self.moderation_checkbox(ui, in_progress);
                if enabled && !auth::has_all_mod_scopes(&s.scopes) {
                    ui.add_space(4.0);
                    if ui
                        .add_enabled(!in_progress, widgets::accent_button("Conceder permisos"))
                        .clicked()
                    {
                        start_login = true;
                    }
                } else if !enabled && auth::has_any_mod_scope(&s.scopes) {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Tu sesión actual aún tiene estos permisos.")
                            .color(style::WARN)
                            .size(12.0),
                    );
                    if ui
                        .add_enabled(!in_progress, egui::Button::new("Volver a iniciar sesión"))
                        .clicked()
                    {
                        start_login = true;
                    }
                }
                if !matches!(self.login_state, LoginState::Idle) {
                    ui.add_space(6.0);
                    let copied = draw_login_actions(
                        ui,
                        &self.login_state,
                        false,
                        &mut start_login,
                        &mut cancel,
                    );
                    self.report_copied_code(copied);
                }
            } else {
                let mut mod_enabled = self.moderation_enabled();
                let actions = draw_disconnected_account(
                    ui,
                    auth::bundled_client_id().is_some(),
                    &self.login_state,
                    &mut self.cfg.use_custom_client_id,
                    &mut self.client_id_input,
                    &mut mod_enabled,
                    in_progress,
                );
                if actions.moderation_changed {
                    self.cfg.moderation_tools = Some(mod_enabled);
                    self.mark_dirty();
                    self.cancel_login();
                }
                if actions.mode_changed {
                    self.mark_dirty();
                    self.cancel_login();
                }
                if actions.paste_client_id {
                    self.paste_client_id();
                }
                self.report_copied_code(actions.copied_code);
                start_login = actions.start_login;
                cancel = actions.cancel_login;
            }
            if cancel {
                self.cancel_login();
            } else if start_login {
                self.start_login();
            }
        });
    }

    fn settings_playback(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        let mut secondary_changed = false;
        let preferred_before = self.cfg.preferred_quality.clone();
        let rewind_before = self.cfg.rewind_enabled;
        group(ui, "Reproducción", |ui| {
            egui::Grid::new("play_grid")
                .num_columns(2)
                .spacing([16.0, 8.0])
                .show(ui, |ui| {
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
                    changed |= rewind_controls(ui, &mut self.cfg);
                    ui.end_row();
                    ui.label("Duración de los clips");
                    changed |= widgets::slider(
                        ui,
                        egui::Slider::new(&mut self.cfg.clip_seconds, 5..=180).suffix(" s"),
                    )
                    .changed();
                    ui.end_row();
                    ui.label("Carpeta de clips");
                    ui.horizontal(|ui| {
                        let mut dir = self.cfg.clips_dir().display().to_string();
                        if ui
                            .add(egui::TextEdit::singleline(&mut dir).desired_width(300.0))
                            .changed()
                        {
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
                    "Activar o apagar el retroceso vale al momento; los minutos, en la siguiente carga, y la GPU, al abrir un reproductor nuevo.",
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
        if self.cfg.rewind_enabled != rewind_before {
            self.apply_rewind_setting();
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
            changed |= self.settings_moments(ui);
        });
        if changed {
            self.mark_dirty();
        }
    }

    /// Pestaña «Momentos» (apagada por defecto) y, debajo, su detección y sensibilidad.
    fn settings_moments(&mut self, ui: &mut egui::Ui) -> bool {
        let was_active = self.cfg.moments_active();
        let mut changed = ui
            .checkbox(
                &mut self.cfg.moments_tab,
                "Pestaña Momentos (picos de actividad del chat)",
            )
            .changed();
        ui.add_enabled_ui(self.cfg.moments_tab, |ui| {
            ui.indent("moments_detection", |ui| {
                changed |= ui
                    .checkbox(
                        &mut self.cfg.moments_enabled,
                        "Detectar momentos destacados",
                    )
                    .changed();
                let sensitivity = egui::Slider::new(&mut self.cfg.moments_sensitivity, 0.3..=3.0)
                    .text("Sensibilidad");
                if widgets::slider(ui, sensitivity).changed() {
                    for c in self.chats.values_mut() {
                        c.detector.set_sensitivity(self.cfg.moments_sensitivity);
                    }
                    changed = true;
                }
            });
        });
        // Apagado, el detector no avanzaba: vuelve a empezar en vez de ver un pico en el hueco.
        if !was_active && self.cfg.moments_active() {
            self.restart_moment_detectors();
        }
        changed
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
                    "Lo que estabas viendo se pausa, salvo si lo habías puesto en sólo audio: eso \
                     sigue sonando. Al abrir la ventana, los directos vuelven en vivo y los vídeos \
                     siguen donde estaban. Para salir del todo: clic derecho en el icono → Salir.",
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
        let mut motion_changed = false;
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
            motion_changed |= ui
                .checkbox(&mut self.cfg.animations, "Animaciones")
                .changed();
            if !self.system_animations {
                ui.label(
                    widgets::dim("Windows tiene las animaciones desactivadas; Purpura lo respeta")
                        .size(11.0),
                );
            }
        });
        if theme_changed {
            style::apply_theme(ui.ctx(), &self.cfg);
            self.color_window_frame();
            self.mark_dirty();
        }
        if motion_changed {
            self.sync_motion(ui.ctx());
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
                    "Imágenes en memoria: {}",
                    self.images.loaded_count()
                ))
                .size(11.0),
            );
        });
        if redetect {
            self.redetect_tools();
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
                        ("Retroceso o botón atrás del ratón", "Página anterior"),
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

#[derive(Default)]
struct DisconnectedAccountActions {
    start_login: bool,
    cancel_login: bool,
    paste_client_id: bool,
    mode_changed: bool,
    moderation_changed: bool,
    /// `Some(true/false)` si se pulsó «Copiar código» y si se pudo copiar.
    copied_code: Option<bool>,
}

fn draw_disconnected_account(
    ui: &mut egui::Ui,
    has_bundled: bool,
    login_state: &LoginState,
    use_custom: &mut bool,
    client_id_input: &mut String,
    mod_enabled: &mut bool,
    in_progress: bool,
) -> DisconnectedAccountActions {
    let mut actions = DisconnectedAccountActions::default();
    if has_bundled {
        actions.copied_code = draw_login_actions(
            ui,
            login_state,
            true,
            &mut actions.start_login,
            &mut actions.cancel_login,
        );
        ui.add_space(4.0);
        ui.label(
            widgets::dim(
                "Entras con tu usuario y contraseña en la web de Twitch; Purpura nunca los ve.",
            )
            .size(12.0),
        );
        ui.add_space(8.0);
        actions.moderation_changed =
            draw_moderation_checkbox(ui, mod_enabled, in_progress).changed();
        ui.add_space(6.0);
        let (mode_changed, paste) =
            draw_advanced_client_id(ui, use_custom, client_id_input, in_progress);
        actions.mode_changed = mode_changed;
        actions.paste_client_id = paste;
    } else {
        actions.paste_client_id = draw_custom_client_id_input(ui, client_id_input, !in_progress);
        ui.add_space(6.0);
        actions.moderation_changed =
            draw_moderation_checkbox(ui, mod_enabled, in_progress).changed();
        ui.add_space(6.0);
        actions.copied_code = draw_login_actions(
            ui,
            login_state,
            true,
            &mut actions.start_login,
            &mut actions.cancel_login,
        );
    }
    actions
}

/// Sección desplegable «Opciones avanzadas» cuando hay un Client ID incluido.
/// Devuelve `(mode_changed, paste_clicked)`.
fn draw_advanced_client_id(
    ui: &mut egui::Ui,
    use_custom: &mut bool,
    client_id_input: &mut String,
    in_progress: bool,
) -> (bool, bool) {
    let mut mode_changed = false;
    let mut paste = false;
    let collapsing = egui::CollapsingHeader::new("Opciones avanzadas")
        .id_salt("account_advanced_client_id")
        .default_open(false)
        .show(ui, |ui| {
            mode_changed = ui
                .add_enabled(
                    !in_progress,
                    egui::Checkbox::new(use_custom, "Usar mi propio Client ID"),
                )
                .changed();
            ui.add_space(4.0);
            ui.indent("custom_client_id_indent", |ui| {
                paste =
                    draw_custom_client_id_input(ui, client_id_input, !in_progress && *use_custom);
            });
        });
    if collapsing.body_returned.is_none() && *use_custom {
        ui.label(widgets::dim("Usando tu propio Client ID").size(11.5));
    }
    (mode_changed, paste)
}

/// Campo de Client ID propio e instrucciones de registro en `dev.twitch.tv`.
/// Devuelve `true` si el usuario pulsó «Pegar».
fn draw_custom_client_id_input(
    ui: &mut egui::Ui,
    client_id_input: &mut String,
    enabled: bool,
) -> bool {
    let mut paste = false;
    ui.add_enabled_ui(enabled, |ui| {
        ui.label("Para usar la API oficial necesitas un Client ID propio (gratis, 2 minutos):");
        ui.label(widgets::dim(
            "1. Entra en dev.twitch.tv/console y pulsa «Register Your Application».",
        ));
        ui.label(widgets::dim(
            "2. Nombre: el que quieras · OAuth Redirect URL: http://localhost · Categoría: Application Integration · Client Type: Public.",
        ));
        ui.label(widgets::dim("3. Copia el «Client ID» y pégalo aquí."));
        if ui.link("Abrir dev.twitch.tv/console").clicked() {
            let _ = open::that("https://dev.twitch.tv/console/apps/create");
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label("Client ID:");
            let field = ui.add(
                egui::TextEdit::singleline(client_id_input)
                    .desired_width(300.0)
                    .hint_text("Ctrl+V o botón «Pegar»"),
            );
            paste = ui
                .button("Pegar")
                .on_hover_text("Pega lo que copiaste de dev.twitch.tv")
                .clicked();
            if enabled {
                field.context_menu(|ui| {
                    if ui.button("Pegar").clicked() {
                        paste = true;
                        ui.close();
                    }
                });
            }
        });
    });
    paste
}

fn draw_login_actions(
    ui: &mut egui::Ui,
    login_state: &LoginState,
    show_login_button: bool,
    start_login: &mut bool,
    cancel: &mut bool,
) -> Option<bool> {
    let mut copied = None;
    match login_state {
        LoginState::Idle | LoginState::Failed(_) => {
            if let LoginState::Failed(e) = login_state {
                ui.label(RichText::new(e).color(style::WARN));
            }
            if show_login_button
                && ui
                    .add(widgets::accent_button("Iniciar sesión con Twitch"))
                    .clicked()
            {
                *start_login = true;
            }
        }
        LoginState::Requesting => {
            ui.horizontal(|ui| {
                widgets::loading(ui);
                ui.label("Contactando con Twitch…");
                if ui.button("Cancelar").clicked() {
                    *cancel = true;
                }
            });
        }
        LoginState::Waiting(code) => {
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
                    copied = Some(super::clipboard::copy_text(ui.ctx(), &code.user_code));
                }
                if ui.button("Cancelar").clicked() {
                    *cancel = true;
                }
                widgets::loading(ui);
                ui.label(widgets::dim("Esperando la autorización…"));
            });
        }
    }
    copied
}

fn draw_moderation_checkbox(
    ui: &mut egui::Ui,
    enabled: &mut bool,
    in_progress: bool,
) -> egui::Response {
    let resp = ui.add_enabled(
        !in_progress,
        egui::Checkbox::new(enabled, "Herramientas de moderación"),
    );
    ui.label(
        widgets::dim(
            "Pide permisos para banear, borrar mensajes y cambiar los modos del chat. \
             Solo sirven en tu canal y donde seas moderador.",
        )
        .size(11.0),
    );
    resp
}

/// Casilla «Activado» y, sólo con ella, el deslizador de minutos. Devuelve si algo cambió.
fn rewind_controls(ui: &mut egui::Ui, cfg: &mut Config) -> bool {
    ui.horizontal(|ui| {
        let mut changed = ui
            .checkbox(&mut cfg.rewind_enabled, "Activado")
            .on_hover_text(REWIND_HELP)
            .changed();
        ui.add_enabled_ui(cfg.rewind_enabled, |ui| {
            let minutes = egui::Slider::new(&mut cfg.rewind_minutes, 1..=30).suffix(" min");
            changed |= widgets::slider(ui, minutes)
                .on_hover_text(REWIND_HELP)
                .on_disabled_hover_text(REWIND_HELP)
                .changed();
        });
        changed
    })
    .inner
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
    use crate::app::tests::run_ui_once;

    fn click_at(
        ctx: &egui::Context,
        pos: egui::Pos2,
        enabled: &mut bool,
        in_progress: bool,
    ) -> (bool, bool) {
        let mut widget_enabled = false;
        let mut changed = false;
        for pressed in [true, false] {
            let mut input = egui::RawInput::default();
            input.events.push(egui::Event::PointerMoved(pos));
            input.events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            run_ui_once(ctx, input, |ui| {
                let resp = draw_moderation_checkbox(ui, enabled, in_progress);
                widget_enabled = resp.enabled();
                changed |= resp.changed();
            });
        }
        (widget_enabled, changed)
    }

    #[test]
    fn moderation_checkbox_is_disabled_while_login_in_progress() {
        let ctx = egui::Context::default();
        let mut enabled = false;
        let mut rect = egui::Rect::NOTHING;
        let mut widget_enabled = true;

        run_ui_once(&ctx, egui::RawInput::default(), |ui| {
            let resp = draw_moderation_checkbox(ui, &mut enabled, true);
            rect = resp.rect;
            widget_enabled = resp.enabled();
        });
        assert!(
            !widget_enabled,
            "con un inicio de sesión en curso la casilla debe quedar deshabilitada"
        );

        let (still_enabled, changed) = click_at(&ctx, rect.center(), &mut enabled, true);
        assert!(!still_enabled);
        assert!(!changed);
        assert!(
            !enabled,
            "pulsar la casilla deshabilitada no debe cambiar el estado"
        );

        // Al terminar el flujo, la casilla vuelve a habilitarse y responde al clic.
        run_ui_once(&ctx, egui::RawInput::default(), |ui| {
            let resp = draw_moderation_checkbox(ui, &mut enabled, false);
            rect = resp.rect;
            widget_enabled = resp.enabled();
        });
        assert!(widget_enabled);

        let (now_enabled, changed) = click_at(&ctx, rect.center(), &mut enabled, false);
        assert!(now_enabled);
        assert!(changed);
        assert!(enabled);
    }

    #[test]
    fn advanced_client_id_is_collapsed_by_default_and_shows_custom_note() {
        let ctx = egui::Context::default();
        let mut use_custom = true;
        let mut input = "customclientidtest0123456789ab".to_string();
        let mut mod_enabled = false;
        let mut text_seen = Vec::new();

        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            draw_disconnected_account(
                ui,
                true,
                &LoginState::Idle,
                &mut use_custom,
                &mut input,
                &mut mod_enabled,
                false,
            );
        });
        output.textures_delta.clear();
        for shape in &output.shapes {
            if let egui::epaint::Shape::Text(t) = &shape.shape {
                text_seen.push(t.galley.text().to_string());
            }
        }
        let joined = text_seen.join("\n");
        assert!(joined.contains("Iniciar sesión con Twitch"));
        assert!(joined.contains(
            "Entras con tu usuario y contraseña en la web de Twitch; Purpura nunca los ve."
        ));
        assert!(joined.contains("Opciones avanzadas"));
        assert!(joined.contains("Usando tu propio Client ID"));
        assert!(
            !joined.contains("Usar mi propio Client ID"),
            "la sección avanzada debe empezar plegada"
        );
    }

    fn find_text_center(shapes: &[egui::epaint::ClippedShape], needle: &str) -> egui::Pos2 {
        for clipped in shapes {
            if let egui::epaint::Shape::Text(text) = &clipped.shape
                && text.galley.text() == needle
            {
                return text.visual_bounding_rect().center();
            }
        }
        panic!("no se encontró el texto «{needle}» en la UI");
    }

    fn click_pos(ctx: &egui::Context, pos: egui::Pos2, mut draw: impl FnMut(&mut egui::Ui)) {
        for pressed in [true, false] {
            let mut raw = egui::RawInput::default();
            raw.events.push(egui::Event::PointerMoved(pos));
            raw.events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            run_ui_once(ctx, raw, &mut draw);
        }
    }

    #[test]
    fn custom_client_id_controls_are_disabled_while_login_in_progress() {
        let ctx = egui::Context::default();
        style::set_motion(&ctx, false);
        let mut use_custom = false;
        let mut input = String::new();
        let mut mode_changed = false;
        let mut paste_clicked = false;

        // 1. Abrimos «Opciones avanzadas» pulsando la cabecera real.
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            draw_advanced_client_id(ui, &mut use_custom, &mut input, true);
        });
        out.textures_delta.clear();
        let header_pos = find_text_center(&out.shapes, "Opciones avanzadas");
        click_pos(&ctx, header_pos, |ui| {
            draw_advanced_client_id(ui, &mut use_custom, &mut input, true);
        });

        let mut expanded = ctx.run_ui(egui::RawInput::default(), |ui| {
            draw_advanced_client_id(ui, &mut use_custom, &mut input, true);
        });
        expanded.textures_delta.clear();
        let checkbox_pos = find_text_center(&expanded.shapes, "Usar mi propio Client ID");
        let paste_pos = find_text_center(&expanded.shapes, "Pegar");

        // 2. Con in_progress = true, pulsar el checkbox o «Pegar» no surte efecto.
        click_pos(&ctx, checkbox_pos, |ui| {
            let (m, p) = draw_advanced_client_id(ui, &mut use_custom, &mut input, true);
            mode_changed |= m;
            paste_clicked |= p;
        });
        click_pos(&ctx, paste_pos, |ui| {
            let (m, p) = draw_advanced_client_id(ui, &mut use_custom, &mut input, true);
            mode_changed |= m;
            paste_clicked |= p;
        });
        assert!(!use_custom);
        assert!(!mode_changed);
        assert!(!paste_clicked);

        // 3. Con in_progress = false, sí permite activar el modo propio y pulsar «Pegar».
        run_ui_once(&ctx, egui::RawInput::default(), |ui| {
            draw_advanced_client_id(ui, &mut use_custom, &mut input, false);
        });
        click_pos(&ctx, checkbox_pos, |ui| {
            let (m, _) = draw_advanced_client_id(ui, &mut use_custom, &mut input, false);
            mode_changed |= m;
        });
        assert!(use_custom);
        assert!(mode_changed);

        run_ui_once(&ctx, egui::RawInput::default(), |ui| {
            draw_advanced_client_id(ui, &mut use_custom, &mut input, false);
        });
        click_pos(&ctx, paste_pos, |ui| {
            let (_, p) = draw_advanced_client_id(ui, &mut use_custom, &mut input, false);
            paste_clicked |= p;
        });
        assert!(paste_clicked);
    }
}
