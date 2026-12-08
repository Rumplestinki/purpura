//! Vídeos (VOD) empezados, para la fila «Continuar viendo». La posición de cada uno se
//! guarda aparte (`vod_positions`); un vídeo terminado pierde su posición y deja de salir.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::helix;

/// Vídeos que se recuerdan como máximo.
pub const MAX_ENTRIES: usize = 12;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VodEntry {
    pub id: String,
    pub login: String,
    pub title: String,
    /// Plantilla de miniatura de Twitch (con `%{width}` y `%{height}`).
    pub thumbnail_url: String,
    /// Duración como la da Twitch («1h02m03s»).
    pub duration: String,
}

impl VodEntry {
    pub fn from_video(v: &helix::Video) -> Self {
        Self {
            id: v.id.clone(),
            login: v.user_login.clone(),
            title: v.title.clone(),
            thumbnail_url: v.thumbnail_url.clone(),
            duration: v.duration.clone(),
        }
    }

    pub fn to_video(&self) -> helix::Video {
        helix::Video {
            id: self.id.clone(),
            user_login: self.login.clone(),
            user_name: String::new(),
            title: self.title.clone(),
            created_at: String::new(),
            thumbnail_url: self.thumbnail_url.clone(),
            view_count: 0,
            duration: self.duration.clone(),
        }
    }
}

/// Pone el vídeo el primero de la lista (sin repetir) y recorta la lista.
pub fn remember(list: &mut Vec<VodEntry>, entry: VodEntry) {
    list.retain(|e| e.id != entry.id);
    list.insert(0, entry);
    list.truncate(MAX_ENTRIES);
}

pub fn forget(list: &mut Vec<VodEntry>, id: &str) {
    list.retain(|e| e.id != id);
}

/// Vídeos a medias (con posición guardada), del más reciente al más antiguo.
pub fn in_progress<'a>(
    list: &'a [VodEntry],
    positions: &HashMap<String, f64>,
) -> Vec<(&'a VodEntry, f64)> {
    list.iter()
        .filter_map(|e| positions.get(&e.id).map(|p| (e, *p)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str) -> VodEntry {
        VodEntry {
            id: id.into(),
            login: "ibai".into(),
            title: format!("vídeo {id}"),
            thumbnail_url: String::new(),
            duration: "1h0m0s".into(),
        }
    }

    #[test]
    fn remember_moves_to_front_without_duplicates_and_caps() {
        let mut list = Vec::new();
        remember(&mut list, entry("a"));
        remember(&mut list, entry("b"));
        remember(&mut list, entry("a"));
        assert_eq!(
            list.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            ["a", "b"]
        );
        for i in 0..20 {
            remember(&mut list, entry(&i.to_string()));
        }
        assert_eq!(list.len(), MAX_ENTRIES);
        forget(&mut list, "19");
        assert_eq!(list[0].id, "18");
    }

    #[test]
    fn only_videos_with_a_saved_position_are_in_progress() {
        let list = vec![entry("a"), entry("b"), entry("c")];
        let positions = HashMap::from([("a".to_string(), 120.0), ("c".to_string(), 30.5)]);
        let got: Vec<_> = in_progress(&list, &positions)
            .into_iter()
            .map(|(e, p)| (e.id.as_str(), p))
            .collect();
        assert_eq!(got, [("a", 120.0), ("c", 30.5)]);
    }
}
