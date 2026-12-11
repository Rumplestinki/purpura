//! Listas que cargan más al bajar: cuándo pedir la página siguiente y el pie «Cargando más…».

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};

use eframe::egui::{self, RichText};

use super::{style, widgets};
use crate::helix::Paged;

/// Número distinto para cada petición, para descartar las respuestas que llegan tarde (de una
/// lista que ya se recargó o de una búsqueda anterior).
pub(super) fn next_serial() -> u64 {
    static SERIAL: AtomicU64 = AtomicU64::new(1);
    SERIAL.fetch_add(1, Ordering::Relaxed)
}

/// Por dónde va una lista paginada.
#[derive(Debug, Default)]
pub(super) struct Pager {
    cursor: Option<String>,
    /// Número de la lista actual: la respuesta de otra no se le añade.
    serial: u64,
    loading: bool,
    error: Option<String>,
}

impl Pager {
    /// Estado tras llegar la primera página, con el cursor de la segunda.
    pub(super) fn first(cursor: Option<String>) -> Self {
        Self {
            cursor,
            serial: next_serial(),
            ..Self::default()
        }
    }

    /// Cursor y número de la página que hay que pedir ahora. `None` si no quedan, si ya hay una
    /// en camino o si la anterior falló (hasta [`Pager::retry`]).
    pub(super) fn request(&mut self) -> Option<(String, u64)> {
        if self.loading || self.error.is_some() {
            return None;
        }
        let cursor = self.cursor.clone()?;
        self.loading = true;
        Some((cursor, self.serial))
    }

    /// Añade a `list` la página pedida con el número `serial`, sin repetir los que ya estaban
    /// (el orden de Twitch cambia entre una petición y otra). Devuelve desde qué posición hay
    /// elementos nuevos, o `None` si la respuesta falló o ya no corresponde.
    pub(super) fn receive<T>(
        &mut self,
        serial: u64,
        result: Result<Paged<T>, String>,
        list: &mut Vec<T>,
        id: impl Fn(&T) -> &str,
    ) -> Option<usize> {
        if serial != self.serial || !self.loading {
            return None;
        }
        self.loading = false;
        let page = match result {
            Ok(page) => page,
            Err(e) => {
                self.error = Some(e);
                return None;
            }
        };
        self.cursor = page.next;
        let from = list.len();
        let mut seen: HashSet<String> = list.iter().map(|item| id(item).to_string()).collect();
        let fresh = page
            .items
            .into_iter()
            .filter(|item| seen.insert(id(item).to_string()));
        list.extend(fresh);
        Some(from)
    }

    pub(super) fn retry(&mut self) {
        self.error = None;
    }
}

/// Si lo que queda por bajar es como mucho `margin` (más o menos una fila de tarjetas).
pub(super) fn near_end(offset: f32, viewport: f32, content: f32, margin: f32) -> bool {
    content - offset - viewport <= margin
}

/// Pie de la lista: «Cargando más…» o el error con «Reintentar». Devuelve si se pulsó.
pub(super) fn footer(ui: &mut egui::Ui, pager: &Pager) -> bool {
    if pager.loading {
        ui.horizontal(|ui| {
            widgets::loading(ui);
            ui.label(widgets::dim("Cargando más…"));
        });
    }
    let Some(e) = &pager.error else {
        return false;
    };
    ui.label(RichText::new(e).color(style::WARN));
    ui.button("Reintentar").clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(items: &[&str], next: Option<&str>) -> Result<Paged<String>, String> {
        Ok(Paged {
            items: items.iter().map(|s| s.to_string()).collect(),
            next: next.map(str::to_string),
        })
    }

    #[allow(clippy::ptr_arg)]
    fn id(s: &String) -> &str {
        s
    }

    #[test]
    fn asks_for_the_next_page_only_near_the_end() {
        // Contenido de 2000 px en una vista de 500 y filas de 200.
        assert!(!near_end(0.0, 500.0, 2000.0, 200.0));
        assert!(!near_end(1299.0, 500.0, 2000.0, 200.0));
        assert!(near_end(1300.0, 500.0, 2000.0, 200.0));
        assert!(near_end(1500.0, 500.0, 2000.0, 200.0));
        // Lo que cabe entero en la vista ya está en el final.
        assert!(near_end(0.0, 500.0, 300.0, 200.0));
    }

    #[test]
    fn one_request_at_a_time_and_none_without_cursor() {
        assert!(Pager::first(None).request().is_none());
        let mut pager = Pager::first(Some("c1".into()));
        let (cursor, serial) = pager.request().expect("hay más");
        assert_eq!(cursor, "c1");
        assert!(pager.request().is_none(), "ya hay una en camino");

        let mut list = vec!["a".to_string()];
        let from = pager.receive(serial, page(&["a", "b"], Some("c2")), &mut list, id);
        assert_eq!(from, Some(1));
        assert_eq!(list, ["a", "b"], "sin repetidos");
        let (cursor, serial) = pager.request().expect("queda otra");
        assert_eq!(cursor, "c2");

        pager.receive(serial, page(&["c"], None), &mut list, id);
        assert!(pager.request().is_none(), "sin cursor se acaba");
    }

    #[test]
    fn a_failure_waits_for_a_retry() {
        let mut pager = Pager::first(Some("c1".into()));
        let (_, serial) = pager.request().expect("hay más");
        let mut list = vec!["a".to_string()];
        let failed: Result<Paged<String>, String> = Err("sin red".into());
        assert_eq!(pager.receive(serial, failed, &mut list, id), None);
        assert!(pager.request().is_none(), "no se reintenta solo");
        pager.retry();
        assert_eq!(pager.request().expect("reintento").0, "c1");
    }

    #[test]
    fn a_late_answer_from_another_list_is_ignored() {
        let mut old = Pager::first(Some("c1".into()));
        let (_, old_serial) = old.request().expect("hay más");
        let mut pager = Pager::first(Some("n1".into()));
        let mut list = vec!["a".to_string()];
        let from = pager.receive(old_serial, page(&["b"], None), &mut list, id);
        assert_eq!(from, None);
        assert_eq!(list, ["a"]);
        assert_eq!(pager.request().expect("sigue igual").0, "n1");
    }
}
