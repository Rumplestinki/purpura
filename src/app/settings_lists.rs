//! Campos editables de listas separadas por comas en Ajustes y sus borradores en foco.

use eframe::egui;

use super::App;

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
pub(super) enum ListField {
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

pub(super) fn edit_list_field(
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

impl App {
    /// Confirma borradores pendientes de listas de Ajustes al salir de esa página,
    /// ocultar a la bandeja o cerrar la app.
    pub(super) fn flush_settings_list_drafts(&mut self, ctx: &egui::Context) {
        if flush_list_drafts(ctx, &mut self.cfg) {
            self.mark_dirty();
        }
    }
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
