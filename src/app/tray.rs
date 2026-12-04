//! Icono en la bandeja del sistema: al cerrar la ventana Purpura sigue ahí (sin vídeo) para
//! avisar de los directos. Clic: mostrar la ventana; menú: abrir o salir.

use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use super::{Bridge, DesktopCmd, Event};

pub struct Tray {
    _icon: TrayIcon,
}

impl Tray {
    /// Crea el icono. Debe llamarse desde el hilo de la interfaz.
    pub fn create(bridge: Bridge) -> anyhow::Result<Self> {
        let open = MenuItem::new("Abrir Purpura", true, None);
        let quit = MenuItem::new("Salir", true, None);
        let menu = Menu::new();
        menu.append(&open)?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&quit)?;
        let icon = Icon::from_rgba(crate::icon::rgba(), crate::icon::SIZE, crate::icon::SIZE)?;
        let tray = TrayIconBuilder::new()
            .with_icon(icon)
            .with_tooltip("Purpura")
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()?;

        let (open_id, quit_id) = (open.id().clone(), quit.id().clone());
        let b = bridge.clone();
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: MenuEvent| {
            if e.id == open_id {
                b.send(Event::Desktop(DesktopCmd::Show));
            } else if e.id == quit_id {
                b.send(Event::Desktop(DesktopCmd::Quit));
            }
        })));
        TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
            let show = matches!(
                e,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } | TrayIconEvent::DoubleClick { .. }
            );
            if show {
                bridge.send(Event::Desktop(DesktopCmd::Show));
            }
        }));
        Ok(Self { _icon: tray })
    }
}
