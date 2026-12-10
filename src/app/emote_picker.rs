//! Selector de emotes del chat: una ventanita sobre el cuadro de texto con los emotes de
//! Twitch de la cuenta, los del canal (7TV, BTTV, FFZ), los globales y los recientes.
//! Al pulsar uno se añade al mensaje; no se envía nada hasta que el usuario pulsa Intro.

use std::sync::Arc;

use eframe::egui::{self, RichText, Sense};

use super::chat_store::ChannelChat;
use super::{App, style, widgets};
use crate::emotes::{self, EmoteMap};
use crate::helix::TwitchEmote;
use crate::images::ImgKind;

const MAX_W: f32 = 420.0;
const MAX_H: f32 = 340.0;
const MIN_H: f32 = 150.0;
/// Lado de cada celda y de la imagen del emote dentro de ella.
const CELL: f32 = 38.0;
const EMOTE_H: f32 = 28.0;
const MAX_RECENT: usize = 36;
const MAX_MESSAGE_CHARS: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Twitch,
    Channel,
    Global,
    Recent,
}

#[derive(Debug, Default)]
pub struct Picker {
    pub open: bool,
    query: String,
    tab: Option<Tab>,
    cache: PickerCache,
    search_cache: SearchCache,
}

#[derive(Debug, Default)]
struct SearchCache {
    query: String,
    key: Option<PickerCacheKey>,
    items: Arc<[Item]>,
    rebuilds: usize,
}

impl SearchCache {
    fn get_or_build(&mut self, query: &str, key: &PickerCacheKey, lists: &Lists) -> Arc<[Item]> {
        let normalized = query.trim().to_lowercase();
        if self.key.as_ref() == Some(key) && self.query == normalized {
            return Arc::clone(&self.items);
        }
        let filtered: Arc<[Item]> = filter_items(
            lists
                .twitch
                .iter()
                .chain(&lists.channel)
                .chain(&lists.global),
            &normalized,
        )
        .into();
        self.query = normalized;
        self.key = Some(key.clone());
        self.items = Arc::clone(&filtered);
        self.rebuilds += 1;
        filtered
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PickerCacheKey {
    room_id: Option<String>,
    twitch_ver: u64,
    channel_ver: u64,
    global_ver: u64,
    recent_ver: u64,
}

#[derive(Debug, Default)]
struct PickerCache {
    key: Option<PickerCacheKey>,
    lists: Option<Arc<Lists>>,
    rebuilds: usize,
}

impl PickerCache {
    fn get_or_build(&mut self, key: PickerCacheKey, build: impl FnOnce() -> Lists) -> Arc<Lists> {
        if self.key.as_ref() == Some(&key)
            && let Some(lists) = &self.lists
        {
            return Arc::clone(lists);
        }
        let lists = Arc::new(build());
        self.key = Some(key);
        self.lists = Some(Arc::clone(&lists));
        self.rebuilds += 1;
        lists
    }
}

/// Un emote tal como se muestra en el selector.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub code: String,
    pub code_lower: String,
    pub url: String,
    pub source: String,
}

impl App {
    /// Ventana del selector anclada encima de la fila de escritura (`anchor`), sin salirse del
    /// panel del chat (`panel`): fuera de él la taparía la ventana del vídeo.
    pub(super) fn draw_emote_picker(
        &mut self,
        ctx: &egui::Context,
        chat: &mut ChannelChat,
        anchor: egui::Rect,
        panel: egui::Rect,
        input_id: egui::Id,
        button: Option<egui::Rect>,
    ) {
        let width = anchor.width().min(MAX_W);
        let height = (anchor.top() - panel.top() - 8.0).clamp(MIN_H, MAX_H);
        let pos = egui::pos2(anchor.right() - width, anchor.top() - height - 6.0);
        let (cache_key, lists) = self.picker_lists(chat);
        let mut picked: Option<String> = None;
        let area = egui::Area::new(egui::Id::unique(("emote_picker", chat.login.as_str())))
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(style::surface())
                    .stroke(egui::Stroke::new(1.0, style::border_hi()))
                    .corner_radius(style::R_CARD)
                    .shadow(ui.visuals().popup_shadow)
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(width - 20.0);
                        ui.set_height(height - 20.0);
                        picked = self.picker_contents(ui, &mut chat.picker, &cache_key, &lists);
                    });
            });
        if let Some(code) = picked {
            self.apply_picked_emote(ctx, chat, input_id, &code);
        }
        let inside =
            |p: egui::Pos2| area.response.rect.contains(p) || button.is_some_and(|b| b.contains(p));
        let clicked_outside = ctx.input(|i| {
            i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !inside(p))
        });
        if clicked_outside || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            chat.picker.open = false;
        }
    }

    fn apply_picked_emote(
        &mut self,
        ctx: &egui::Context,
        chat: &mut ChannelChat,
        input_id: egui::Id,
        code: &str,
    ) {
        if let Some(text) = insert_emote(&chat.input, code) {
            chat.input = text;
            // El cursor va al final para seguir escribiendo.
            if let Some(mut state) = egui::TextEdit::load_state(ctx, input_id) {
                let end = egui::text::CCursor::new(chat.input.chars().count());
                state
                    .cursor
                    .set_char_range(Some(egui::text::CCursorRange::one(end)));
                state.store(ctx, input_id);
            }
            ctx.memory_mut(|m| m.request_focus(input_id));
        }
        self.cfg.recent_emotes = push_recent(&self.cfg.recent_emotes, code, MAX_RECENT);
        self.recent_emotes_ver = self.recent_emotes_ver.wrapping_add(1);
        self.mark_dirty();
    }

    fn picker_lists(&self, chat: &mut ChannelChat) -> (PickerCacheKey, Arc<Lists>) {
        let key = PickerCacheKey {
            room_id: chat.room_id.clone(),
            twitch_ver: chat.twitch_emotes_ver,
            channel_ver: chat.emotes_ver,
            global_ver: self.global_emotes_ver,
            recent_ver: self.recent_emotes_ver,
        };
        let room = chat.room_id.as_deref().unwrap_or_default();
        let twitch_src = &chat.twitch_emotes;
        let channel_src = &chat.emotes;
        let global_src = &self.global_emotes;
        let recent_src = &self.cfg.recent_emotes;
        let lists = chat.picker.cache.get_or_build(key.clone(), || {
            build_lists(twitch_src, room, channel_src, global_src, recent_src)
        });
        (key, lists)
    }

    /// Buscador, pestañas y rejilla. Devuelve el emote pulsado.
    fn picker_contents(
        &mut self,
        ui: &mut egui::Ui,
        picker: &mut Picker,
        cache_key: &PickerCacheKey,
        lists: &Lists,
    ) -> Option<String> {
        let tab = *picker.tab.get_or_insert(if lists.twitch.is_empty() {
            Tab::Channel
        } else {
            Tab::Twitch
        });
        let width = ui.available_width();
        widgets::search_field(ui, &mut picker.query, "🔍\u{FE0E}", "Buscar emote", width);
        ui.add_space(4.0);
        let searching = !picker.query.trim().is_empty();
        if !searching {
            draw_picker_tabs(ui, picker, tab, lists);
        }
        let filtered = searching.then(|| {
            picker
                .search_cache
                .get_or_build(&picker.query, cache_key, lists)
        });
        let items: &[Item] = match &filtered {
            Some(found) => found,
            None => tab_items(lists, tab),
        };
        if items.is_empty() {
            ui.add_space(12.0);
            ui.label(widgets::dim(empty_text(tab, searching)).size(12.5));
            return None;
        }
        self.emote_grid(ui, items)
    }

    /// Rejilla virtualizada: sólo se dibujan (y descargan y animan) las filas visibles.
    fn emote_grid(&mut self, ui: &mut egui::Ui, items: &[Item]) -> Option<String> {
        let cols = ((ui.available_width() / CELL).floor() as usize).max(1);
        let rows = items.len().div_ceil(cols);
        let mut picked = None;
        egui::ScrollArea::vertical()
            .id_salt("emote_grid")
            .auto_shrink([false, false])
            .show_rows(ui, CELL, rows, |ui, range| {
                ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                for row in range {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                        for item in items.iter().skip(row * cols).take(cols) {
                            if self.emote_cell(ui, item).clicked() {
                                picked = Some(item.code.clone());
                            }
                        }
                    });
                }
            });
        picked
    }

    fn emote_cell(&mut self, ui: &mut egui::Ui, item: &Item) -> egui::Response {
        let (rect, r) = ui.allocate_exact_size(egui::vec2(CELL, CELL), Sense::click());
        if r.hovered() {
            ui.painter()
                .rect_filled(rect.shrink(1.0), style::R_CONTROL, style::hover());
        }
        match self.images.get(&item.url, ImgKind::Emote) {
            Some((tex, px)) => {
                let scale = (EMOTE_H / px.y.max(1.0)).min((CELL - 4.0) / px.x.max(1.0));
                let size = px * scale;
                egui::Image::from_texture((tex, size))
                    .paint_at(ui, egui::Rect::from_center_size(rect.center(), size));
            }
            None => {
                let short: String = item.code.chars().take(4).collect();
                ui.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    short,
                    egui::FontId::proportional(10.0),
                    style::TEXT_FAINT,
                );
            }
        }
        r.on_hover_ui(|ui| {
            ui.label(RichText::new(&item.code).family(style::bold()));
            ui.label(widgets::faint(&item.source).size(11.5));
        })
    }
}

/// Las cuatro listas del selector.
#[derive(Debug)]
struct Lists {
    twitch: Vec<Item>,
    channel: Vec<Item>,
    global: Vec<Item>,
    recent: Vec<Item>,
}

fn build_lists(
    twitch_src: &[TwitchEmote],
    room_id: &str,
    channel_src: &EmoteMap,
    global_src: &EmoteMap,
    recent_codes: &[String],
) -> Lists {
    let twitch = twitch_items(twitch_src, room_id);
    let channel = map_items(channel_src);
    let global = map_items(global_src);
    let recent = recent_codes
        .iter()
        .filter_map(|code| {
            twitch
                .iter()
                .chain(&channel)
                .chain(&global)
                .find(|e| &e.code == code)
                .cloned()
        })
        .collect();
    Lists {
        twitch,
        channel,
        global,
        recent,
    }
}

fn draw_picker_tabs(ui: &mut egui::Ui, picker: &mut Picker, tab: Tab, lists: &Lists) {
    let mut group = widgets::TabGroup::new(ui.scope_id().with("emote_picker_tabs"));
    ui.horizontal(|ui| {
        let tabs = [
            (Tab::Twitch, "Twitch", lists.twitch.len()),
            (Tab::Channel, "Canal", lists.channel.len()),
            (Tab::Global, "Globales", lists.global.len()),
            (Tab::Recent, "Recientes", lists.recent.len()),
        ];
        for (t, label, n) in tabs {
            let r = widgets::nav_tab(ui, &mut group, label, tab == t, 13.0)
                .on_hover_text(format!("{n} emotes"));
            if r.clicked() {
                picker.tab = Some(t);
            }
        }
    });
    group.finish(ui);
    ui.add_space(4.0);
}

fn tab_items(lists: &Lists, tab: Tab) -> &[Item] {
    match tab {
        Tab::Twitch => &lists.twitch,
        Tab::Channel => &lists.channel,
        Tab::Global => &lists.global,
        Tab::Recent => &lists.recent,
    }
}

fn empty_text(tab: Tab, searching: bool) -> &'static str {
    if searching {
        return "Ningún emote coincide con la búsqueda.";
    }
    match tab {
        Tab::Twitch => "Aún no hay emotes de Twitch: llegan al entrar en el chat con tu cuenta.",
        Tab::Channel => "Este canal no tiene emotes de 7TV, BTTV ni FFZ.",
        Tab::Global => "Cargando emotes globales…",
        Tab::Recent => "Los emotes que uses desde aquí aparecerán en esta pestaña.",
    }
}

/// Emotes de Twitch de la cuenta: primero los del canal que se ve, luego los de otros
/// canales y al final los globales; dentro de cada grupo, por nombre.
fn twitch_items(list: &[TwitchEmote], room_id: &str) -> Vec<Item> {
    let mut sorted: Vec<&TwitchEmote> = list.iter().collect();
    sorted.sort_by_key(|e| {
        let global = e.owner_id.is_empty() || e.owner_id == "0" || e.emote_type == "globals";
        let rank = if !room_id.is_empty() && e.owner_id == room_id {
            0
        } else if global {
            2
        } else {
            1
        };
        (rank, e.owner_id.clone(), e.name.to_lowercase())
    });
    let mut seen = std::collections::HashSet::new();
    sorted
        .into_iter()
        .filter(|e| seen.insert(e.name.clone()))
        .map(|e| Item {
            code_lower: e.name.to_lowercase(),
            code: e.name.clone(),
            url: emotes::twitch_emote_url(&e.id),
            source: twitch_source(e, room_id).to_string(),
        })
        .collect()
}

fn twitch_source(e: &TwitchEmote, room_id: &str) -> &'static str {
    match e.emote_type.as_str() {
        "subscriptions" if e.owner_id == room_id => "Twitch · suscripción a este canal",
        "subscriptions" => "Twitch · suscripción",
        "follower" => "Twitch · seguidor",
        "bitstier" => "Twitch · bits",
        "globals" => "Twitch · global",
        _ => "Twitch",
    }
}

/// Emotes de 7TV, BTTV o FFZ ordenados por proveedor y nombre.
fn map_items(map: &EmoteMap) -> Vec<Item> {
    let mut list: Vec<Item> = map
        .values()
        .filter(|e| !e.zero_width)
        .map(|e| Item {
            code_lower: e.code.to_lowercase(),
            code: e.code.clone(),
            url: e.url.clone(),
            source: e.provider.label().to_string(),
        })
        .collect();
    list.sort_by(|a, b| {
        (a.source.as_str(), a.code_lower.as_str()).cmp(&(b.source.as_str(), b.code_lower.as_str()))
    });
    list
}

/// Busca sin distinguir mayúsculas: primero los que empiezan por el texto, luego los que lo
/// contienen; sin repetir códigos.
pub fn filter_items<'a>(items: impl Iterator<Item = &'a Item>, query: &str) -> Vec<Item> {
    let q = query.trim().to_lowercase();
    let mut seen = std::collections::HashSet::new();
    let mut matches: Vec<(bool, &Item)> = items
        .filter(|e| e.code_lower.contains(&q))
        .map(|e| (!e.code_lower.starts_with(&q), e))
        .filter(|(_, e)| seen.insert(e.code.clone()))
        .collect();
    matches.sort_by_key(|(later, e)| (*later, e.code.len()));
    matches.into_iter().map(|(_, e)| e.clone()).collect()
}

/// Añade el emote al mensaje separado por espacios. `None` si pasaría del límite de Twitch.
pub fn insert_emote(input: &str, code: &str) -> Option<String> {
    let sep = if input.is_empty() || input.ends_with(' ') {
        ""
    } else {
        " "
    };
    let text = format!("{input}{sep}{code} ");
    (text.chars().count() <= MAX_MESSAGE_CHARS).then_some(text)
}

/// Lista de recientes con `code` delante, sin duplicados y con tope `max`.
pub fn push_recent(list: &[String], code: &str, max: usize) -> Vec<String> {
    std::iter::once(code.to_string())
        .chain(list.iter().filter(|c| *c != code).cloned())
        .take(max)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(code: &str) -> Item {
        Item {
            code_lower: code.to_lowercase(),
            code: code.into(),
            url: String::new(),
            source: "7TV".into(),
        }
    }

    fn twitch(name: &str, owner: &str, kind: &str) -> TwitchEmote {
        TwitchEmote {
            id: format!("id-{name}"),
            name: name.into(),
            emote_type: kind.into(),
            owner_id: owner.into(),
        }
    }

    #[test]
    fn insert_adds_spaces_only_where_needed() {
        assert_eq!(insert_emote("", "Kappa").as_deref(), Some("Kappa "));
        assert_eq!(
            insert_emote("hola", "Kappa").as_deref(),
            Some("hola Kappa ")
        );
        assert_eq!(insert_emote("hola ", "LUL").as_deref(), Some("hola LUL "));
        let long = "a".repeat(MAX_MESSAGE_CHARS - 2);
        assert_eq!(insert_emote(&long, "Kappa"), None);
    }

    #[test]
    fn recent_list_moves_code_to_front_without_duplicates() {
        let list = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        assert_eq!(push_recent(&list, "c", 3), vec!["c", "a", "b"]);
        assert_eq!(push_recent(&list, "d", 3), vec!["d", "a", "b"]);
    }

    #[test]
    fn search_puts_prefix_matches_first_and_dedupes() {
        let all = [
            item("catJAM"),
            item("PepeLaugh"),
            item("LUL"),
            item("pepeD"),
            item("LUL"),
        ];
        let found: Vec<String> = filter_items(all.iter(), "pe")
            .into_iter()
            .map(|e| e.code)
            .collect();
        assert_eq!(found, vec!["pepeD", "PepeLaugh"]);
        let lul: Vec<String> = filter_items(all.iter(), "lu")
            .into_iter()
            .map(|e| e.code)
            .collect();
        assert_eq!(lul, vec!["LUL"]);
    }

    #[test]
    fn twitch_emotes_of_current_channel_come_first_and_globals_last() {
        let list = [
            twitch("Kappa", "0", "globals"),
            twitch("otroHype", "999", "subscriptions"),
            twitch("canalWave", "123", "subscriptions"),
        ];
        let codes: Vec<String> = twitch_items(&list, "123")
            .into_iter()
            .map(|e| e.code)
            .collect();
        assert_eq!(codes, vec!["canalWave", "otroHype", "Kappa"]);
    }

    #[test]
    fn picker_cache_reuses_lists_and_rebuilds_on_recent_change() {
        let twitch_list = [twitch("Kappa", "0", "globals")];
        let channel_map = EmoteMap::new();
        let global_map = EmoteMap::new();
        let mut recent = vec!["Kappa".to_string()];
        let mut cache = PickerCache::default();
        let key_inicial = PickerCacheKey {
            room_id: Some("123".into()),
            twitch_ver: 1,
            channel_ver: 1,
            global_ver: 1,
            recent_ver: 1,
        };

        let first = cache.get_or_build(key_inicial.clone(), || {
            build_lists(&twitch_list, "123", &channel_map, &global_map, &recent)
        });
        let second = cache.get_or_build(key_inicial, || {
            build_lists(&twitch_list, "123", &channel_map, &global_map, &recent)
        });
        assert_eq!(
            cache.rebuilds, 1,
            "dos llamadas seguidas sin cambios no deben reconstruir"
        );
        assert!(std::sync::Arc::ptr_eq(&first, &second));

        recent.clear();
        let key_tras_cambio = PickerCacheKey {
            room_id: Some("123".into()),
            twitch_ver: 1,
            channel_ver: 1,
            global_ver: 1,
            recent_ver: 2,
        };
        let third = cache.get_or_build(key_tras_cambio, || {
            build_lists(&twitch_list, "123", &channel_map, &global_map, &recent)
        });
        assert_eq!(
            cache.rebuilds, 2,
            "un cambio en recent_emotes debe reconstruir las listas"
        );
        assert!(third.recent.is_empty());
    }

    #[test]
    fn search_cache_reuses_filtered_results_until_query_or_version_changes() {
        /// Versión inicial de emotes para la prueba de caché de búsqueda.
        const VER_UNO: u64 = 1;
        /// Versión tras actualizar emotes.
        const VER_DOS: u64 = 2;
        /// Reconstrucciones esperadas antes de un cambio.
        const REBUILDS_INICIAL: usize = 1;
        /// Reconstrucciones esperadas tras cambiar la consulta.
        const REBUILDS_TRAS_CONSULTA: usize = 2;
        /// Reconstrucciones esperadas tras cambiar la versión.
        const REBUILDS_TRAS_VERSION: usize = 3;

        let lists = Lists {
            twitch: vec![item("Kappa"), item("PepeLaugh")],
            channel: vec![item("pepeD")],
            global: vec![item("catJAM")],
            recent: Vec::new(),
        };
        let key_v1 = PickerCacheKey {
            room_id: Some("123".into()),
            twitch_ver: VER_UNO,
            channel_ver: VER_UNO,
            global_ver: VER_UNO,
            recent_ver: VER_UNO,
        };
        let mut cache = SearchCache::default();

        let r1 = cache.get_or_build("  Pe ", &key_v1, &lists);
        let r2 = cache.get_or_build("pe", &key_v1, &lists);
        assert_eq!(cache.rebuilds, REBUILDS_INICIAL);
        assert!(Arc::ptr_eq(&r1, &r2));
        assert_eq!(
            r1.iter().map(|i| i.code.as_str()).collect::<Vec<_>>(),
            vec!["pepeD", "PepeLaugh"]
        );

        let r3 = cache.get_or_build("kap", &key_v1, &lists);
        assert_eq!(cache.rebuilds, REBUILDS_TRAS_CONSULTA);
        assert_eq!(
            r3.iter().map(|i| i.code.as_str()).collect::<Vec<_>>(),
            vec!["Kappa"]
        );

        let mut key_v2 = key_v1;
        key_v2.channel_ver = VER_DOS;
        let _r4 = cache.get_or_build("kap", &key_v2, &lists);
        assert_eq!(cache.rebuilds, REBUILDS_TRAS_VERSION);
    }
}
