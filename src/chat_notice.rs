//! Modelo y formato en español de avisos estructurados de Twitch (`USERNOTICE`).
//!
//! Los textos salen siempre de las etiquetas `msg-param-*`, nunca de `system-msg` (Twitch lo
//! manda en inglés): un aviso de un tipo que Purpura aún no traduce no tiene texto.

use std::sync::Mutex;

use twitch_irc::message::{UserNoticeEvent, UserNoticeMessage};

/// `msg-id` de los avisos que llegan de otro canal en el chat compartido.
const SHARED_CHAT: &str = "sharedchatnotice";
/// Tope de `msg-id` desconocidos distintos que se anotan en el registro por sesión.
const MAX_LOGGED_UNKNOWN: usize = 32;

/// Plan de suscripción de Twitch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubPlan {
    Prime,
    Tier1,
    Tier2,
    Tier3,
    Other(String),
}

impl SubPlan {
    pub fn parse(raw: &str) -> Self {
        if raw.eq_ignore_ascii_case("prime") {
            Self::Prime
        } else {
            match raw {
                "1000" => Self::Tier1,
                "2000" => Self::Tier2,
                "3000" => Self::Tier3,
                other => Self::Other(other.to_string()),
            }
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Prime => "Prime",
            Self::Tier1 => "Nivel 1",
            Self::Tier2 => "Nivel 2",
            Self::Tier3 => "Nivel 3",
            Self::Other(raw) => raw.as_str(),
        }
    }
}

/// Datos estructurados de un aviso de Twitch (`USERNOTICE`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatNotice {
    Sub {
        plan: SubPlan,
    },
    Resub {
        plan: SubPlan,
        cumulative_months: u64,
        streak_months: Option<u64>,
    },
    SubGift {
        plan: SubPlan,
        recipient: String,
        anonymous: bool,
    },
    SubMysteryGift {
        plan: SubPlan,
        count: u64,
        anonymous: bool,
    },
    /// Sigue con una suscripción regalada; `gifter` es quien se la regaló, si se sabe.
    GiftPaidUpgrade {
        gifter: Option<String>,
    },
    PrimePaidUpgrade {
        plan: SubPlan,
    },
    /// Devuelve una suscripción regalada: `prior_gifter` se la regaló (`None` = un anónimo) y
    /// `recipient` recibe la nueva (`None` = la comunidad).
    PayForward {
        prior_gifter: Option<String>,
        recipient: Option<String>,
    },
    Raid {
        viewers: u64,
    },
    /// El canal ha cancelado la raid que iba a hacer.
    Unraid,
    Announcement {
        color: Option<String>,
    },
    /// Racha de visualizaciones: `user` ha visto `streams` directos seguidos y gana `points`
    /// puntos de canal.
    WatchStreak {
        user: String,
        streams: u64,
        points: Option<u64>,
    },
    /// Insignia de bits conseguida al llegar a `threshold` bits.
    BitsBadgeTier {
        threshold: u64,
    },
    /// Primer mensaje en el chat del canal (ritual `new_chatter`).
    NewChatter,
    /// Un Cheer que reparte recompensas entre `count` personas del chat.
    RewardGift {
        count: u64,
    },
    /// Donación benéfica: `amount` ya formateada («10,50 USD») para la organización `charity`.
    CharityDonation {
        amount: String,
        charity: String,
    },
    /// Tipo de aviso que Purpura aún no traduce: no se dibuja (sólo el mensaje, si lo trae).
    Unknown {
        msg_id: String,
    },
}

impl ChatNotice {
    /// Indica si el aviso se dibuja como tarjeta (los de tipo desconocido no).
    pub fn has_card(&self) -> bool {
        !matches!(self, Self::Unknown { .. })
    }

    /// Indica si el nombre del autor se muestra en negrita delante del texto en la cabecera.
    pub fn shows_sender_in_header(&self) -> bool {
        !matches!(
            self,
            Self::SubGift {
                anonymous: true,
                ..
            } | Self::SubMysteryGift {
                anonymous: true,
                ..
            } | Self::Announcement { .. }
                | Self::Unraid
                | Self::Unknown { .. }
        )
    }

    /// Título en negrita entre la cabecera y el texto, como en Twitch.
    pub fn title(&self) -> Option<&'static str> {
        match self {
            Self::WatchStreak { .. } => Some("¡Racha de visualizaciones conseguida!"),
            _ => None,
        }
    }

    /// Puntos de canal ganados con el aviso (se muestran como «+450» en la cabecera).
    pub fn points(&self) -> Option<u64> {
        match self {
            Self::WatchStreak { points, .. } => *points,
            _ => None,
        }
    }

    /// Plan de suscripción para avisos de suscripción nueva o renovada.
    pub fn subscription_plan(&self) -> Option<&SubPlan> {
        match self {
            Self::Sub { plan } | Self::Resub { plan, .. } => Some(plan),
            _ => None,
        }
    }
}

/// Formatea un entero con separador de miles con punto (estilo español): `1234` → `"1.234"`.
pub fn format_thousands_es(n: u64) -> String {
    let digits = n.to_string();
    let len = digits.len();
    let mut out = String::with_capacity(len + len / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            out.push('.');
        }
        out.push(ch);
    }
    out
}

fn plural_es<'a>(n: u64, singular: &'a str, plural: &'a str) -> &'a str {
    if n == 1 { singular } else { plural }
}

/// Construye en español el texto de un aviso estructurado de Twitch, sólo con sus datos
/// (`msg-param-*`), nunca con `system-msg`. Los avisos desconocidos no tienen texto.
pub fn format_notice(notice: &ChatNotice) -> String {
    match notice {
        ChatNotice::Sub { plan } => format!("se ha suscrito con {}.", plan.label()),
        ChatNotice::Resub {
            plan,
            cumulative_months,
            streak_months,
        } => format_resub(plan, *cumulative_months, *streak_months),
        ChatNotice::SubGift {
            plan,
            recipient,
            anonymous,
        } => format_sub_gift(plan, recipient, *anonymous),
        ChatNotice::SubMysteryGift {
            plan,
            count,
            anonymous,
        } => format_mystery_gift(plan, *count, *anonymous),
        ChatNotice::GiftPaidUpgrade { gifter } => format_gift_upgrade(gifter.as_deref()),
        ChatNotice::PrimePaidUpgrade { plan } => format!("ha pasado de Prime a {}.", plan.label()),
        ChatNotice::PayForward {
            prior_gifter,
            recipient,
        } => format_pay_forward(prior_gifter.as_deref(), recipient.as_deref()),
        ChatNotice::Raid { viewers } => format_raid(*viewers),
        ChatNotice::Unraid => "Se ha cancelado la raid.".to_string(),
        ChatNotice::Announcement { .. } => "Anuncio".to_string(),
        ChatNotice::WatchStreak { user, streams, .. } => format_watch_streak(user, *streams),
        ChatNotice::BitsBadgeTier { threshold } => format!(
            "¡ha conseguido la insignia de {} bits!",
            format_thousands_es(*threshold)
        ),
        ChatNotice::NewChatter => "¡es nuevo en el chat! Saluda.".to_string(),
        ChatNotice::RewardGift { count } => format_reward_gift(*count),
        ChatNotice::CharityDonation { amount, charity } => {
            format!("ha donado {amount} para {charity}.")
        }
        ChatNotice::Unknown { .. } => String::new(),
    }
}

fn format_resub(plan: &SubPlan, cumulative_months: u64, streak_months: Option<u64>) -> String {
    let months_word = plural_es(cumulative_months, "mes", "meses");
    let mut text = format!(
        "se ha suscrito con {}. ¡Lleva {} {months_word}!",
        plan.label(),
        format_thousands_es(cumulative_months),
    );
    if let Some(streak) = streak_months.filter(|&s| s > 0) {
        let streak_word = plural_es(streak, "mes", "meses");
        text.push_str(&format!(
            " Racha de {} {streak_word}.",
            format_thousands_es(streak),
        ));
    }
    text
}

fn format_sub_gift(plan: &SubPlan, recipient: &str, anonymous: bool) -> String {
    let prefix = if anonymous { "Un anónimo ha" } else { "ha" };
    format!(
        "{prefix} regalado una suscripción de {} a {recipient}.",
        plan.label()
    )
}

fn format_mystery_gift(plan: &SubPlan, count: u64, anonymous: bool) -> String {
    let noun = plural_es(count, "suscripción", "suscripciones");
    let prefix = if anonymous { "Un anónimo va" } else { "va" };
    format!(
        "{prefix} a regalar {} {noun} de {} a la comunidad.",
        format_thousands_es(count),
        plan.label()
    )
}

fn format_gift_upgrade(gifter: Option<&str>) -> String {
    match gifter {
        Some(name) => format!("sigue con la suscripción de regalo que le hizo {name}."),
        None => "sigue con la suscripción que le regalaron.".to_string(),
    }
}

fn format_pay_forward(prior_gifter: Option<&str>, recipient: Option<&str>) -> String {
    let gifter = prior_gifter.unwrap_or("un anónimo");
    let target = recipient.map_or_else(|| "a la comunidad".to_string(), |r| format!("a {r}"));
    format!("devuelve el regalo de suscripción que le hizo {gifter} {target}.")
}

fn format_raid(viewers: u64) -> String {
    let noun = plural_es(viewers, "espectador", "espectadores");
    format!(
        "llega con una raid de {} {noun}.",
        format_thousands_es(viewers)
    )
}

fn format_watch_streak(user: &str, streams: u64) -> String {
    let noun = plural_es(streams, "stream", "streams");
    format!(
        "¡{user} ha logrado una racha de {} {noun}!",
        format_thousands_es(streams)
    )
}

fn format_reward_gift(count: u64) -> String {
    let noun = plural_es(count, "persona", "personas");
    format!(
        "¡Su Cheer ha repartido recompensas entre {} {noun} del chat!",
        format_thousands_es(count)
    )
}

/// Importe en formato español: `amount` en la unidad menor con `exponent` decimales
/// (`1050`, `2`, `"USD"` → `"10,50 USD"`; sin céntimos, `"5 USD"`).
fn format_money_es(amount: u64, exponent: u32, currency: &str) -> String {
    let digits = exponent.min(6);
    let scale = 10u64.pow(digits);
    let mut text = format_thousands_es(amount / scale);
    let cents = amount % scale;
    if cents > 0 {
        text.push_str(&format!(",{cents:0width$}", width = digits as usize));
    }
    if !currency.is_empty() {
        text.push(' ');
        text.push_str(currency);
    }
    text
}

/// Extrae el evento estructurado de un `USERNOTICE` de Twitch.
pub(crate) fn from_usernotice_event(m: &UserNoticeMessage) -> ChatNotice {
    sub_notice(&m.event)
        .or_else(|| gift_notice(&m.event))
        .or_else(|| event_notice(&m.event))
        .unwrap_or_else(|| parse_fallback_usernotice(m))
}

/// Suscripción nueva o renovada.
fn sub_notice(event: &UserNoticeEvent) -> Option<ChatNotice> {
    match event {
        UserNoticeEvent::SubOrResub {
            is_resub: false,
            sub_plan,
            ..
        } => Some(ChatNotice::Sub {
            plan: SubPlan::parse(sub_plan),
        }),
        UserNoticeEvent::SubOrResub {
            is_resub: true,
            cumulative_months,
            streak_months,
            sub_plan,
            ..
        } => Some(ChatNotice::Resub {
            plan: SubPlan::parse(sub_plan),
            cumulative_months: *cumulative_months,
            streak_months: *streak_months,
        }),
        _ => None,
    }
}

/// Suscripciones regaladas, a una persona o a la comunidad, y su continuación.
fn gift_notice(event: &UserNoticeEvent) -> Option<ChatNotice> {
    match event {
        UserNoticeEvent::SubGift {
            is_sender_anonymous,
            recipient,
            sub_plan,
            ..
        } => Some(ChatNotice::SubGift {
            plan: SubPlan::parse(sub_plan),
            recipient: recipient.name.clone(),
            anonymous: *is_sender_anonymous,
        }),
        UserNoticeEvent::SubMysteryGift {
            mass_gift_count,
            sub_plan,
            ..
        } => Some(mystery_gift(sub_plan, *mass_gift_count, false)),
        UserNoticeEvent::AnonSubMysteryGift {
            mass_gift_count,
            sub_plan,
        } => Some(mystery_gift(sub_plan, *mass_gift_count, true)),
        UserNoticeEvent::GiftPaidUpgrade { gifter_name, .. } => Some(ChatNotice::GiftPaidUpgrade {
            gifter: Some(gifter_name.clone()),
        }),
        UserNoticeEvent::AnonGiftPaidUpgrade { .. } => {
            Some(ChatNotice::GiftPaidUpgrade { gifter: None })
        }
        _ => None,
    }
}

fn mystery_gift(sub_plan: &str, count: u64, anonymous: bool) -> ChatNotice {
    ChatNotice::SubMysteryGift {
        plan: SubPlan::parse(sub_plan),
        count,
        anonymous,
    }
}

/// Raids, anuncios, recién llegados e insignias de bits (los que `twitch_irc` ya entiende).
fn event_notice(event: &UserNoticeEvent) -> Option<ChatNotice> {
    match event {
        UserNoticeEvent::Raid { viewer_count, .. } => Some(ChatNotice::Raid {
            viewers: *viewer_count,
        }),
        UserNoticeEvent::Announcement { color } => Some(ChatNotice::Announcement {
            color: color.clone(),
        }),
        UserNoticeEvent::Ritual { ritual_name } if ritual_name == "new_chatter" => {
            Some(ChatNotice::NewChatter)
        }
        UserNoticeEvent::BitsBadgeTier { threshold } => Some(ChatNotice::BitsBadgeTier {
            threshold: *threshold,
        }),
        _ => None,
    }
}

/// Avisos que `twitch_irc` no interpreta: se leen de sus etiquetas `msg-param-*`.
fn parse_fallback_usernotice(m: &UserNoticeMessage) -> ChatNotice {
    let notice = match m.event_id.as_str() {
        "primepaidupgrade" => Some(ChatNotice::PrimePaidUpgrade {
            plan: SubPlan::parse(tag(m, "msg-param-sub-plan").unwrap_or("1000")),
        }),
        "viewermilestone" => watch_streak(m),
        "unraid" => Some(ChatNotice::Unraid),
        "rewardgift" => {
            tag_u64(m, "msg-param-selected-count").map(|count| ChatNotice::RewardGift { count })
        }
        "communitypayforward" => Some(pay_forward(m, None)),
        "standardpayforward" => Some(pay_forward(
            m,
            tag(m, "msg-param-recipient-display-name").map(str::to_string),
        )),
        "charitydonation" => charity_donation(m),
        SHARED_CHAT => return shared_chat_notice(m),
        _ => None,
    };
    notice.unwrap_or_else(|| unknown_notice(&m.event_id))
}

/// Valor no vacío de una etiqueta del `USERNOTICE`.
fn tag<'a>(m: &'a UserNoticeMessage, key: &str) -> Option<&'a str> {
    m.source
        .tags
        .0
        .get(key)
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
}

fn tag_u64(m: &UserNoticeMessage, key: &str) -> Option<u64> {
    tag(m, key)?.parse().ok()
}

fn watch_streak(m: &UserNoticeMessage) -> Option<ChatNotice> {
    if tag(m, "msg-param-category") != Some("watch-streak") {
        return None;
    }
    Some(ChatNotice::WatchStreak {
        user: m.sender.name.clone(),
        streams: tag_u64(m, "msg-param-value")?,
        points: tag_u64(m, "msg-param-copoReward"),
    })
}

fn pay_forward(m: &UserNoticeMessage, recipient: Option<String>) -> ChatNotice {
    let anonymous = tag(m, "msg-param-prior-gifter-anonymous") == Some("true");
    let prior_gifter = tag(m, "msg-param-prior-gifter-display-name")
        .filter(|_| !anonymous)
        .map(str::to_string);
    ChatNotice::PayForward {
        prior_gifter,
        recipient,
    }
}

fn charity_donation(m: &UserNoticeMessage) -> Option<ChatNotice> {
    let amount = tag_u64(m, "msg-param-donation-amount")?;
    let exponent = tag(m, "msg-param-exponent")
        .and_then(|e| e.parse::<u32>().ok())
        .unwrap_or(0);
    let currency = tag(m, "msg-param-donation-currency").unwrap_or_default();
    Some(ChatNotice::CharityDonation {
        amount: format_money_es(amount, exponent, currency),
        charity: tag(m, "msg-param-charity-name")?.to_string(),
    })
}

/// Aviso de otro canal en el chat compartido: se interpreta como el original
/// (`source-msg-id`), que llega con los mismos `msg-param-*`.
fn shared_chat_notice(m: &UserNoticeMessage) -> ChatNotice {
    let source = tag(m, "source-msg-id").or_else(|| tag(m, "msg-param-source-msg-id"));
    let Some(source) = source.filter(|s| *s != SHARED_CHAT) else {
        return unknown_notice(SHARED_CHAT);
    };
    let mut irc = m.source.clone();
    irc.tags.0.insert("msg-id".into(), source.to_string());
    match UserNoticeMessage::try_from(irc) {
        Ok(original) => from_usernotice_event(&original),
        Err(_) => unknown_notice(&format!("{SHARED_CHAT}/{source}")),
    }
}

/// Aviso sin traducir: se anota su `msg-id` una sola vez por sesión para poder añadirlo.
fn unknown_notice(msg_id: &str) -> ChatNotice {
    log_unknown_once(msg_id);
    ChatNotice::Unknown {
        msg_id: msg_id.to_string(),
    }
}

fn log_unknown_once(msg_id: &str) {
    static LOGGED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let Ok(mut logged) = LOGGED.lock() else {
        return;
    };
    if logged.len() >= MAX_LOGGED_UNKNOWN || logged.iter().any(|id| id == msg_id) {
        return;
    }
    logged.push(msg_id.to_string());
    let shown: String = msg_id.chars().take(64).collect();
    log::info!("aviso de Twitch sin traducir: msg-id={shown}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sub_plan_labels_match_spanish_tiers() {
        assert_eq!(SubPlan::parse("Prime").label(), "Prime");
        assert_eq!(SubPlan::parse("1000").label(), "Nivel 1");
        assert_eq!(SubPlan::parse("2000").label(), "Nivel 2");
        assert_eq!(SubPlan::parse("3000").label(), "Nivel 3");
        assert_eq!(SubPlan::parse("Custom").label(), "Custom");
    }

    #[test]
    fn format_notice_renders_every_event_in_spanish() {
        assert_eq!(
            format_notice(&ChatNotice::Sub {
                plan: SubPlan::Prime
            }),
            "se ha suscrito con Prime."
        );
        assert_eq!(
            format_notice(&ChatNotice::Sub {
                plan: SubPlan::Tier2
            }),
            "se ha suscrito con Nivel 2."
        );

        assert_eq!(
            format_notice(&ChatNotice::Resub {
                plan: SubPlan::Tier1,
                cumulative_months: 4,
                streak_months: None,
            }),
            "se ha suscrito con Nivel 1. ¡Lleva 4 meses!"
        );
        assert_eq!(
            format_notice(&ChatNotice::Resub {
                plan: SubPlan::Tier1,
                cumulative_months: 1,
                streak_months: Some(1),
            }),
            "se ha suscrito con Nivel 1. ¡Lleva 1 mes! Racha de 1 mes."
        );
        assert_eq!(
            format_notice(&ChatNotice::Resub {
                plan: SubPlan::Tier3,
                cumulative_months: 12,
                streak_months: Some(2),
            }),
            "se ha suscrito con Nivel 3. ¡Lleva 12 meses! Racha de 2 meses."
        );

        assert_eq!(
            format_notice(&ChatNotice::SubGift {
                plan: SubPlan::Tier1,
                recipient: "Carlos".into(),
                anonymous: false,
            }),
            "ha regalado una suscripción de Nivel 1 a Carlos."
        );
        assert_eq!(
            format_notice(&ChatNotice::SubGift {
                plan: SubPlan::Tier2,
                recipient: "Lucía".into(),
                anonymous: true,
            }),
            "Un anónimo ha regalado una suscripción de Nivel 2 a Lucía."
        );

        assert_eq!(
            format_notice(&ChatNotice::SubMysteryGift {
                plan: SubPlan::Tier1,
                count: 5,
                anonymous: false,
            }),
            "va a regalar 5 suscripciones de Nivel 1 a la comunidad."
        );
        assert_eq!(
            format_notice(&ChatNotice::SubMysteryGift {
                plan: SubPlan::Tier1,
                count: 1,
                anonymous: false,
            }),
            "va a regalar 1 suscripción de Nivel 1 a la comunidad."
        );
        assert_eq!(
            format_notice(&ChatNotice::SubMysteryGift {
                plan: SubPlan::Tier1,
                count: 5,
                anonymous: true,
            }),
            "Un anónimo va a regalar 5 suscripciones de Nivel 1 a la comunidad."
        );
        assert_eq!(
            format_notice(&ChatNotice::SubMysteryGift {
                plan: SubPlan::Tier3,
                count: 1,
                anonymous: true,
            }),
            "Un anónimo va a regalar 1 suscripción de Nivel 3 a la comunidad."
        );

        assert_eq!(
            format_notice(&ChatNotice::GiftPaidUpgrade { gifter: None }),
            "sigue con la suscripción que le regalaron."
        );
        assert_eq!(
            format_notice(&ChatNotice::GiftPaidUpgrade {
                gifter: Some("Marta".into())
            }),
            "sigue con la suscripción de regalo que le hizo Marta."
        );
        assert_eq!(
            format_notice(&ChatNotice::PrimePaidUpgrade {
                plan: SubPlan::Tier1
            }),
            "ha pasado de Prime a Nivel 1."
        );

        assert_eq!(
            format_notice(&ChatNotice::Raid { viewers: 1234 }),
            "llega con una raid de 1.234 espectadores."
        );
        assert_eq!(
            format_notice(&ChatNotice::Raid { viewers: 1 }),
            "llega con una raid de 1 espectador."
        );
        assert_eq!(
            format_notice(&ChatNotice::Raid { viewers: 1_000_000 }),
            "llega con una raid de 1.000.000 espectadores."
        );

        assert_eq!(
            format_notice(&ChatNotice::Announcement {
                color: Some("PURPLE".into())
            }),
            "Anuncio"
        );
    }

    #[test]
    fn format_notice_renders_community_events_in_spanish() {
        assert_eq!(
            format_notice(&ChatNotice::WatchStreak {
                user: "met4lix".into(),
                streams: 120,
                points: Some(450),
            }),
            "¡met4lix ha logrado una racha de 120 streams!"
        );
        assert_eq!(
            format_notice(&ChatNotice::WatchStreak {
                user: "Ana".into(),
                streams: 1,
                points: None,
            }),
            "¡Ana ha logrado una racha de 1 stream!"
        );
        assert_eq!(
            format_notice(&ChatNotice::BitsBadgeTier { threshold: 1000 }),
            "¡ha conseguido la insignia de 1.000 bits!"
        );
        assert_eq!(
            format_notice(&ChatNotice::NewChatter),
            "¡es nuevo en el chat! Saluda."
        );
        assert_eq!(
            format_notice(&ChatNotice::Unraid),
            "Se ha cancelado la raid."
        );
        assert_eq!(
            format_notice(&ChatNotice::RewardGift { count: 5 }),
            "¡Su Cheer ha repartido recompensas entre 5 personas del chat!"
        );
        assert_eq!(
            format_notice(&ChatNotice::RewardGift { count: 1 }),
            "¡Su Cheer ha repartido recompensas entre 1 persona del chat!"
        );
        assert_eq!(
            format_notice(&ChatNotice::PayForward {
                prior_gifter: Some("Marta".into()),
                recipient: None,
            }),
            "devuelve el regalo de suscripción que le hizo Marta a la comunidad."
        );
        assert_eq!(
            format_notice(&ChatNotice::PayForward {
                prior_gifter: None,
                recipient: Some("Pepe".into()),
            }),
            "devuelve el regalo de suscripción que le hizo un anónimo a Pepe."
        );
        assert_eq!(
            format_notice(&ChatNotice::CharityDonation {
                amount: "10,50 USD".into(),
                charity: "Cruz Roja".into(),
            }),
            "ha donado 10,50 USD para Cruz Roja."
        );
        assert_eq!(
            format_notice(&ChatNotice::Unknown {
                msg_id: "inventado".into()
            }),
            ""
        );
    }

    #[test]
    fn only_known_notices_have_cards_titles_and_points() {
        let streak = ChatNotice::WatchStreak {
            user: "Ana".into(),
            streams: 3,
            points: Some(450),
        };
        assert!(streak.has_card() && streak.shows_sender_in_header());
        assert_eq!(
            streak.title(),
            Some("¡Racha de visualizaciones conseguida!")
        );
        assert_eq!(streak.points(), Some(450));

        let unknown = ChatNotice::Unknown {
            msg_id: "inventado".into(),
        };
        assert!(!unknown.has_card() && !unknown.shows_sender_in_header());
        assert_eq!(unknown.title(), None);
        assert!(!ChatNotice::Unraid.shows_sender_in_header());
        assert_eq!(ChatNotice::NewChatter.points(), None);
    }

    #[test]
    fn subscription_plan_identifies_new_and_renewed_subs_only() {
        for plan in [
            SubPlan::Prime,
            SubPlan::Tier1,
            SubPlan::Tier2,
            SubPlan::Tier3,
        ] {
            let sub = ChatNotice::Sub { plan: plan.clone() };
            assert_eq!(sub.subscription_plan(), Some(&plan));

            let resub = ChatNotice::Resub {
                plan: plan.clone(),
                cumulative_months: 4,
                streak_months: Some(2),
            };
            assert_eq!(resub.subscription_plan(), Some(&plan));
        }

        let non_subs = [
            ChatNotice::SubGift {
                plan: SubPlan::Tier1,
                recipient: "Pepe".into(),
                anonymous: false,
            },
            ChatNotice::Raid { viewers: 50 },
            ChatNotice::Announcement { color: None },
            ChatNotice::NewChatter,
            ChatNotice::Unknown {
                msg_id: "otro".into(),
            },
        ];
        for notice in &non_subs {
            assert_eq!(notice.subscription_plan(), None, "{notice:?}");
        }
    }

    #[test]
    fn money_uses_spanish_decimals_and_thousands() {
        assert_eq!(format_money_es(500, 2, "USD"), "5 USD");
        assert_eq!(format_money_es(1050, 2, "EUR"), "10,50 EUR");
        assert_eq!(format_money_es(123_456, 2, "USD"), "1.234,56 USD");
        assert_eq!(format_money_es(1005, 2, "USD"), "10,05 USD");
        assert_eq!(format_money_es(25, 0, ""), "25");
        // Un exponente absurdo no desborda.
        assert_eq!(format_money_es(7, 40, "USD"), "0,000007 USD");
    }

    #[test]
    fn format_notice_applies_spanish_thousands_to_months_and_gift_counts() {
        assert_eq!(
            format_notice(&ChatNotice::Resub {
                plan: SubPlan::Tier1,
                cumulative_months: 1200,
                streak_months: Some(1000),
            }),
            "se ha suscrito con Nivel 1. ¡Lleva 1.200 meses! Racha de 1.000 meses."
        );
        assert_eq!(
            format_notice(&ChatNotice::SubMysteryGift {
                plan: SubPlan::Tier1,
                count: 1500,
                anonymous: false,
            }),
            "va a regalar 1.500 suscripciones de Nivel 1 a la comunidad."
        );
    }
}
