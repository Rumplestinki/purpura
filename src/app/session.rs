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

#[derive(Debug, PartialEq, Eq)]
enum LoginClientIdSource {
    ActiveSession,
    Bundled,
    CustomInput,
}

#[derive(Debug, PartialEq, Eq)]
struct ResolvedLoginClientId {
    client_id: String,
    source: LoginClientIdSource,
}

/// Elige el Client ID para iniciar o renovar permisos: reutiliza el de la sesión activa si existe,
/// luego el incluido (salvo en modo propio) y, en su defecto, el introducido por el usuario.
fn resolve_login_client_id(
    active_client_id: Option<&str>,
    bundled_client_id: Option<&str>,
    use_custom_client_id: bool,
    input: &str,
) -> Result<ResolvedLoginClientId, &'static str> {
    if let Some(id) = active_client_id.map(str::trim).filter(|id| !id.is_empty()) {
        return Ok(ResolvedLoginClientId {
            client_id: id.to_string(),
            source: LoginClientIdSource::ActiveSession,
        });
    }
    if !use_custom_client_id
        && let Some(id) = bundled_client_id.map(str::trim).filter(|id| !id.is_empty())
    {
        return Ok(ResolvedLoginClientId {
            client_id: id.to_string(),
            source: LoginClientIdSource::Bundled,
        });
    }
    auth::clean_client_id(input).map(|client_id| ResolvedLoginClientId {
        client_id,
        source: LoginClientIdSource::CustomInput,
    })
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

/// Solo aplica el resultado de la restauración al arrancar si nadie cambió la sesión entre medias.
fn should_apply_restored(expected_version: u64, current_version: u64) -> bool {
    expected_version == current_version
}

#[derive(Debug, PartialEq, Eq)]
enum RestoredEffect {
    /// El evento quedó obsoleto por un cambio manual previo; se ignora por completo.
    Ignored,
    /// Sesión restaurada y aplicada al `store`.
    Applied { migrated_moderation: bool },
    /// Sesión guardada confirmada como inválida y eliminada de disco.
    Invalidated,
}

fn apply_restored_outcome(
    store: &auth::SessionStore,
    moderation_tools: &mut Option<bool>,
    expected_version: u64,
    outcome: auth::RestoreOutcome,
) -> RestoredEffect {
    let current_version = store.version();
    if !should_apply_restored(expected_version, current_version) {
        log::debug!(
            "restauración tardía ignorada (versión esperada {expected_version} != {current_version})"
        );
        return RestoredEffect::Ignored;
    }
    match outcome {
        auth::RestoreOutcome::Valid { session, changed } => {
            let login = session.login.clone();
            let scopes = session.scopes.clone();
            if changed {
                if !store.set_if_version(expected_version, Some(session)) {
                    log::debug!(
                        "restauración tardía ignorada para {login}: la sesión cambió antes de aplicarla"
                    );
                    return RestoredEffect::Ignored;
                }
            } else {
                store.set_loaded(session);
            }
            log::info!("sesión restaurada: {login}");
            let migrated_moderation = migrate_moderation_pref(moderation_tools, &scopes);
            RestoredEffect::Applied {
                migrated_moderation,
            }
        }
        auth::RestoreOutcome::Unchecked { session, reason } => {
            log::warn!(
                "no se pudo comprobar la sesión al arrancar ({reason}); se conserva la guardada"
            );
            let migrated_moderation = migrate_moderation_pref(moderation_tools, &session.scopes);
            store.set_loaded(session);
            RestoredEffect::Applied {
                migrated_moderation,
            }
        }
        auth::RestoreOutcome::Invalid(reason) => {
            if !store.delete_disk_if_version(expected_version) {
                log::debug!(
                    "borrado de sesión inválida ignorado: la sesión cambió antes de aplicarlo"
                );
                return RestoredEffect::Ignored;
            }
            log::warn!("sesión guardada rechazada por Twitch: {reason}");
            RestoredEffect::Invalidated
        }
    }
}

/// Resuelve el Client ID de inicio de sesión. Si sale del campo, lo normaliza y lo guarda en la
/// configuración con el modo propio activado, para que una versión posterior con Client ID
/// incluido siga usándolo. Devuelve `(client_id, dirty)`.
fn prepare_login_client_id(
    active_client_id: Option<&str>,
    bundled_client_id: Option<&str>,
    cfg: &mut crate::config::Config,
    client_id_input: &mut String,
) -> Result<(String, bool), &'static str> {
    let resolved = resolve_login_client_id(
        active_client_id,
        bundled_client_id,
        cfg.use_custom_client_id,
        client_id_input,
    )?;
    if resolved.source != LoginClientIdSource::CustomInput {
        return Ok((resolved.client_id, false));
    }
    client_id_input.clone_from(&resolved.client_id);
    let dirty = !cfg.use_custom_client_id || cfg.client_id != resolved.client_id;
    cfg.client_id.clone_from(&resolved.client_id);
    cfg.use_custom_client_id = true;
    Ok((resolved.client_id, dirty))
}

impl App {
    pub fn start_login(&mut self) {
        let active_client_id = self.session().map(|s| s.client_id);
        let bundled = auth::bundled_client_id();
        let (client_id, dirty) = match prepare_login_client_id(
            active_client_id.as_deref(),
            bundled.as_deref(),
            &mut self.cfg,
            &mut self.client_id_input,
        ) {
            Ok(res) => res,
            Err(msg) => {
                self.login_state = LoginState::Failed(msg.into());
                return;
            }
        };
        if dirty {
            self.mark_dirty();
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
        self.home.clear();
        self.following_extra.clear();
        self.top_games = super::Loadable::Idle;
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
            self.home.clear();
            self.following_extra.clear();
            self.top_games = super::Loadable::Idle;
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
                self.home.clear();
                self.following_extra.clear();
                self.top_games = super::Loadable::Idle;
                self.store.set(Some(session));
                self.login_state = LoginState::Idle;
                if should_navigate_to_following(had_prev, self.page == Page::Settings) {
                    self.navigate(Page::Following);
                }
            }
            AuthEvent::Done { result: Err(e), .. } => self.login_state = LoginState::Failed(e),
            AuthEvent::Restored {
                expected_version,
                outcome,
            } => {
                self.session_checked = true;
                match apply_restored_outcome(
                    &self.store,
                    &mut self.cfg.moderation_tools,
                    expected_version,
                    outcome,
                ) {
                    RestoredEffect::Ignored => {}
                    RestoredEffect::Applied {
                        migrated_moderation,
                    } => {
                        if migrated_moderation {
                            self.mark_dirty();
                        }
                        self.start_session_epoch();
                    }
                    RestoredEffect::Invalidated => {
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
    fn login_client_id_prefers_active_session_then_bundled_or_custom() {
        let active = "abcdefghijklmnopqrstuvwxyz0123";
        let bundled = "bundledclientidtest01234567890";
        let custom = "customclientidtest0123456789ab";

        assert_eq!(
            super::resolve_login_client_id(Some(active), Some(bundled), false, ""),
            Ok(super::ResolvedLoginClientId {
                client_id: active.to_string(),
                source: super::LoginClientIdSource::ActiveSession,
            }),
            "con sesión activa debe reusar su Client ID aunque haya incluido y entrada vacía"
        );
        assert_eq!(
            super::resolve_login_client_id(None, Some(bundled), false, custom),
            Ok(super::ResolvedLoginClientId {
                client_id: bundled.to_string(),
                source: super::LoginClientIdSource::Bundled,
            }),
            "con modo propio apagado debe usar el Client ID incluido sin leer la entrada"
        );
        assert_eq!(
            super::resolve_login_client_id(None, Some(bundled), true, &format!("  {custom}  ")),
            Ok(super::ResolvedLoginClientId {
                client_id: custom.to_string(),
                source: super::LoginClientIdSource::CustomInput,
            }),
            "con modo propio encendido debe validar la entrada propia"
        );
        assert!(
            super::resolve_login_client_id(None, Some(bundled), true, "   ").is_err(),
            "con modo propio encendido y entrada vacía no debe usar el incluido"
        );
        assert_eq!(
            super::resolve_login_client_id(None, None, false, &format!("  {active}  ")),
            Ok(super::ResolvedLoginClientId {
                client_id: active.to_string(),
                source: super::LoginClientIdSource::CustomInput,
            })
        );
        assert!(super::resolve_login_client_id(None, None, false, "   ").is_err());
    }

    #[test]
    fn custom_login_without_bundled_persists_flag_and_survives_bundled_upgrade() {
        let custom = "customclientidtest0123456789ab";
        let bundled = "bundledclientidtest01234567890";
        let mut cfg = crate::config::Config::default();
        let mut input = format!("  {custom}  ");

        let (client_id, dirty) = super::prepare_login_client_id(None, None, &mut cfg, &mut input)
            .expect("debe aceptar un Client ID válido pegado sin ID incluido");
        assert_eq!(client_id, custom);
        assert_eq!(input, custom);
        assert!(dirty, "el primer guardado debe marcar la config como sucia");
        assert_eq!(cfg.client_id, custom);
        assert!(
            cfg.use_custom_client_id,
            "aceptar un Client ID pegado debe activar use_custom_client_id"
        );

        // Tras actualizar a una versión con Client ID incluido, debe seguir usando el propio.
        assert_eq!(
            super::resolve_login_client_id(
                None,
                Some(bundled),
                cfg.use_custom_client_id,
                &cfg.client_id,
            ),
            Ok(super::ResolvedLoginClientId {
                client_id: custom.to_string(),
                source: super::LoginClientIdSource::CustomInput,
            }),
            "con la configuración persistida y un ID incluido, debe resolver CustomInput"
        );
    }

    #[test]
    fn custom_login_marks_dirty_only_when_id_or_mode_changes() {
        let custom = "customclientidtest0123456789ab";
        let mut cfg = crate::config::Config {
            client_id: custom.to_string(),
            use_custom_client_id: true,
            ..Default::default()
        };
        let mut input = custom.to_string();
        let prepare = |cfg: &mut crate::config::Config, input: &mut String| {
            super::prepare_login_client_id(None, None, cfg, input).expect("Client ID válido")
        };

        assert_eq!(prepare(&mut cfg, &mut input), (custom.to_string(), false));

        cfg.use_custom_client_id = false;
        assert_eq!(
            prepare(&mut cfg, &mut input),
            (custom.to_string(), true),
            "activar el modo propio con el mismo ID debe guardar la configuración"
        );
        assert!(cfg.use_custom_client_id);

        let bundled = "bundledclientidtest01234567890";
        let mut bundled_cfg = crate::config::Config::default();
        let mut empty = String::new();
        assert_eq!(
            super::prepare_login_client_id(None, Some(bundled), &mut bundled_cfg, &mut empty),
            Ok((bundled.to_string(), false)),
            "con el ID incluido no se toca la configuración"
        );
        assert!(!bundled_cfg.use_custom_client_id);
        assert!(bundled_cfg.client_id.is_empty());
    }

    #[test]
    fn previous_token_is_revoked_only_when_replaced_by_different_token() {
        let make = |tok: &str| crate::auth::Session {
            client_id: "abcdefghijklmnopqrstuvwxyz0123".into(),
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

    fn temp_session_path(label: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        std::env::temp_dir().join(format!(
            "purpura-session-test-{label}-{}-{nanos}.bin",
            std::process::id()
        ))
    }

    fn make_session(user_id: &str, login: &str, access: &str) -> crate::auth::Session {
        crate::auth::Session {
            client_id: "abcdefghijklmnopqrstuvwxyz0123".into(),
            access_token: access.into(),
            refresh_token: Some("ref-tok".into()),
            login: login.into(),
            user_id: user_id.into(),
            scopes: vec!["chat:read".into()],
        }
    }

    #[test]
    fn should_apply_restored_requires_matching_version() {
        assert!(super::should_apply_restored(0, 0));
        assert!(super::should_apply_restored(3, 3));
        assert!(!super::should_apply_restored(0, 1));
        assert!(!super::should_apply_restored(2, 3));
    }

    #[test]
    fn stale_restored_outcomes_after_manual_login_are_ignored_completely() {
        let path = temp_session_path("stale-restored");
        let store = crate::auth::SessionStore::with_path(path.clone(), None);
        let expected_version = store.version();

        // El usuario inicia sesión a mano antes de que acabe la restauración del arranque.
        let manual = make_session("200", "manual_user", "manual-token");
        store.set(Some(manual.clone()));
        assert!(path.exists());
        let manual_bytes = std::fs::read(&path).expect("leer session.bin manual");
        let version_after_manual = store.version();

        let old = make_session("100", "old_user", "old-token");
        let mut mod_pref = None;

        // 1) Valid { changed: true }
        let effect = super::apply_restored_outcome(
            &store,
            &mut mod_pref,
            expected_version,
            crate::auth::RestoreOutcome::Valid {
                session: old.clone(),
                changed: true,
            },
        );
        assert_eq!(effect, super::RestoredEffect::Ignored);
        assert_eq!(store.get(), Some(manual.clone()));
        assert_eq!(store.version(), version_after_manual);
        assert_eq!(mod_pref, None);
        assert_eq!(
            std::fs::read(&path).expect("session.bin tras Valid changed"),
            manual_bytes
        );

        // 2) Valid { changed: false }
        let effect = super::apply_restored_outcome(
            &store,
            &mut mod_pref,
            expected_version,
            crate::auth::RestoreOutcome::Valid {
                session: old.clone(),
                changed: false,
            },
        );
        assert_eq!(effect, super::RestoredEffect::Ignored);
        assert_eq!(store.get(), Some(manual.clone()));
        assert_eq!(store.version(), version_after_manual);
        assert_eq!(mod_pref, None);
        assert_eq!(
            std::fs::read(&path).expect("session.bin tras Valid unchanged"),
            manual_bytes
        );

        // 3) Unchecked
        let effect = super::apply_restored_outcome(
            &store,
            &mut mod_pref,
            expected_version,
            crate::auth::RestoreOutcome::Unchecked {
                session: old,
                reason: "sin red".into(),
            },
        );
        assert_eq!(effect, super::RestoredEffect::Ignored);
        assert_eq!(store.get(), Some(manual.clone()));
        assert_eq!(store.version(), version_after_manual);
        assert_eq!(mod_pref, None);
        assert_eq!(
            std::fs::read(&path).expect("session.bin tras Unchecked"),
            manual_bytes
        );

        // 4) Invalid: no debe borrar el `session.bin` de la sesión manual.
        let effect = super::apply_restored_outcome(
            &store,
            &mut mod_pref,
            expected_version,
            crate::auth::RestoreOutcome::Invalid("HTTP 401".into()),
        );
        assert_eq!(effect, super::RestoredEffect::Ignored);
        assert_eq!(store.get(), Some(manual));
        assert_eq!(store.version(), version_after_manual);
        assert!(
            path.exists(),
            "un Restored::Invalid tardío no debe borrar session.bin de la sesión manual"
        );
        assert_eq!(
            std::fs::read(&path).expect("session.bin tras Invalid"),
            manual_bytes
        );

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("bin.tmp"));
    }

    #[test]
    fn matching_restored_outcomes_apply_and_delete_when_invalid() {
        let path_valid = temp_session_path("valid-changed");
        let store_valid = crate::auth::SessionStore::with_path(path_valid.clone(), None);
        let renewed = make_session("100", "restored_user", "renewed-token");
        let mut mod_pref = None;

        let effect = super::apply_restored_outcome(
            &store_valid,
            &mut mod_pref,
            0,
            crate::auth::RestoreOutcome::Valid {
                session: renewed.clone(),
                changed: true,
            },
        );
        assert_eq!(
            effect,
            super::RestoredEffect::Applied {
                migrated_moderation: true
            }
        );
        assert_eq!(store_valid.get(), Some(renewed));
        assert!(path_valid.exists());

        let path_unchecked = temp_session_path("unchecked");
        let store_unchecked = crate::auth::SessionStore::with_path(path_unchecked.clone(), None);
        let cached = make_session("101", "cached_user", "cached-token");
        let mut mod_pref_u = Some(false);
        let effect = super::apply_restored_outcome(
            &store_unchecked,
            &mut mod_pref_u,
            0,
            crate::auth::RestoreOutcome::Unchecked {
                session: cached.clone(),
                reason: "timeout".into(),
            },
        );
        assert_eq!(
            effect,
            super::RestoredEffect::Applied {
                migrated_moderation: false
            }
        );
        assert_eq!(store_unchecked.get(), Some(cached));
        assert!(!path_unchecked.exists());

        let path_invalid = temp_session_path("invalid");
        std::fs::write(&path_invalid, b"stale-session").expect("escribir archivo previo");
        let store_invalid = crate::auth::SessionStore::with_path(path_invalid.clone(), None);
        let mut mod_pref_i = None;
        let effect = super::apply_restored_outcome(
            &store_invalid,
            &mut mod_pref_i,
            0,
            crate::auth::RestoreOutcome::Invalid("HTTP 401".into()),
        );
        assert_eq!(effect, super::RestoredEffect::Invalidated);
        assert!(store_invalid.get().is_none());
        assert!(!path_invalid.exists());

        let _ = std::fs::remove_file(&path_valid);
        let _ = std::fs::remove_file(path_valid.with_extension("bin.tmp"));
        let _ = std::fs::remove_file(&path_unchecked);
        let _ = std::fs::remove_file(&path_invalid);
    }

    #[test]
    fn restored_auth_event_carries_expected_version() {
        let ev = super::AuthEvent::Restored {
            expected_version: 7,
            outcome: crate::auth::RestoreOutcome::Invalid("caducó".into()),
        };
        match ev {
            super::AuthEvent::Restored {
                expected_version, ..
            } => assert_eq!(expected_version, 7),
            _ => panic!("se esperaba AuthEvent::Restored con expected_version"),
        }
    }
}
