//! Tarjetas de aviso de Twitch (`USERNOTICE`: suscripciones, regalos, raids y anuncios).

use eframe::egui::{self, Color32, RichText};

use super::chat_view::{LineAction, draw_badges, draw_clickable_author, draw_tokens};
use super::{BadgeMap, style, widgets};
use crate::chat::{ChatLine, ChatNotice};
use crate::chat_notice::format_thousands_es;
use crate::images::ImageCache;

/// Aspecto visual de una tarjeta de aviso de Twitch (icono y color de acento).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NoticeVisual {
    icon: &'static str,
    accent: Color32,
}

fn notice_visual(notice: &ChatNotice) -> NoticeVisual {
    let icon = match notice {
        ChatNotice::Sub { .. }
        | ChatNotice::Resub { .. }
        | ChatNotice::GiftPaidUpgrade { .. }
        | ChatNotice::PrimePaidUpgrade { .. } => "👑\u{FE0E}",
        ChatNotice::SubGift { .. }
        | ChatNotice::SubMysteryGift { .. }
        | ChatNotice::PayForward { .. }
        | ChatNotice::RewardGift { .. } => "🎁\u{FE0E}",
        ChatNotice::Raid { .. } | ChatNotice::Unraid => "⚡\u{FE0E}",
        ChatNotice::Announcement { .. } => "📣\u{FE0E}",
        ChatNotice::WatchStreak { .. } => "🔥\u{FE0E}",
        ChatNotice::BitsBadgeTier { .. } => "💎\u{FE0E}",
        ChatNotice::NewChatter => "👋\u{FE0E}",
        ChatNotice::CharityDonation { .. } => "💜\u{FE0E}",
        ChatNotice::Unknown { .. } => "",
    };
    let accent = match notice {
        ChatNotice::Announcement { color } => announcement_accent(color.as_deref()),
        _ => style::accent(),
    };
    NoticeVisual { icon, accent }
}

fn announcement_accent(color: Option<&str>) -> Color32 {
    match color {
        Some("BLUE") => Color32::from_rgb(59, 130, 246),
        Some("GREEN") => Color32::from_rgb(34, 197, 94),
        Some("ORANGE") => Color32::from_rgb(249, 115, 22),
        Some("PURPLE") => Color32::from_rgb(139, 92, 246),
        _ => style::accent(),
    }
}

/// Tiñe suavemente la superficie del tema con `accent` (`amount` en 0..1).
fn tint_surface(accent: Color32, amount: f32) -> Color32 {
    let base = style::surface();
    let mix = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * amount).round() as u8;
    Color32::from_rgb(
        mix(base.r(), accent.r()),
        mix(base.g(), accent.g()),
        mix(base.b(), accent.b()),
    )
}

pub(super) struct NoticeRenderCtx<'a> {
    pub font: f32,
    pub show_timestamps: bool,
    pub show_badges: bool,
    pub tag: Option<&'a str>,
    pub channel_badges: Option<&'a BadgeMap>,
    pub global_badges: &'a BadgeMap,
}

/// Dibuja una tarjeta de aviso de Twitch (`USERNOTICE`) con borde izquierdo de acento,
/// fondo tintado suave, icono, texto precalculado en español y mensaje opcional dentro.
pub(super) fn draw_notice_card(
    ui: &mut egui::Ui,
    line: &ChatLine,
    notice: &ChatNotice,
    ctx: &NoticeRenderCtx<'_>,
    images: &mut ImageCache,
) -> LineAction {
    let mut action = LineAction::None;
    let vis = notice_visual(notice);
    let author_color = line
        .color
        .map(style::readable)
        .unwrap_or_else(|| style::name_color(&line.login));
    let has_body = !line.tokens.is_empty() || !line.text.trim().is_empty();
    let frame = egui::Frame::new()
        .fill(tint_surface(vis.accent, 0.14))
        .corner_radius(4)
        .inner_margin(egui::Margin {
            left: 13,
            right: 10,
            top: 8,
            bottom: 8,
        });
    let resp = frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 2.0;
        draw_notice_header(ui, line, notice, ctx, vis, author_color, &mut action);
        if has_body {
            draw_notice_body(ui, line, notice, ctx, images, author_color, &mut action);
        }
    });
    paint_left_accent_bar(ui, resp.response.rect, vis.accent);
    action
}

fn draw_notice_header(
    ui: &mut egui::Ui,
    line: &ChatLine,
    notice: &ChatNotice,
    ctx: &NoticeRenderCtx<'_>,
    vis: NoticeVisual,
    author_color: Color32,
    action: &mut LineAction,
) {
    let font = ctx.font;
    let header_text = line.system_text.as_deref().unwrap_or_default();
    if let Some(plan) = notice.subscription_plan() {
        draw_subscription_header(ui, line, header_text, plan.label(), ctx, vis, action);
        return;
    }
    let title = notice.title();
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(4.0, 1.0);
        if ctx.show_timestamps {
            ui.label(widgets::dim(line.time.format("%H:%M").to_string()).size(font - 3.0));
        }
        if let Some(channel) = ctx.tag {
            widgets::tag(ui, channel, style::name_color(channel), style::panel_hi());
        }
        if !vis.icon.is_empty() {
            let icon = if vis.icon == "👑\u{FE0E}" {
                RichText::new(vis.icon).size(font).color(vis.accent)
            } else {
                RichText::new(vis.icon).size(font)
            };
            ui.label(icon);
        }
        if notice.shows_sender_in_header() && !line.display.is_empty() {
            draw_clickable_author(ui, line, author_color, font, false, action);
        }
        if title.is_none() {
            ui.label(header_label(notice, header_text, font, vis.accent));
        } else if let Some(points) = notice.points() {
            draw_points(ui, points, font);
        }
    });
    // Con título (racha de visualizaciones), como Twitch: título en negrita y el texto debajo.
    if let Some(title) = title {
        ui.label(
            RichText::new(title)
                .size(font)
                .family(style::bold())
                .color(style::TEXT),
        );
        ui.label(RichText::new(header_text).size(font).color(style::TEXT));
    }
}

/// Cabecera de suscripción al estilo de Twitch:
/// fila 1 con corona morada y nombre en negrita (`TEXT`), fila 2 con el texto ajustado al ancho
/// y realce en «suscrito» (negrita) y el plan (acento subrayado, no clicable).
fn draw_subscription_header(
    ui: &mut egui::Ui,
    line: &ChatLine,
    header_text: &str,
    plan_label: &str,
    ctx: &NoticeRenderCtx<'_>,
    vis: NoticeVisual,
    action: &mut LineAction,
) {
    let font = ctx.font;
    ui.scope(|ui| {
        // Sin interact_size.y de 28 px: la fila 1 se ajusta a la altura real del texto, como Twitch.
        ui.spacing_mut().interact_size.y = 0.0;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(5.0, 1.0);
            if ctx.show_timestamps {
                ui.label(widgets::dim(line.time.format("%H:%M").to_string()).size(font - 3.0));
            }
            if let Some(channel) = ctx.tag {
                widgets::tag(ui, channel, style::name_color(channel), style::panel_hi());
            }
            if !vis.icon.is_empty() {
                ui.label(RichText::new(vis.icon).size(font).color(vis.accent));
            }
            if !line.display.is_empty() {
                draw_clickable_author(ui, line, style::TEXT, font, false, action);
            }
        });
    });
    if !header_text.is_empty() {
        let job = subscription_header_job(header_text, plan_label, font);
        ui.add(egui::Label::new(job).wrap());
    }
}

/// Construye el `LayoutJob` de la fila de suscripción, resaltando «suscrito» en negrita y
/// `plan_label` («Prime», «Nivel 1»…) en morado de acento subrayado.
fn subscription_header_job(text: &str, plan_label: &str, font: f32) -> egui::text::LayoutJob {
    let normal = egui::TextFormat::simple(egui::FontId::proportional(font), style::TEXT);
    let bold = egui::TextFormat::simple(style::bold_font(font), style::TEXT);
    let accent = style::accent_soft();
    let plan_fmt = egui::TextFormat {
        font_id: egui::FontId::proportional(font),
        color: accent,
        underline: egui::Stroke::new(1.0, accent),
        ..Default::default()
    };

    let mut job = egui::text::LayoutJob::default();
    let mut rest = text;

    if let Some(idx) = rest.find("suscrito") {
        let (before, after_start) = rest.split_at(idx);
        let (word, after) = after_start.split_at("suscrito".len());
        if !before.is_empty() {
            job.append(before, 0.0, normal.clone());
        }
        job.append(word, 0.0, bold);
        rest = after;
    }

    if !plan_label.is_empty()
        && let Some(idx) = rest.find(plan_label)
    {
        let (before, after_start) = rest.split_at(idx);
        let (plan, after) = after_start.split_at(plan_label.len());
        if !before.is_empty() {
            job.append(before, 0.0, normal.clone());
        }
        job.append(plan, 0.0, plan_fmt);
        rest = after;
    }

    if !rest.is_empty() {
        job.append(rest, 0.0, normal);
    }
    job
}

/// Texto de la cabecera: los anuncios lo llevan en negrita con su color.
fn header_label(notice: &ChatNotice, text: &str, font: f32, accent: Color32) -> RichText {
    if matches!(notice, ChatNotice::Announcement { .. }) {
        RichText::new(text)
            .size(font - 1.0)
            .family(style::bold())
            .color(accent)
    } else {
        RichText::new(text).size(font).color(style::TEXT)
    }
}

/// Puntos de canal ganados («+450»), tras el nombre.
fn draw_points(ui: &mut egui::Ui, points: u64, font: f32) {
    ui.label(
        RichText::new(format!("+{}", format_thousands_es(points)))
            .size(font - 1.0)
            .family(style::bold())
            .color(style::accent_soft()),
    )
    .on_hover_text("Puntos de canal ganados");
}

fn draw_notice_body(
    ui: &mut egui::Ui,
    line: &ChatLine,
    notice: &ChatNotice,
    ctx: &NoticeRenderCtx<'_>,
    images: &mut ImageCache,
    author_color: Color32,
    action: &mut LineAction,
) {
    let font = ctx.font;
    ui.add_space(3.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(3.0, 1.0);
        if matches!(notice, ChatNotice::Announcement { .. }) {
            draw_announcement_sender(ui, line, ctx, images, author_color, action);
        }
        if !line.tokens.is_empty() {
            draw_tokens(ui, &line.tokens, font, style::TEXT, images);
        } else {
            ui.label(RichText::new(&line.text).size(font).color(style::TEXT));
        }
    });
}

fn draw_announcement_sender(
    ui: &mut egui::Ui,
    line: &ChatLine,
    ctx: &NoticeRenderCtx<'_>,
    images: &mut ImageCache,
    author_color: Color32,
    action: &mut LineAction,
) {
    let font = ctx.font;
    if ctx.show_badges {
        draw_badges(
            ui,
            &line.badges,
            ctx.channel_badges,
            ctx.global_badges,
            images,
            font + 2.0,
        );
    }
    if !line.display.is_empty() {
        draw_clickable_author(ui, line, author_color, font, true, action);
    }
}

fn paint_left_accent_bar(ui: &egui::Ui, rect: egui::Rect, color: Color32) {
    let bar = egui::Rect::from_min_max(rect.min, egui::pos2(rect.min.x + 3.0, rect.max.y));
    ui.painter().rect_filled(
        bar,
        egui::CornerRadius {
            nw: 4,
            sw: 4,
            ne: 0,
            se: 0,
        },
        color,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::{ChatNotice, Token};
    use crate::chat_notice::SubPlan;

    fn render_texts(line: &ChatLine) -> Vec<String> {
        let ctx = egui::Context::default();
        let cfg = crate::config::Config::default();
        style::apply(&ctx, &cfg);

        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let mut images = ImageCache::new(crate::http_client(), rt.handle().clone(), ctx.clone());
        let empty_badges = BadgeMap::new();
        let notice_ctx = NoticeRenderCtx {
            font: 14.0,
            show_timestamps: false,
            show_badges: false,
            tag: None,
            channel_badges: None,
            global_badges: &empty_badges,
        };
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            draw_notice_card(
                ui,
                line,
                line.notice.as_ref().unwrap(),
                &notice_ctx,
                &mut images,
            );
        });
        out.textures_delta.clear();
        out.shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Text(ts) => Some(ts.galley.job.text.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn notice_visual_maps_icons_and_announcement_colors() {
        assert_eq!(
            notice_visual(&ChatNotice::Sub {
                plan: SubPlan::Prime
            })
            .icon,
            "👑\u{FE0E}"
        );
        assert_eq!(
            notice_visual(&ChatNotice::Resub {
                plan: SubPlan::Tier1,
                cumulative_months: 3,
                streak_months: None,
            })
            .icon,
            "👑\u{FE0E}"
        );
        assert_eq!(
            notice_visual(&ChatNotice::GiftPaidUpgrade { gifter: None }).icon,
            "👑\u{FE0E}"
        );
        assert_eq!(
            notice_visual(&ChatNotice::WatchStreak {
                user: "Ana".into(),
                streams: 3,
                points: None,
            })
            .icon,
            "🔥\u{FE0E}"
        );
        assert_eq!(
            notice_visual(&ChatNotice::BitsBadgeTier { threshold: 100 }).icon,
            "💎\u{FE0E}"
        );
        assert_eq!(notice_visual(&ChatNotice::NewChatter).icon, "👋\u{FE0E}");
        assert_eq!(notice_visual(&ChatNotice::Unraid).icon, "⚡\u{FE0E}");
        assert_eq!(
            notice_visual(&ChatNotice::CharityDonation {
                amount: "5 USD".into(),
                charity: "X".into(),
            })
            .icon,
            "💜\u{FE0E}"
        );
        assert_eq!(
            notice_visual(&ChatNotice::PrimePaidUpgrade {
                plan: SubPlan::Tier1
            })
            .icon,
            "👑\u{FE0E}"
        );
        assert_eq!(
            notice_visual(&ChatNotice::SubGift {
                plan: SubPlan::Tier1,
                recipient: "Pepe".into(),
                anonymous: false,
            })
            .icon,
            "🎁\u{FE0E}"
        );
        assert_eq!(
            notice_visual(&ChatNotice::SubMysteryGift {
                plan: SubPlan::Tier1,
                count: 5,
                anonymous: true,
            })
            .icon,
            "🎁\u{FE0E}"
        );
        assert_eq!(
            notice_visual(&ChatNotice::Raid { viewers: 500 }).icon,
            "⚡\u{FE0E}"
        );
        let ann_blue = notice_visual(&ChatNotice::Announcement {
            color: Some("BLUE".into()),
        });
        assert_eq!(ann_blue.icon, "📣\u{FE0E}");
        assert_eq!(ann_blue.accent, Color32::from_rgb(59, 130, 246));
        assert_eq!(
            notice_visual(&ChatNotice::Announcement {
                color: Some("GREEN".into()),
            })
            .accent,
            Color32::from_rgb(34, 197, 94)
        );
        assert_eq!(
            notice_visual(&ChatNotice::Announcement {
                color: Some("ORANGE".into()),
            })
            .accent,
            Color32::from_rgb(249, 115, 22)
        );
        assert_eq!(
            notice_visual(&ChatNotice::Announcement {
                color: Some("PURPLE".into()),
            })
            .accent,
            Color32::from_rgb(139, 92, 246)
        );
    }

    #[test]
    fn notice_icons_have_real_glyphs_in_purpura_fonts() {
        let ctx = egui::Context::default();
        let cfg = crate::config::Config::default();
        style::apply(&ctx, &cfg);

        let icons = [
            "👑\u{FE0E}",
            "🎁\u{FE0E}",
            "⚡\u{FE0E}",
            "📣\u{FE0E}",
            "🔥\u{FE0E}",
            "💎\u{FE0E}",
            "👋\u{FE0E}",
            "💜\u{FE0E}",
            "↩",
            "✕",
        ];
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for icon in icons {
                ui.label(RichText::new(icon).size(14.0));
            }
        });
        out.textures_delta.clear();

        for icon in icons {
            let found = out.shapes.iter().find_map(|clipped| {
                if let egui::Shape::Text(ts) = &clipped.shape
                    && ts.galley.job.text == icon
                {
                    let row = ts.galley.rows.first()?;
                    let g = row.glyphs.first()?;
                    return Some((g.chr, g.advance_width));
                }
                None
            });
            let (chr, width) = found.unwrap_or_else(|| panic!("no se encontró glifo para {icon}"));
            assert_eq!(
                chr,
                icon.chars().next().unwrap(),
                "el icono {icon} se sustituyó por {chr:?}"
            );
            assert!(
                width > 0.0,
                "el icono {icon} debe tener ancho positivo (obtenido {width})"
            );
        }
    }

    #[test]
    fn notice_card_without_message_has_no_empty_author_row() {
        let mut line = super::super::chat_store::make_system_line("canal", "");
        line.display = "Ana".into();
        line.login = "ana".into();
        line.notice = Some(ChatNotice::Sub {
            plan: SubPlan::Prime,
        });
        line.system_text = Some(crate::chat::format_notice(line.notice.as_ref().unwrap()));

        let texts = render_texts(&line);
        assert!(
            texts.iter().any(|t| t == "👑\u{FE0E}"),
            "debe pintar icono 👑\u{FE0E}: {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "Ana"),
            "debe pintar autor en negrita sin dos puntos: {texts:?}"
        );
        assert!(
            !texts.iter().any(|t| t == "Ana:"),
            "no debe aparecer una línea vacía con 'Ana:': {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "se ha suscrito con Prime."),
            "debe pintar el texto en español: {texts:?}"
        );
    }

    #[test]
    fn notice_card_uses_precomputed_system_text_without_reformatting_per_frame() {
        let mut line = super::super::chat_store::make_system_line("canal", "");
        line.display = "Ana".into();
        line.login = "ana".into();
        line.notice = Some(ChatNotice::Sub {
            plan: SubPlan::Prime,
        });
        line.system_text = Some("Texto precalculado en system_text".into());

        let texts = render_texts(&line);
        assert!(
            texts
                .iter()
                .any(|t| t == "Texto precalculado en system_text"),
            "la tarjeta debe reutilizar line.system_text en vez de recalcular format_notice: {texts:?}"
        );
    }

    #[test]
    fn notice_card_with_resub_message_renders_message_inside_card() {
        let mut line = super::super::chat_store::make_system_line("canal", "");
        line.display = "Luis".into();
        line.login = "luis".into();
        line.text = "vamos equipo".into();
        line.tokens = vec![Token::Text("vamos equipo".into())];
        line.notice = Some(ChatNotice::Resub {
            plan: SubPlan::Tier1,
            cumulative_months: 4,
            streak_months: Some(2),
        });
        line.system_text = Some(crate::chat::format_notice(line.notice.as_ref().unwrap()));

        let texts = render_texts(&line);
        assert!(
            texts
                .iter()
                .any(|t| t == "se ha suscrito con Nivel 1. ¡Lleva 4 meses! Racha de 2 meses."),
            "cabecera resub esperada en {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "vamos equipo"),
            "mensaje del usuario esperado dentro de la tarjeta: {texts:?}"
        );
    }

    #[test]
    fn watch_streak_card_has_points_title_text_and_message_like_twitch() {
        let mut line = super::super::chat_store::make_system_line("canal", "");
        line.display = "met4lix".into();
        line.login = "met4lix".into();
        line.text = "a por los 200".into();
        line.tokens = vec![Token::Text("a por los 200".into())];
        line.notice = Some(ChatNotice::WatchStreak {
            user: "met4lix".into(),
            streams: 120,
            points: Some(450),
        });
        line.system_text = Some(crate::chat::format_notice(line.notice.as_ref().unwrap()));

        let texts = render_texts(&line);
        let expected = [
            "🔥\u{FE0E}",
            "met4lix",
            "+450",
            "¡Racha de visualizaciones conseguida!",
            "¡met4lix ha logrado una racha de 120 streams!",
            "a por los 200",
        ];
        let positions: Vec<usize> = expected
            .iter()
            .map(|e| {
                texts
                    .iter()
                    .position(|t| t == e)
                    .unwrap_or_else(|| panic!("falta «{e}» en {texts:?}"))
            })
            .collect();
        assert!(
            positions.windows(2).all(|w| w[0] < w[1]),
            "orden de cabecera, título, texto y mensaje: {texts:?}"
        );
    }

    #[test]
    fn announcement_card_renders_header_author_and_body() {
        let mut line = super::super::chat_store::make_system_line("canal", "");
        line.display = "Mod".into();
        line.login = "mod".into();
        line.text = "Sorteo en 5 minutos".into();
        line.tokens = vec![Token::Text("Sorteo en 5 minutos".into())];
        line.notice = Some(ChatNotice::Announcement {
            color: Some("PURPLE".into()),
        });
        line.system_text = Some(crate::chat::format_notice(line.notice.as_ref().unwrap()));

        let texts = render_texts(&line);
        assert!(
            texts.iter().any(|t| t == "📣\u{FE0E}"),
            "icono 📣\u{FE0E}: {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "Anuncio"),
            "etiqueta Anuncio: {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "Mod:"),
            "autor en cuerpo: {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "Sorteo en 5 minutos"),
            "texto del anuncio: {texts:?}"
        );
    }

    fn render_notice_shapes(line: &ChatLine, width: f32) -> Vec<egui::epaint::ClippedShape> {
        let ctx = egui::Context::default();
        let cfg = crate::config::Config::default();
        style::apply(&ctx, &cfg);

        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let mut images = ImageCache::new(crate::http_client(), rt.handle().clone(), ctx.clone());
        let empty_badges = BadgeMap::new();
        let notice_ctx = NoticeRenderCtx {
            font: 14.0,
            show_timestamps: false,
            show_badges: false,
            tag: None,
            channel_badges: None,
            global_badges: &empty_badges,
        };
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width, 400.0),
            )),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                ui.set_width(width);
                draw_notice_card(
                    ui,
                    line,
                    line.notice.as_ref().unwrap(),
                    &notice_ctx,
                    &mut images,
                );
            });
        });
        out.textures_delta.clear();
        out.shapes
    }

    fn find_text_shape<'a>(
        shapes: &'a [egui::epaint::ClippedShape],
        needle: &str,
    ) -> &'a egui::epaint::TextShape {
        shapes
            .iter()
            .find_map(|c| match &c.shape {
                egui::Shape::Text(ts) if ts.galley.job.text == needle => Some(ts),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no se encontró el texto «{needle}»"))
    }

    fn section_format_for<'a>(
        ts: &'a egui::epaint::TextShape,
        slice: &str,
    ) -> &'a egui::TextFormat {
        let text = &ts.galley.job.text;
        ts.galley
            .job
            .sections
            .iter()
            .find(|s| {
                let range = s.byte_range.start.0..s.byte_range.end.0;
                &text[range] == slice
            })
            .map(|s| &s.format)
            .unwrap_or_else(|| {
                panic!(
                    "falta la sección «{slice}» en {:?} ({:?})",
                    text,
                    ts.galley
                        .job
                        .sections
                        .iter()
                        .map(|s| &text[s.byte_range.start.0..s.byte_range.end.0])
                        .collect::<Vec<_>>()
                )
            })
    }

    #[test]
    fn subscription_card_renders_twitch_two_row_layout_and_highlights() {
        let mut line = super::super::chat_store::make_system_line("canal", "");
        line.display = "janpar7".into();
        line.login = "janpar7".into();
        line.color = Some([255, 64, 64]);
        line.notice = Some(ChatNotice::Sub {
            plan: SubPlan::Prime,
        });
        line.system_text = Some(crate::chat::format_notice(line.notice.as_ref().unwrap()));

        let shapes = render_notice_shapes(&line, 320.0);
        let crown = find_text_shape(&shapes, "👑\u{FE0E}");
        let author = find_text_shape(&shapes, "janpar7");
        let sub = find_text_shape(&shapes, "se ha suscrito con Prime.");

        // Fila 1: corona morada + nombre en negrita con el color de texto principal (no rojo).
        assert_eq!(
            crown.galley.job.sections[0].format.color,
            style::accent(),
            "la corona debe ir en morado de acento"
        );
        let author_fmt = &author.galley.job.sections[0].format;
        assert_eq!(author_fmt.font_id, style::bold_font(14.0));
        assert_eq!(
            author_fmt.color,
            style::TEXT,
            "el nombre en la tarjeta de suscripción debe usar TEXT, no el color del usuario"
        );

        // Fila 2: debajo del nombre, no en la misma línea.
        assert!(
            sub.visual_bounding_rect().top() >= author.visual_bounding_rect().bottom() - 1.0,
            "el texto de suscripción ({:?}) debe ir debajo del nombre ({:?})",
            sub.visual_bounding_rect(),
            author.visual_bounding_rect()
        );

        // Realce: «suscrito» en negrita y «Prime» en morado de acento subrayado.
        let bold_fmt = section_format_for(sub, "suscrito");
        assert_eq!(bold_fmt.font_id, style::bold_font(14.0));
        assert_eq!(bold_fmt.color, style::TEXT);
        assert_eq!(bold_fmt.underline.width, 0.0);

        let plan_fmt = section_format_for(sub, "Prime");
        assert_eq!(plan_fmt.color, style::accent_soft());
        assert!(plan_fmt.underline.width > 0.0);
        assert_eq!(plan_fmt.underline.color, style::accent_soft());

        let prefix_fmt = section_format_for(sub, "se ha ");
        assert_eq!(prefix_fmt.color, style::TEXT);
        assert_eq!(prefix_fmt.underline.width, 0.0);
    }

    #[test]
    fn resub_card_highlights_suscrito_and_every_plan_tier_with_user_message() {
        for (plan, label) in [
            (SubPlan::Prime, "Prime"),
            (SubPlan::Tier1, "Nivel 1"),
            (SubPlan::Tier2, "Nivel 2"),
            (SubPlan::Tier3, "Nivel 3"),
        ] {
            let mut line = super::super::chat_store::make_system_line("canal", "");
            line.display = "Luis".into();
            line.login = "luis".into();
            line.color = Some([80, 230, 120]);
            line.text = "vamos equipo".into();
            line.tokens = vec![Token::Text("vamos equipo".into())];
            line.notice = Some(ChatNotice::Resub {
                plan,
                cumulative_months: 4,
                streak_months: Some(2),
            });
            let expected = format!("se ha suscrito con {label}. ¡Lleva 4 meses! Racha de 2 meses.");
            line.system_text = Some(crate::chat::format_notice(line.notice.as_ref().unwrap()));

            let shapes = render_notice_shapes(&line, 320.0);
            let author = find_text_shape(&shapes, "Luis");
            let sub = find_text_shape(&shapes, &expected);
            let body = find_text_shape(&shapes, "vamos equipo");

            assert_eq!(author.galley.job.sections[0].format.color, style::TEXT);
            assert!(
                sub.visual_bounding_rect().top() >= author.visual_bounding_rect().bottom() - 1.0,
                "fila 2 debajo del nombre para {label}"
            );
            assert!(
                body.visual_bounding_rect().top() >= sub.visual_bounding_rect().bottom() - 1.0,
                "mensaje del usuario debajo de fila 2 para {label}"
            );

            let bold_fmt = section_format_for(sub, "suscrito");
            assert_eq!(bold_fmt.font_id, style::bold_font(14.0));

            let plan_fmt = section_format_for(sub, label);
            assert_eq!(plan_fmt.color, style::accent_soft());
            assert!(plan_fmt.underline.width > 0.0);
        }
    }
}
