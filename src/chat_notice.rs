//! Modelo y formato en español de avisos estructurados de Twitch (`USERNOTICE`).

use twitch_irc::message::{UserNoticeEvent, UserNoticeMessage};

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
    GiftPaidUpgrade,
    PrimePaidUpgrade {
        plan: SubPlan,
    },
    Raid {
        viewers: u64,
    },
    Announcement {
        color: Option<String>,
    },
    Other(String),
}

impl ChatNotice {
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
                | Self::Other(_)
        )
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

/// Construye en español el texto de un aviso estructurado de Twitch (sin usar `system-msg`,
/// salvo como respaldo para eventos desconocidos).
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
        } => {
            let prefix = if *anonymous { "Un anónimo ha" } else { "ha" };
            format!(
                "{prefix} regalado una suscripción de {} a {recipient}.",
                plan.label()
            )
        }
        ChatNotice::SubMysteryGift {
            plan,
            count,
            anonymous,
        } => {
            let noun = plural_es(*count, "suscripción", "suscripciones");
            let prefix = if *anonymous { "Un anónimo va" } else { "va" };
            format!(
                "{prefix} a regalar {} {noun} de {} a la comunidad.",
                format_thousands_es(*count),
                plan.label()
            )
        }
        ChatNotice::GiftPaidUpgrade => "sigue con la suscripción que le regalaron.".to_string(),
        ChatNotice::PrimePaidUpgrade { plan } => {
            format!("ha pasado de Prime a {}.", plan.label())
        }
        ChatNotice::Raid { viewers } => {
            let noun = plural_es(*viewers, "espectador", "espectadores");
            format!(
                "llega con una raid de {} {noun}.",
                format_thousands_es(*viewers)
            )
        }
        ChatNotice::Announcement { .. } => "Anuncio".to_string(),
        ChatNotice::Other(sys) => sys.clone(),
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

/// Extrae el evento estructurado de un `USERNOTICE` de Twitch.
pub(crate) fn from_usernotice_event(m: &UserNoticeMessage) -> ChatNotice {
    if let Some(notice) = sub_notice(&m.event).or_else(|| gift_notice(&m.event)) {
        return notice;
    }
    match &m.event {
        UserNoticeEvent::Raid { viewer_count, .. } => ChatNotice::Raid {
            viewers: *viewer_count,
        },
        UserNoticeEvent::Announcement { color } => ChatNotice::Announcement {
            color: color.clone(),
        },
        _ => parse_fallback_usernotice(m),
    }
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
        UserNoticeEvent::GiftPaidUpgrade { .. } | UserNoticeEvent::AnonGiftPaidUpgrade { .. } => {
            Some(ChatNotice::GiftPaidUpgrade)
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

fn parse_fallback_usernotice(m: &UserNoticeMessage) -> ChatNotice {
    if m.event_id == "primepaidupgrade" {
        let plan = m
            .source
            .tags
            .0
            .get("msg-param-sub-plan")
            .map(String::as_str)
            .unwrap_or("1000");
        return ChatNotice::PrimePaidUpgrade {
            plan: SubPlan::parse(plan),
        };
    }
    ChatNotice::Other(m.system_message.clone())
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
            format_notice(&ChatNotice::GiftPaidUpgrade),
            "sigue con la suscripción que le regalaron."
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
        assert_eq!(
            format_notice(&ChatNotice::Other("Mensaje cualquiera".into())),
            "Mensaje cualquiera"
        );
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
