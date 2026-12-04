//! Gestión de sesión de Twitch: inicio por dispositivo, restauración y cierre.

use super::{App, AuthEvent, Event, LoginState, Page};
use crate::auth;
use crate::chat::ChatCmd;

/// Acepta una respuesta `Event::Followed` sólo si corresponde a la sesión activa actual.
pub(super) fn followed_matches_session(
    ev_epoch: u64,
    current_epoch: u64,
    ev_user_id: &str,
    current_user_id: Option<&str>,
) -> bool {
    ev_epoch == current_epoch && current_user_id == Some(ev_user_id)
}

impl App {
    pub fn start_login(&mut self) {
        let client_id = match auth::clean_client_id(&self.client_id_input) {
            Ok(id) => id,
            Err(msg) => {
                self.login_state = LoginState::Failed(msg.into());
                return;
            }
        };
        self.client_id_input = client_id.clone();
        if self.cfg.client_id != client_id {
            self.cfg.client_id = client_id.clone();
            self.mark_dirty();
        }
        self.login_state = LoginState::Requesting;
        let (b, http) = (self.bridge.clone(), self.http.clone());
        self.bridge.spawn(async move {
            let code = match auth::start_device_flow(&http, &client_id).await {
                Ok(c) => c,
                Err(e) => {
                    b.send(Event::Auth(AuthEvent::Done(Err(format!("{e:#}")))));
                    return;
                }
            };
            b.send(Event::Auth(AuthEvent::Code(code.clone())));
            let result = async {
                let tokens = auth::poll_device(&http, &client_id, &code).await?;
                auth::session_from_tokens(&http, &client_id, tokens).await
            }
            .await
            .map_err(|e| format!("{e:#}"));
            b.send(Event::Auth(AuthEvent::Done(result)));
        });
    }

    fn start_session_epoch(&mut self) {
        self.session_epoch = self.session_epoch.wrapping_add(1);
        self.alert_state.reset();
    }

    pub fn logout(&mut self) {
        if let Some(s) = self.session() {
            let http = self.http.clone();
            self.bridge.spawn(async move {
                auth::revoke(&http, &s.client_id, &s.access_token).await;
            });
        }
        self.store.set(None);
        // Sincronizamos `session_seen` para que `on_session_changed` no vuelva a subir la época.
        self.session_seen = self.store.version();
        self.start_session_epoch();
        let _ = self.chat_tx.send(ChatCmd::Login(None));
        self.followed_live.clear();
        self.followed_live_ver = self.followed_live_ver.wrapping_add(1);
        self.followed.clear();
        self.followed_ver = self.followed_ver.wrapping_add(1);
        self.login_state = LoginState::Idle;
        self.notice("Sesión cerrada.");
    }

    pub(super) fn on_session_changed(&mut self) {
        let creds = self
            .session()
            .map(|s| (s.login.clone(), s.access_token.clone()));
        let logged = creds.is_some();
        let _ = self.chat_tx.send(ChatCmd::Login(creds));
        if logged {
            self.poll_followed(true);
            self.load_badges(None);
            let rooms: Vec<(String, String)> = self
                .chats
                .values()
                .filter_map(|c| c.room_id.clone().map(|id| (c.login.clone(), id)))
                .collect();
            for room in rooms {
                self.load_badges(Some(room));
            }
            self.poll_stream_info();
        } else {
            self.start_session_epoch();
        }
    }

    pub(super) fn handle_auth(&mut self, ev: AuthEvent) {
        match ev {
            AuthEvent::Code(code) => {
                // La URL de Twitch ya incluye el código del dispositivo.
                let _ = open::that(&code.verification_uri);
                self.login_state = LoginState::Waiting(code);
            }
            AuthEvent::Done(Ok(session)) => {
                self.notice(format!("Sesión iniciada como {}", session.login));
                self.start_session_epoch();
                self.store.set(Some(session));
                self.login_state = LoginState::Idle;
                if self.page == Page::Settings {
                    self.navigate(Page::Following);
                }
            }
            AuthEvent::Done(Err(e)) => self.login_state = LoginState::Failed(e),
            AuthEvent::Restored(outcome) => {
                self.session_checked = true;
                match outcome {
                    auth::RestoreOutcome::Valid { session, changed } => {
                        log::info!("sesión restaurada: {}", session.login);
                        self.start_session_epoch();
                        if changed {
                            self.store.set(Some(session));
                        } else {
                            self.store.set_loaded(session);
                        }
                    }
                    auth::RestoreOutcome::Unchecked { session, reason } => {
                        log::warn!(
                            "no se pudo comprobar la sesión al arrancar ({reason}); se conserva la guardada"
                        );
                        self.start_session_epoch();
                        self.store.set_loaded(session);
                    }
                    auth::RestoreOutcome::Invalid(reason) => {
                        log::warn!("sesión guardada rechazada por Twitch: {reason}");
                        auth::delete_session();
                        self.notice("La sesión guardada caducó; vuelve a iniciar sesión.");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn followed_event_from_previous_session_or_user_is_rejected() {
        /// Época de sesión en la que se lanzó la consulta de canales seguidos.
        const EPOCH_A: u64 = 1;
        /// Época siguiente tras cerrar sesión o cambiar de cuenta.
        const EPOCH_B: u64 = 2;

        assert!(
            super::followed_matches_session(EPOCH_A, EPOCH_A, "cuenta_a", Some("cuenta_a")),
            "misma época y mismo usuario deben aceptarse"
        );
        assert!(
            !super::followed_matches_session(EPOCH_A, EPOCH_B, "cuenta_a", None),
            "tras cerrar sesión debe descartarse la respuesta tardía"
        );
        assert!(
            !super::followed_matches_session(EPOCH_A, EPOCH_B, "cuenta_a", Some("cuenta_b")),
            "tras cambiar de cuenta debe descartarse la respuesta de la cuenta anterior"
        );
        assert!(
            !super::followed_matches_session(EPOCH_A, EPOCH_B, "cuenta_a", Some("cuenta_a")),
            "si se cerró y volvió a iniciar sesión, la época antigua debe descartarse"
        );
        assert!(
            !super::followed_matches_session(EPOCH_A, EPOCH_A, "cuenta_a", None),
            "sin sesión activa nunca debe aceptarse una respuesta de seguidos"
        );
    }
}
