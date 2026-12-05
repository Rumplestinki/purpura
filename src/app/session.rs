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

/// Elige el Client ID para iniciar o renovar permisos: reutiliza el de la sesión activa si existe.
fn resolve_login_client_id(
    active_client_id: Option<&str>,
    input: &str,
) -> Result<String, &'static str> {
    if let Some(id) = active_client_id.map(str::trim).filter(|id| !id.is_empty()) {
        return Ok(id.to_string());
    }
    auth::clean_client_id(input)
}

/// Revocar el token anterior solo si había sesión previa con un token distinto.
fn should_revoke_previous(prev: Option<&auth::Session>, next: &auth::Session) -> bool {
    prev.is_some_and(|p| p.access_token != next.access_token)
}

/// Si el ajuste `moderation_tools` aún no estaba fijado (`None`), lo inicializa según los
/// permisos de la sesión restaurada y devuelve `true` para persistirlo.
fn migrate_moderation_pref(cfg: &mut Option<bool>, session_scopes: &[String]) -> bool {
    if cfg.is_none() {
        *cfg = Some(auth::has_any_mod_scope(session_scopes));
        true
    } else {
        false
    }
}

/// Solo navega a «Siguiendo» tras un inicio de sesión nuevo desde Ajustes; si ya había
/// sesión (cambio de permisos), permanece en Ajustes mostrando el aviso.
fn should_navigate_to_following(had_prev_session: bool, on_settings: bool) -> bool {
    !had_prev_session && on_settings
}

impl App {
    pub fn start_login(&mut self) {
        let active_client_id = self.session().map(|s| s.client_id);
        let client_id =
            match resolve_login_client_id(active_client_id.as_deref(), &self.client_id_input) {
                Ok(id) => id,
                Err(msg) => {
                    self.login_state = LoginState::Failed(msg.into());
                    return;
                }
            };
        if active_client_id.is_none() {
            self.client_id_input = client_id.clone();
            if self.cfg.client_id != client_id {
                self.cfg.client_id = client_id.clone();
                self.mark_dirty();
            }
        }
        self.login_attempt = self.login_attempt.wrapping_add(1);
        let attempt = self.login_attempt;
        let scopes = auth::scopes_for(self.moderation_enabled());
        self.login_state = LoginState::Requesting;
        let (b, http) = (self.bridge.clone(), self.http.clone());
        self.bridge.spawn(async move {
            let code = match auth::start_device_flow(&http, &client_id, &scopes).await {
                Ok(c) => c,
                Err(e) => {
                    b.send(Event::Auth(AuthEvent::Done {
                        attempt,
                        result: Err(format!("{e:#}")),
                    }));
                    return;
                }
            };
            b.send(Event::Auth(AuthEvent::Code {
                attempt,
                code: code.clone(),
            }));
            let result = async {
                let tokens = auth::poll_device(&http, &client_id, &scopes, &code).await?;
                auth::session_from_tokens(&http, &client_id, tokens).await
            }
            .await
            .map_err(|e| format!("{e:#}"));
            b.send(Event::Auth(AuthEvent::Done { attempt, result }));
        });
    }

    /// Cancela cualquier inicio de sesión o cambio de permisos en curso sin tocar la sesión activa.
    pub fn cancel_login(&mut self) {
        self.login_attempt = self.login_attempt.wrapping_add(1);
        self.login_state = LoginState::Idle;
    }

    fn start_session_epoch(&mut self) {
        self.session_epoch = self.session_epoch.wrapping_add(1);
        self.alert_state.reset();
    }

    pub fn logout(&mut self) {
        self.login_attempt = self.login_attempt.wrapping_add(1);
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
            AuthEvent::Code { attempt, .. } if attempt != self.login_attempt => {}
            AuthEvent::Code { code, .. } => {
                // La URL de Twitch ya incluye el código del dispositivo.
                let _ = open::that(&code.verification_uri);
                self.login_state = LoginState::Waiting(code);
            }
            AuthEvent::Done { attempt, result } if attempt != self.login_attempt => {
                if let Ok(stale) = result {
                    let http = self.http.clone();
                    self.bridge.spawn(async move {
                        auth::revoke(&http, &stale.client_id, &stale.access_token).await;
                    });
                }
            }
            AuthEvent::Done {
                result: Ok(session),
                ..
            } => {
                let prev = self.session();
                let had_prev = prev.is_some();
                if should_revoke_previous(prev.as_ref(), &session)
                    && let Some(prev) = prev
                {
                    let http = self.http.clone();
                    self.bridge.spawn(async move {
                        auth::revoke(&http, &prev.client_id, &prev.access_token).await;
                    });
                }
                self.notice(format!("Sesión iniciada como {}", session.login));
                self.start_session_epoch();
                self.store.set(Some(session));
                self.login_state = LoginState::Idle;
                if should_navigate_to_following(had_prev, self.page == Page::Settings) {
                    self.navigate(Page::Following);
                }
            }
            AuthEvent::Done { result: Err(e), .. } => self.login_state = LoginState::Failed(e),
            AuthEvent::Restored(outcome) => {
                self.session_checked = true;
                match outcome {
                    auth::RestoreOutcome::Valid { session, changed } => {
                        log::info!("sesión restaurada: {}", session.login);
                        if migrate_moderation_pref(&mut self.cfg.moderation_tools, &session.scopes)
                        {
                            self.mark_dirty();
                        }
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
                        if migrate_moderation_pref(&mut self.cfg.moderation_tools, &session.scopes)
                        {
                            self.mark_dirty();
                        }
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

    #[test]
    fn login_client_id_prefers_active_session_over_input() {
        let active = "gp762nuuoqcoxypju8c569th9wz7q5";
        assert_eq!(
            super::resolve_login_client_id(Some(active), ""),
            Ok(active.to_string()),
            "con sesión activa debe reusar su Client ID aunque la entrada esté vacía"
        );
        assert_eq!(
            super::resolve_login_client_id(None, &format!("  {active}  ")),
            Ok(active.to_string())
        );
        assert!(super::resolve_login_client_id(None, "   ").is_err());
    }

    #[test]
    fn previous_token_is_revoked_only_when_replaced_by_different_token() {
        let make = |tok: &str| crate::auth::Session {
            client_id: "gp762nuuoqcoxypju8c569th9wz7q5".into(),
            access_token: tok.into(),
            refresh_token: None,
            login: "tester".into(),
            user_id: "42".into(),
            scopes: vec!["chat:read".into()],
        };
        let old = make("tok-old");
        let new = make("tok-new");
        let same = make("tok-old");

        assert!(!super::should_revoke_previous(None, &new));
        assert!(super::should_revoke_previous(Some(&old), &new));
        assert!(!super::should_revoke_previous(Some(&old), &same));
    }

    #[test]
    fn restored_session_migrates_moderation_pref_only_when_unset() {
        let base: Vec<String> = crate::auth::BASE_SCOPES
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        let with_mod: Vec<String> = crate::auth::BASE_SCOPES
            .iter()
            .chain(std::iter::once(&crate::auth::MOD_SCOPES[0]))
            .map(|s| (*s).to_string())
            .collect();

        let mut pref = None;
        assert!(super::migrate_moderation_pref(&mut pref, &with_mod));
        assert_eq!(pref, Some(true));

        let mut pref_base = None;
        assert!(super::migrate_moderation_pref(&mut pref_base, &base));
        assert_eq!(pref_base, Some(false));

        // Si ya estaba fijada explícitamente, no se sobreescribe.
        let mut explicit_off = Some(false);
        assert!(!super::migrate_moderation_pref(
            &mut explicit_off,
            &with_mod
        ));
        assert_eq!(explicit_off, Some(false));
    }

    #[test]
    fn auth_events_carry_attempt_id_for_stale_filtering() {
        let ev = super::AuthEvent::Done {
            attempt: 3,
            result: Err("cancelado".into()),
        };
        match ev {
            super::AuthEvent::Done { attempt, .. } => assert_eq!(attempt, 3),
            _ => panic!("se esperaba AuthEvent::Done con attempt"),
        }
    }

    #[test]
    fn only_fresh_login_from_settings_navigates_to_following() {
        assert!(
            super::should_navigate_to_following(false, true),
            "un inicio de sesión nuevo desde Ajustes debe ir a Siguiendo"
        );
        assert!(
            !super::should_navigate_to_following(true, true),
            "un cambio de permisos con sesión previa debe quedarse en Ajustes"
        );
        assert!(!super::should_navigate_to_following(false, false));
        assert!(!super::should_navigate_to_following(true, false));
    }
}
