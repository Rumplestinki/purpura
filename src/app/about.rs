//! Sección «Acerca de» del canal: bajo el vídeo (botón ℹ o tecla I) y en la página del
//! canal. Son unas pocas peticiones pequeñas al abrirla y texto estático: no anima nada ni
//! obliga a repintar.

use eframe::egui::{self, RichText};

use super::{App, Event, Loadable, style, widgets};
use crate::channel_about::{self, ChannelAbout, Upcoming};
use crate::reminders::{self, Reminder};
use crate::{helix, streamlink};

/// Ancho a partir del cual el horario va en una columna a la derecha.
const TWO_COLUMNS_W: f32 = 720.0;
const SCHEDULE_COL_W: f32 = 290.0;
const COLUMN_GAP: f32 = 14.0;
/// Cada cuánto se revisan los recordatorios.
const REMINDER_CHECK: std::time::Duration = std::time::Duration::from_secs(15);

impl App {
    pub(super) fn toggle_about(&mut self) {
        self.cfg.about_open = !self.cfg.about_open;
        self.mark_dirty();
    }

    /// Pide los datos del canal una vez por sesión (o de nuevo tras un fallo).
    fn ensure_about(&mut self, login: &str) {
        if login.is_empty() || !self.logged_in() || self.about.contains_key(login) {
            return;
        }
        self.about.insert(login.to_string(), Loadable::Loading);
        let (b, h, login) = (self.bridge.clone(), self.helix.clone(), login.to_string());
        self.bridge.spawn(async move {
            let result = channel_about::fetch(&h, &login)
                .await
                .map_err(|e| format!("{e:#}"));
            b.send(Event::About(login, result));
        });
    }

    pub(super) fn about_loaded(&mut self, login: String, result: Result<ChannelAbout, String>) {
        self.about.insert(
            login,
            match result {
                Ok(d) => Loadable::Ready(d),
                Err(e) => Loadable::Failed(e),
            },
        );
    }

    /// Contenido de la sección para `login`, sin desplazamiento propio.
    pub(super) fn draw_about(&mut self, ui: &mut egui::Ui, login: &str) {
        if !self.logged_in() {
            ui.label(widgets::dim(
                "Inicia sesión para ver la información del canal.",
            ));
            return;
        }
        self.ensure_about(login);
        let mut toggled = None;
        match self.about.get(login) {
            Some(Loadable::Ready(d)) => toggled = about_body(ui, d, login, &self.cfg.reminders),
            Some(Loadable::Failed(e)) => {
                ui.label(RichText::new(format!("No se pudo cargar: {e}")).color(style::WARN));
                if ui.button("Reintentar").clicked() {
                    self.about.remove(login);
                }
            }
            _ => {
                ui.horizontal(|ui| {
                    widgets::loading(ui);
                    ui.label(widgets::dim("Cargando la información del canal…"));
                });
            }
        }
        if let Some(r) = toggled {
            let when = r.display.clone();
            let on = reminders::toggle(&mut self.cfg.reminders, r);
            self.mark_dirty();
            self.notice(if on {
                format!("Te avisaré cuando empiece el directo de {when}.")
            } else {
                "Recordatorio quitado.".to_string()
            });
        }
    }

    /// Muestra los recordatorios a los que les ha llegado la hora.
    pub(super) fn reminders_tick(&mut self) {
        if self.cfg.reminders.is_empty()
            || self
                .last_reminder_check
                .is_some_and(|t| t.elapsed() < REMINDER_CHECK)
        {
            return;
        }
        self.last_reminder_check = Some(std::time::Instant::now());
        let (due, keep) = reminders::split_due(&self.cfg.reminders, chrono::Utc::now());
        if keep.len() == self.cfg.reminders.len() {
            return;
        }
        self.cfg.reminders = keep;
        self.mark_dirty();
        for r in due {
            let image = self
                .avatars
                .get(&r.login)
                .map(|url| crate::images::disk_path(url));
            crate::notify::show(crate::notify::Note {
                title: format!("{} empieza ahora", r.display),
                body: if r.title.is_empty() {
                    "Directo programado. Pulsa para verlo.".into()
                } else {
                    r.title.clone()
                },
                action: Some(crate::notify::Action::OpenLive(r.login).encode()),
                image,
            });
        }
    }

    /// Versión bajo el vídeo: con su propio desplazamiento.
    pub(super) fn draw_about_strip(&mut self, ui: &mut egui::Ui, login: &str) {
        egui::ScrollArea::vertical()
            .id_salt("about_strip")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                self.draw_about(ui, login);
            });
    }
}

/// Dibuja la sección; devuelve el recordatorio que se ha pulsado (para ponerlo o quitarlo).
fn about_body(
    ui: &mut egui::Ui,
    d: &ChannelAbout,
    login: &str,
    reminders: &[Reminder],
) -> Option<Reminder> {
    if ui.available_width() < TWO_COLUMNS_W {
        about_main(ui, d);
        ui.add_space(12.0);
        return about_schedule(ui, d, login, reminders);
    }
    let mut toggled = None;
    // Separador dibujado a la altura del contenido: `ui.separator()` en una fila ocuparía
    // todo el alto disponible (dentro de un desplazamiento, la página entera).
    ui.horizontal_top(|ui| {
        let main_w = ui.available_width() - SCHEDULE_COL_W - 2.0 * COLUMN_GAP;
        let left = ui
            .vertical(|ui| {
                ui.set_width(main_w);
                about_main(ui, d);
            })
            .response
            .rect;
        ui.add_space(COLUMN_GAP);
        let line_x = ui.cursor().left();
        ui.add_space(COLUMN_GAP);
        let right = ui
            .vertical(|ui| {
                ui.set_width(SCHEDULE_COL_W);
                toggled = about_schedule(ui, d, login, reminders);
            })
            .response
            .rect;
        ui.painter().vline(
            line_x,
            left.top()..=left.bottom().max(right.bottom()),
            egui::Stroke::new(1.0, style::border()),
        );
    });
    toggled
}

/// Nombre, datos del canal, biografía, enlaces y etiquetas.
fn about_main(ui: &mut egui::Ui, d: &ChannelAbout) {
    ui.label(widgets::heading(
        format!("Acerca de {}", d.user.display_name),
        15.0,
    ));
    ui.add_space(2.0);
    ui.horizontal_wrapped(|ui| {
        if let Some(n) = d.followers {
            ui.label(
                RichText::new(format!(
                    "👥\u{FE0E} {} seguidores",
                    helix::compact_number(n)
                ))
                .family(style::bold())
                .color(style::TEXT),
            );
        }
        if let Some(kind) = channel_about::broadcaster_label(&d.user.broadcaster_type) {
            widgets::tag(ui, kind, egui::Color32::WHITE, style::accent_dim());
        }
        let facts = [
            channel_about::since_label(&d.user.created_at),
            Some(channel_about::language_name(&d.info.broadcaster_language))
                .filter(|l| !l.is_empty())
                .map(|l| format!("🌐\u{FE0E} {l}")),
            d.team.as_ref().map(|t| format!("Equipo: {t}")),
        ];
        for fact in facts.into_iter().flatten() {
            ui.label(widgets::dim(fact).size(12.5));
        }
    });
    ui.add_space(4.0);
    if d.user.description.trim().is_empty() {
        ui.label(widgets::faint("Este canal no tiene descripción.").size(12.5));
    } else {
        ui.add(egui::Label::new(RichText::new(&d.user.description).color(style::TEXT)).wrap());
    }
    if !d.links.is_empty() {
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            for link in &d.links {
                let r = ui
                    .button(format!("↗ {}", link.label))
                    .on_hover_text(&link.url);
                if r.clicked() {
                    let _ = open::that(&link.url);
                }
            }
        });
    }
    if !d.info.tags.is_empty() {
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            for tag in &d.info.tags {
                widgets::tag(ui, tag, style::TEXT_DIM, style::panel_hi());
            }
        });
    }
    if !d.info.content_classification_labels.is_empty() {
        let labels: Vec<&str> = d
            .info
            .content_classification_labels
            .iter()
            .map(|l| channel_about::content_label(l))
            .collect();
        ui.add_space(4.0);
        ui.label(
            widgets::faint(format!("⚠ Avisos de contenido: {}", labels.join(", "))).size(12.0),
        );
    }
}

/// Próximos directos y el enlace a los paneles, que sólo están en la web de Twitch.
fn about_schedule(
    ui: &mut egui::Ui,
    d: &ChannelAbout,
    login: &str,
    reminders: &[Reminder],
) -> Option<Reminder> {
    let mut toggled = None;
    let now = chrono::Utc::now();
    ui.label(widgets::heading("Próximos directos", 14.0));
    ui.add_space(2.0);
    if let Some((from, to)) = &d.vacation {
        ui.label(RichText::new(format!("🏖 De vacaciones del {from} al {to}")).color(style::WARN));
    }
    if d.schedule.is_empty() {
        ui.label(widgets::faint("No ha publicado horario.").size(12.5));
    }
    for s in &d.schedule {
        ui.horizontal_wrapped(|ui| {
            let when = RichText::new(&s.when)
                .family(style::bold())
                .size(12.5)
                .color(style::accent_soft());
            ui.label(if s.canceled {
                when.strikethrough()
            } else {
                when
            });
            if s.canceled {
                widgets::tag(ui, "CANCELADO", style::TEXT, style::panel_hi());
            } else if is_future(s, now) {
                let set = reminders.iter().any(|r| r.matches(login, &s.start));
                let text = if set {
                    "🔔\u{FE0E} Te avisaré"
                } else {
                    "🔔\u{FE0E} Avisarme"
                };
                let hint = if set {
                    "Pulsa para quitar el recordatorio"
                } else {
                    "Aviso de Windows cuando empiece (con Purpura abierta o en la bandeja)"
                };
                if ui
                    .add(egui::Button::selectable(
                        set,
                        RichText::new(text).size(11.5),
                    ))
                    .on_hover_text(hint)
                    .clicked()
                {
                    toggled = Some(Reminder {
                        login: login.to_string(),
                        display: d.user.display_name.clone(),
                        start: s.start.clone(),
                        title: s.title.clone(),
                    });
                }
            }
            let what = match (s.title.is_empty(), s.category.is_empty()) {
                (false, false) => format!("{} · {}", s.title, s.category),
                (false, true) => s.title.clone(),
                (true, false) => s.category.clone(),
                (true, true) => String::new(),
            };
            if !what.is_empty() {
                ui.label(widgets::dim(what).size(12.5));
            }
        });
    }
    ui.add_space(8.0);
    if ui
        .button("Paneles en Twitch ↗")
        .on_hover_text("Los paneles con imágenes sólo están en la web de Twitch")
        .clicked()
    {
        let _ = open::that(format!("{}/about", streamlink::channel_url(login)));
    }
    toggled
}

fn is_future(s: &Upcoming, now: chrono::DateTime<chrono::Utc>) -> bool {
    chrono::DateTime::parse_from_rfc3339(&s.start).is_ok_and(|t| t > now)
}
