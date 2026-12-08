//! Vista de las secciones adicionales de «Siguiendo»: vídeos recientes, recomendaciones y próximos directos.

use std::collections::HashSet;
use std::time::Instant;

use chrono::Local;
use eframe::egui::{self, RichText};

use super::following_extra::{
    MAX_RECENT_VIDEOS, MAX_SCHEDULE_ROWS, format_schedule_when, format_video_date,
};
use super::widgets::{self, CardClick, CardData};
use super::{App, Loadable, Page, feeds, home, style};
use crate::helix;
use crate::images::ImgKind;

/// Caché de identificadores seguidos para filtrar «Directos populares en tu idioma» sin reasignar por fotograma.
#[derive(Default)]
pub(super) struct FollowedIdsCache {
    followed_ver: u64,
    live_ver: u64,
    initialized: bool,
    ids: HashSet<String>,
}

impl FollowedIdsCache {
    fn ids(
        &mut self,
        followed_ver: u64,
        live_ver: u64,
        followed: &[helix::FollowedChannel],
        followed_live: &[helix::Stream],
    ) -> &HashSet<String> {
        if !self.initialized || self.followed_ver != followed_ver || self.live_ver != live_ver {
            self.ids = home::collect_followed_ids(followed, followed_live);
            self.followed_ver = followed_ver;
            self.live_ver = live_ver;
            self.initialized = true;
        }
        &self.ids
    }
}

fn video_thumbnail_url(v: &helix::Video) -> String {
    if v.thumbnail_url.is_empty() || v.thumbnail_url.contains("404_processing") {
        String::new()
    } else {
        v.thumbnail(440, 248)
    }
}

impl App {
    pub(super) fn waiting_for_followed(&self) -> bool {
        self.followed_polled.is_none()
            || (self.followed_ver == 0
                && self.followed_live_ver == 0
                && self.followed_error.is_none())
    }

    pub(super) fn draw_following_extra(&mut self, ui: &mut egui::Ui) {
        ui.add_space(18.0);
        self.draw_following_videos_section(ui);
        ui.add_space(18.0);
        self.draw_following_recommended_section(ui);
        ui.add_space(18.0);
        self.draw_following_schedule_section(ui);
        ui.add_space(12.0);
    }

    fn draw_following_videos_section(&mut self, ui: &mut egui::Ui) {
        let waiting_followed = self.waiting_for_followed();
        let now_local = Local::now().date_naive();
        let mut refresh_clicked = false;
        let mut open_vod: Option<helix::Video> = None;

        let resp = ui
            .vertical(|ui| {
                let (refresh, _) = home::section_header(
                    ui,
                    "Vídeos recientes",
                    (!waiting_followed).then_some("Actualizar vídeos recientes"),
                    false,
                );
                refresh_clicked = refresh;
                if waiting_followed {
                    widgets::loading(ui);
                    return;
                }
                match &self.following_extra.videos {
                    Loadable::Idle => {
                        ui.label(widgets::dim("Cargando vídeos recientes…"));
                    }
                    Loadable::Loading => {
                        widgets::loading(ui);
                    }
                    Loadable::Failed(e) => {
                        if home::retry_error(ui, e) {
                            refresh_clicked = true;
                        }
                    }
                    Loadable::Ready(list) if list.is_empty() => {
                        let msg = if self.followed.is_empty() && self.followed_live.is_empty() {
                            "Sigue algún canal para ver sus vídeos recientes."
                        } else {
                            "No hay vídeos recientes disponibles de tus canales elegidos."
                        };
                        ui.label(widgets::dim(msg));
                    }
                    Loadable::Ready(list) => {
                        widgets::expandable_grid(
                            ui,
                            260.0,
                            list.len(),
                            MAX_RECENT_VIDEOS,
                            &mut self.following_extra.videos_expanded,
                            |ui, i, w| {
                                let v = &list[i];
                                let thumb = video_thumbnail_url(v);
                                let channel = if v.user_name.is_empty() {
                                    v.user_login.as_str()
                                } else {
                                    v.user_name.as_str()
                                };
                                let date = format_video_date(&v.created_at, now_local);
                                let pos = self.cfg.vod_positions.get(&v.id).copied();
                                let line2 = match (date.is_empty(), pos) {
                                    (false, Some(p)) => {
                                        format!("{date} · Continuar en {}", widgets::clock(p))
                                    }
                                    (true, Some(p)) => {
                                        format!("Continuar en {}", widgets::clock(p))
                                    }
                                    (_, None) => date,
                                };
                                let progress = pos
                                    .zip(helix::parse_duration(&v.duration))
                                    .map(|(p, total)| (p / total).clamp(0.0, 1.0) as f32);
                                let d = CardData {
                                    thumb: &thumb,
                                    kind: ImgKind::Thumbnail,
                                    title: &v.title,
                                    line1: channel,
                                    line2: &line2,
                                    badge: None,
                                    corner: (!v.duration.is_empty()).then(|| v.duration.clone()),
                                    live: false,
                                    avatar: None,
                                    progress,
                                    favorite: false,
                                };
                                if let CardClick::Open = widgets::card(ui, &mut self.images, w, &d)
                                {
                                    open_vod = Some(v.clone());
                                }
                            },
                        );
                    }
                }
            })
            .response;

        let visible = ui.is_rect_visible(resp.rect);
        self.following_extra.videos_visible = visible;
        if let Some(v) = open_vod {
            self.open_vod(&v);
        } else if refresh_clicked {
            self.load_recent_videos(true);
        } else if visible && !waiting_followed {
            let was_idle = matches!(self.following_extra.videos, Loadable::Idle);
            self.load_recent_videos(false);
            if was_idle && matches!(self.following_extra.videos, Loadable::Loading) {
                ui.ctx().request_repaint();
            }
        }
    }

    fn draw_following_recommended_section(&mut self, ui: &mut egui::Ui) {
        let waiting_followed = self.followed_polled.is_none()
            || (self.followed_live_ver == 0 && self.followed_error.is_none());
        let has_live_categories =
            !waiting_followed && !home::top_followed_categories(&self.followed_live).is_empty();
        let now = Instant::now();
        let mut refresh_clicked = false;
        let mut action = home::StreamSectionAction::None;

        let resp = ui
            .vertical(|ui| {
                if waiting_followed {
                    home::section_header(
                        ui,
                        "Canales en directo que podrían gustarte",
                        None,
                        false,
                    );
                    widgets::loading(ui);
                    return;
                }
                if has_live_categories {
                    let (refresh, _) = home::section_header(
                        ui,
                        "Canales en directo que podrían gustarte",
                        Some("Actualizar recomendaciones"),
                        false,
                    );
                    refresh_clicked = refresh;
                    action = home::draw_stream_section(
                        ui,
                        &mut self.images,
                        &self.avatars,
                        Some(&self.home.recommended),
                        &mut self.following_extra.recommended_expanded,
                        "No encontramos directos nuevos en tus categorías ahora mismo.",
                    );
                } else {
                    let (refresh, _) = home::section_header(
                        ui,
                        "Directos populares en tu idioma",
                        Some("Actualizar directos"),
                        false,
                    );
                    refresh_clicked = refresh;
                    let key = feeds::streams_cache_key(None, self.cfg.explore_language.as_deref());
                    let empty_msg = if self.cfg.explore_language.is_some() {
                        "No hay directos en este idioma ahora mismo."
                    } else {
                        "No hay directos populares disponibles ahora mismo."
                    };
                    action = match self.streams.get(&key) {
                        Some(Loadable::Ready(list)) => {
                            let followed_ids = self.following_extra.followed_ids_cache.ids(
                                self.followed_ver,
                                self.followed_live_ver,
                                &self.followed,
                                &self.followed_live,
                            );
                            let mut indices = [0usize; home::MAX_SECTION_CARDS];
                            let mut count = 0usize;
                            for (i, s) in list.iter().enumerate() {
                                if !followed_ids.contains(&s.user_id) {
                                    indices[count] = i;
                                    count += 1;
                                    if count == home::MAX_SECTION_CARDS {
                                        break;
                                    }
                                }
                            }
                            home::draw_stream_by_index(
                                ui,
                                &mut self.images,
                                &self.avatars,
                                count,
                                &mut self.following_extra.recommended_expanded,
                                empty_msg,
                                |i| &list[indices[i]],
                            )
                        }
                        Some(Loadable::Failed(e)) => {
                            if home::retry_error(ui, e) {
                                home::StreamSectionAction::Retry
                            } else {
                                home::StreamSectionAction::None
                            }
                        }
                        Some(Loadable::Loading | Loadable::Idle) | None => {
                            widgets::loading(ui);
                            home::StreamSectionAction::None
                        }
                    };
                }
            })
            .response;

        let visible = ui.is_rect_visible(resp.rect);
        self.following_extra.recommended_visible = visible;
        if refresh_clicked {
            if has_live_categories {
                self.reload_home_recommendations();
            } else {
                let lang = self.cfg.explore_language.clone();
                let key = feeds::streams_cache_key(None, lang.as_deref());
                self.load_streams(key, None, lang);
            }
        } else if visible && !waiting_followed {
            if has_live_categories {
                self.ensure_home_recommendations_loaded(now);
            } else {
                self.ensure_streams_loaded(None, now);
            }
        }
        self.apply_stream_section_action(action, |app| {
            if has_live_categories {
                app.reload_home_recommendations();
            } else {
                let lang = app.cfg.explore_language.clone();
                let key = feeds::streams_cache_key(None, lang.as_deref());
                app.load_streams(key, None, lang);
            }
        });
    }

    fn draw_following_schedule_section(&mut self, ui: &mut egui::Ui) {
        let waiting_followed = self.waiting_for_followed();
        let now_local = Local::now().date_naive();
        let mut refresh_clicked = false;
        let mut open_channel: Option<String> = None;

        let resp = ui
            .vertical(|ui| {
                let (refresh, _) = home::section_header(
                    ui,
                    "Próximos directos",
                    (!waiting_followed).then_some("Actualizar horarios"),
                    false,
                );
                refresh_clicked = refresh;
                if waiting_followed {
                    widgets::loading(ui);
                    return;
                }
                match &self.following_extra.schedule {
                    Loadable::Idle => {
                        ui.label(widgets::dim("Cargando próximos directos…"));
                    }
                    Loadable::Loading => {
                        widgets::loading(ui);
                    }
                    Loadable::Failed(e) => {
                        if home::retry_error(ui, e) {
                            refresh_clicked = true;
                        }
                    }
                    Loadable::Ready(items) if items.is_empty() => {
                        ui.label(widgets::dim(
                            "No hay directos programados en los próximos 7 días.",
                        ));
                    }
                    Loadable::Ready(items) => {
                        for item in items.iter().take(MAX_SCHEDULE_ROWS) {
                            let avatar_url = self
                                .avatars
                                .get(&item.broadcaster_id)
                                .or_else(|| self.avatars.get(&item.login.to_lowercase()))
                                .map(String::as_str)
                                .unwrap_or("");
                            let when = format_schedule_when(item.start, now_local);
                            let frame = egui::Frame::new()
                                .fill(style::surface())
                                .stroke(egui::Stroke::new(1.0, style::border()))
                                .corner_radius(style::R_CARD)
                                .inner_margin(egui::Margin::symmetric(12, 8))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    let avail = ui.available_width();
                                    let time_col_w = 128.0_f32.min((avail * 0.32).max(90.0));
                                    let middle_w = (avail - 34.0 - time_col_w - 20.0).max(80.0);
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 10.0;
                                        if widgets::avatar(
                                            ui,
                                            &mut self.images,
                                            avatar_url,
                                            &item.display_name,
                                            34.0,
                                        )
                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                        .clicked()
                                        {
                                            open_channel = Some(item.login.clone());
                                        }
                                        ui.vertical(|ui| {
                                            ui.set_width(middle_w);
                                            ui.spacing_mut().item_spacing.y = 2.0;
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing.x = 8.0;
                                                let channel_btn = ui
                                                    .add(
                                                        egui::Button::new(
                                                            RichText::new(&item.display_name)
                                                                .family(style::bold())
                                                                .size(13.5)
                                                                .color(style::TEXT),
                                                        )
                                                        .frame(false),
                                                    )
                                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                                    .on_hover_text("Abrir página del canal");
                                                if channel_btn.hovered() {
                                                    let rect = channel_btn.rect;
                                                    ui.painter().hline(
                                                        rect.x_range(),
                                                        rect.bottom(),
                                                        egui::Stroke::new(
                                                            1.0,
                                                            style::accent_soft(),
                                                        ),
                                                    );
                                                }
                                                if channel_btn.clicked() {
                                                    open_channel = Some(item.login.clone());
                                                }
                                                if !item.category.is_empty() {
                                                    widgets::tag(
                                                        ui,
                                                        &item.category,
                                                        style::TEXT_DIM,
                                                        style::panel_hi(),
                                                    );
                                                }
                                            });
                                            let title = if item.title.is_empty() {
                                                "Directo programado"
                                            } else {
                                                item.title.as_str()
                                            };
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(title)
                                                        .size(13.0)
                                                        .color(style::TEXT_DIM),
                                                )
                                                .truncate(),
                                            );
                                        });
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.label(
                                                    RichText::new(when)
                                                        .family(style::bold())
                                                        .size(12.5)
                                                        .color(style::accent_soft()),
                                                );
                                            },
                                        );
                                    });
                                });
                            let _ = frame;
                            ui.add_space(6.0);
                        }
                    }
                }
            })
            .response;

        let visible = ui.is_rect_visible(resp.rect);
        self.following_extra.schedule_visible = visible;
        if let Some(login) = open_channel {
            self.navigate(Page::Channel(login));
        } else if refresh_clicked {
            self.load_schedule(true);
        } else if visible && !waiting_followed {
            let was_idle = matches!(self.following_extra.schedule, Loadable::Idle);
            self.load_schedule(false);
            if was_idle && matches!(self.following_extra.schedule, Loadable::Loading) {
                ui.ctx().request_repaint();
            }
        }
    }
}
