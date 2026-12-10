#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Power {
    OnBattery,
    Charging,
    Full,
}
impl Power {
    pub fn label(self) -> &'static str {
        match self {
            Self::OnBattery => "sur batterie",
            Self::Charging => "en charge",
            Self::Full => "charge complète",
        }
    }
}
pub const PRO_X_NAME: &str = "PRO X Wireless Gaming Headset";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Percent(u8),
    /// Valeur du champ batterie de la réponse JBL, avec son indicateur de charge.
    JblFlip3 {
        percent: u8,
        charging: bool,
    },
    Voltage(u16),
    /// Résultat brut de la commande ADC du PRO X 046D:0ABA.
    ProXReading {
        mv: u16,
        mode: Power,
    },
    /// Projection pour l'affichage seulement, jamais écrite dans l'historique.
    Estimated {
        percent: u8,
        mv: u16,
    },
    Label(String),
    Cached {
        value: Box<State>,
        observed_at: u64,
    },
    Offline,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sample {
    pub name: String,
    pub link: String,
    pub state: State,
}

impl State {
    pub fn readable(&self) -> String {
        match self {
            Self::Percent(n) => format!("{n} %"),
            Self::JblFlip3 { percent, charging } if *percent <= 100 => format!(
                "{percent} % · {}/5 · {}",
                five_bars(*percent),
                if *charging {
                    "en charge"
                } else {
                    "sur batterie"
                }
            ),
            Self::JblFlip3 { .. } => "Niveau indisponible".into(),
            Self::Voltage(mv) => format!(
                "{},{:03} V · Pourcentage indisponible",
                mv / 1000,
                mv % 1000
            ),
            Self::ProXReading { mv, mode } => {
                format!("{} · {},{:03} V", mode.label(), mv / 1000, mv % 1000)
            }
            Self::Estimated { percent, mv } => format!(
                "≈ {percent} % estimés{} · {},{:03} V · profil G HUB",
                if *percent <= 20 {
                    " · À recharger"
                } else {
                    ""
                },
                mv / 1000,
                mv % 1000
            ),
            Self::Label(s) => s.clone(),
            Self::Cached { value, observed_at } => format!(
                "Déconnecté · dernière mesure à {} · {}",
                observed_time(*observed_at),
                value.readable()
            ),
            Self::Offline => "Déconnecté".into(),
            Self::Unavailable => "Niveau indisponible".into(),
        }
    }

    fn measured(&self) -> bool {
        matches!(
            self,
            Self::Percent(0..=100) | Self::Label(_) | Self::Voltage(_) | Self::ProXReading { .. }
        )
    }
}

/// Heure de la dernière vraie mesure, convertie avec le fuseau local Windows.
pub fn five_bars(percent: u8) -> u8 {
    percent.min(100).div_ceil(20)
}
pub fn observed_time(epoch: u64) -> String {
    format_observation(epoch, false)
}
pub fn observed_datetime(epoch: u64) -> String {
    format_observation(epoch, true)
}
fn format_observation(epoch: u64, date: bool) -> String {
    use windows_sys::Win32::{
        Foundation::{FILETIME, SYSTEMTIME},
        System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTimeEx},
    };
    let Some(ticks) = epoch
        .checked_add(11_644_473_600)
        .and_then(|s| s.checked_mul(10_000_000))
    else {
        return "heure inconnue".into();
    };
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    if unsafe { FileTimeToSystemTime(&ft, &mut utc) } == 0 {
        return "heure inconnue".into();
    }
    let (t, suffix) =
        if unsafe { SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &utc, &mut local) } == 0 {
            (utc, " UTC")
        } else {
            (local, "")
        };
    if date {
        format!(
            "{:02}/{:02}/{} à {:02}:{:02}{suffix}",
            t.wDay, t.wMonth, t.wYear, t.wHour, t.wMinute
        )
    } else {
        format!("{:02}:{:02}{suffix}", t.wHour, t.wMinute)
    }
}

pub const ROLES: [&str; 2] = ["Souris Logitech", "Casque Logitech"];

pub fn needs_receiver(win: Option<&Sample>) -> bool {
    !win.is_some_and(|s| s.state.measured() && !s.link.starts_with("USB"))
}

pub struct Chosen {
    pub sample: Sample,
    pub id: Option<u128>,
    pub from_radio: bool,
}

/// Une réponse de déconnexion invalide une mesure USB uniquement si elle
/// provient du même appareil physique, pas seulement du même type d'accessoire.
pub fn select_identified(
    role: usize,
    win: Option<Sample>,
    radio: Option<Sample>,
    last: Option<&Sample>,
    windows_id: Option<u128>,
    radio_id: Option<u128>,
) -> Chosen {
    if let Some(w) = win.as_ref() {
        if w.state.measured() {
            if w.link.starts_with("USB") && windows_id.is_some() && windows_id == radio_id {
                if let Some(r) = radio.as_ref() {
                    if r.state == State::Offline {
                        return Chosen {
                            sample: r.clone(),
                            id: radio_id,
                            from_radio: true,
                        };
                    }
                }
            }
            return Chosen {
                sample: w.clone(),
                id: windows_id,
                from_radio: false,
            };
        }
    }
    if let Some(r) = radio {
        return Chosen {
            sample: r,
            id: radio_id,
            from_radio: true,
        };
    }
    if let Some(w) = win {
        return Chosen {
            sample: w,
            id: windows_id,
            from_radio: false,
        };
    }
    Chosen {
        sample: Sample {
            name: last
                .map(|s| s.name.clone())
                .unwrap_or_else(|| ROLES[role].into()),
            link: "Aucun périphérique compatible détecté".into(),
            state: State::Offline,
        },
        id: None,
        from_radio: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn select(
        role: usize,
        win: Option<Sample>,
        radio: Option<Sample>,
        last: Option<&Sample>,
    ) -> Sample {
        select_identified(role, win, radio, last, Some(1), Some(1)).sample
    }
    #[test]
    fn an_unrelated_receiver_cannot_override_a_valid_usb_level() {
        let w = s("Deuxième souris", "USB · Windows", State::Percent(60));
        let r = s(
            "PRO X SUPERLIGHT",
            "USB · LIGHTSPEED · C547",
            State::Offline,
        );
        for id in [Some(42), None] {
            let result = select_identified(0, Some(w.clone()), Some(r.clone()), None, Some(24), id);
            assert_eq!(result.sample, w);
            assert_eq!(result.id, Some(24));
            assert!(!result.from_radio);
        }
    }
    fn s(n: &str, l: &str, state: State) -> Sample {
        Sample {
            name: n.into(),
            link: l.into(),
            state,
        }
    }
    #[test]
    fn cycle_du_casque_sans_relancer_ni_modifier_la_souris() {
        let m = s("Souris", "LIGHTSPEED", State::Percent(82));
        let h = s("Casque", "LIGHTSPEED", State::Percent(37));
        let mut last = [m.clone(), h.clone()];
        for state in [State::Offline, State::Unavailable, State::Percent(38)] {
            last = [
                select(0, None, Some(m.clone()), Some(&last[0])),
                select(
                    1,
                    None,
                    Some(Sample {
                        state: state.clone(),
                        ..h.clone()
                    }),
                    Some(&last[1]),
                ),
            ];
            assert_eq!(last[0], m);
            assert_eq!(last[1].state, state);
        }
    }
    #[test]
    fn windows_en_premier_et_libelle_inchange() {
        let w = s("MX", "Bluetooth LE", State::Label("Faible".into()));
        assert!(!needs_receiver(Some(&w)));
        assert_eq!(select(0, Some(w.clone()), None, None), w);
    }
    #[test]
    fn pas_de_pourcentage_perime_et_zero_reel_conserve() {
        let w = s("Casque", "USB · Windows", State::Percent(95));
        let r = s("Casque", "LIGHTSPEED", State::Offline);
        assert!(needs_receiver(Some(&w)));
        assert_eq!(select(1, Some(w), Some(r.clone()), None), r);
        let zero = s("Casque", "Bluetooth", State::Percent(0));
        assert_eq!(select(1, Some(zero.clone()), None, None), zero);
        let gone = select(1, None, None, Some(&zero));
        assert_eq!(gone.state, State::Offline);
        assert_eq!(gone.name, "Casque");
    }
    #[test]
    fn un_echec_de_lecture_ne_devient_pas_zero() {
        let err = s("PRO X", "USB", State::Unavailable);
        assert_eq!(select(1, None, Some(err), None).state, State::Unavailable);
    }
}
