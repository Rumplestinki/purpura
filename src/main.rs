#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Purpura: cliente de escritorio ligero (no oficial) para ver directos de Twitch.

mod ad_break;
mod alerts;
mod app;
mod auth;
mod channel_about;
mod chat;
mod chat_history;
mod chat_notice;
mod config;
mod desktop;
mod emoji;
mod emotes;
mod helix;
mod history;
mod icon;
mod icon_art;
mod images;
mod install;
mod logging;
mod moments;
mod mpv;
mod notify;
mod overlay_win;
mod paths;
mod reminders;
mod secure;
mod selftest;
mod streamlink;
#[cfg(test)]
pub(crate) mod test_support;
mod update;
#[cfg(test)]
mod version_res;
mod win;

use std::time::Duration;

/// Cliente HTTP compartido (TLS nativo de Windows).
pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(concat!("Purpura/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .pool_idle_timeout(Duration::from_secs(60))
        .build()
        .unwrap_or_default()
}

/// En la versión sin consola, se adjunta a la consola de quien la lanzó (para --selftest).
fn attach_parent_console() {
    use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    // SAFETY: llamada sin punteros; si no hay consola padre simplemente falla.
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn log_dir_errors(errors: &[(std::path::PathBuf, std::io::Error)]) {
    for (dir, err) in errors {
        log::warn!("no se pudo crear {}: {err}", dir.display());
    }
}

fn run_selftest(args: &[String], dir_errors: &[(std::path::PathBuf, std::io::Error)]) -> ! {
    attach_parent_console();
    logging::init(false);
    log_dir_errors(dir_errors);
    win::kill_children_on_exit();
    let channel = args
        .iter()
        .skip_while(|a| *a != "--selftest")
        .nth(1)
        .filter(|a| !a.starts_with("--"))
        .cloned();
    std::process::exit(selftest::run(channel));
}

fn handoff_to_running_instance(channel: Option<&str>) {
    log::info!("ya hay una Purpura abierta: se muestra esa");
    if let Some(ch) = channel
        && let Err(e) = desktop::write_pending_channel(ch)
    {
        log::warn!("no se pudo pasar --channel a la instancia abierta: {e:#}");
    }
    if let Err(e) = desktop::wake_other_instance() {
        log::warn!("{e:#}");
    }
}

fn parse_after_update_pid(args: &[String]) -> Option<u32> {
    args.iter()
        .position(|a| a == "--tras-actualizar")
        .and_then(|i| args.get(i + 1))
        .and_then(|raw| raw.parse::<u32>().ok())
        .filter(|&pid| pid != 0)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Ayudante de la desinstalación: antes de crear carpetas o abrir el registro, que son
    // justo lo que va a borrar.
    if let Some(request) = install::uninstall::CleanupRequest::from_args(&args) {
        std::process::exit(install::uninstall::run_cleanup(request));
    }
    let dir_errors = paths::ensure_all();

    if args.iter().any(|a| a == "--selftest") {
        run_selftest(&args, &dir_errors);
    }

    logging::init(cfg!(debug_assertions));
    log_dir_errors(&dir_errors);
    log::info!("Purpura {} iniciando", env!("CARGO_PKG_VERSION"));
    win::kill_children_on_exit();

    // Si venimos de una actualización, esperamos a que la instancia vieja suelte el mutex y el .exe.
    let after_update_pid = parse_after_update_pid(&args);
    if let Some(pid) = after_update_pid {
        log::info!("esperando cierre de la instancia anterior (PID {pid})");
        win::wait_for_process_exit(pid, Duration::from_secs(15));
    }

    // `purpura --channel ibai` abre ese canal al arrancar (útil para accesos directos).
    let channel = args
        .iter()
        .position(|a| a == "--channel")
        .and_then(|i| args.get(i + 1))
        .cloned();

    // Una sola Purpura: si ya hay otra (quizá en la bandeja), se le pide que se muestre.
    if desktop::another_instance_running() {
        handoff_to_running_instance(channel.as_deref());
        return;
    }

    update::cleanup_leftovers(after_update_pid.is_some());
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Purpura")
            .with_inner_size([1280.0, 760.0])
            .with_min_inner_size([640.0, 400.0])
            .with_icon(icon::egui_icon()),
        ..Default::default()
    };
    let result = eframe::run_native(
        "Purpura",
        options,
        Box::new(move |cc| {
            Ok(Box::new(app::App::new(
                cc,
                channel,
                after_update_pid.is_some(),
            )))
        }),
    );
    if let Err(err) = result {
        log::error!("la interfaz terminó con error: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::parse_after_update_pid;

    #[test]
    fn parses_after_update_pid_strictly() {
        let s = |items: &[&str]| items.iter().map(|v| (*v).to_string()).collect::<Vec<_>>();
        assert_eq!(
            parse_after_update_pid(&s(&["--tras-actualizar", "1234"])),
            Some(1234)
        );
        assert_eq!(
            parse_after_update_pid(&s(&["--tras-actualizar", "0"])),
            None
        );
        assert_eq!(
            parse_after_update_pid(&s(&["--tras-actualizar", "abc"])),
            None
        );
        assert_eq!(parse_after_update_pid(&s(&["--tras-actualizar"])), None);
        assert_eq!(parse_after_update_pid(&s(&["--channel", "ibai"])), None);
    }
}
