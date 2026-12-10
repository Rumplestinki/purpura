//! Copiar al portapapeles de Windows desde los botones de la interfaz.
//!
//! `egui::Context::copy_text` sólo llega al portapapeles si eframe consiguió inicializar su
//! backend; si no, deja el texto en un búfer interno. Aquí se escribe directamente con la
//! misma API de Windows que se usa para pegar en Ajustes (`arboard`).

use eframe::egui;

/// Copia `text` al portapapeles y devuelve si se pudo escribir en él.
///
/// Si la escritura directa falla (por ejemplo, porque otro programa tiene el portapapeles
/// abierto), se recurre igualmente al camino de egui; el resultado sólo confirma lo que se
/// pudo comprobar.
pub(super) fn copy_text(ctx: &egui::Context, text: &str) -> bool {
    let written = arboard::Clipboard::new()
        .and_then(|mut clipboard| clipboard.set_text(text.to_owned()))
        .inspect_err(|err| log::warn!("no se pudo escribir en el portapapeles: {err}"))
        .is_ok();
    if !written {
        ctx.copy_text(text.to_owned());
    }
    written
}
