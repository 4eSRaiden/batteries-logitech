//! A single real observation per role. Offline display never refreshes its timestamp.
use crate::{
    model::{Power, PRO_X_NAME},
    Sample, State,
};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
};

pub const FILE: &str = "mesures.tsv";
pub const TEMP: &str = "mesures.part";
pub const TTL: u64 = 3 * 60 * 60;
const HEADER: &str = "BatteriesLogitech\t1";
const ABSENT: &str = "Aucun périphérique compatible détecté";
const MAX_FILE: u64 = 8192;
const ROLES: [&str; 2] = ["Souris Logitech", "Casque Logitech"];

#[derive(Clone, Debug, Eq, PartialEq)]
struct Entry {
    id: Option<u128>,
    legacy: bool,
    name: String,
    at: u64,
    value: State,
}

#[derive(Default)]
pub struct History {
    slots: [Option<Entry>; 2],
    dirty: bool,
}

fn text_ok(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= 512 && !s.chars().any(char::is_control)
}
fn real(s: &State) -> bool {
    match s {
        State::Percent(0..=100) | State::Voltage(1..) | State::ProXReading { mv: 1.., .. } => true,
        State::Label(s) => text_ok(s),
        _ => false,
    }
}
fn eq_name(left: &str, right: &str) -> bool {
    left.trim().eq_ignore_ascii_case(right.trim())
}
fn active(at: u64, now: u64) -> bool {
    now.checked_sub(at).is_some_and(|age| age < TTL)
}

impl History {
    /// Interrupted transactions leave the previous committed file intact. A partial
    /// temporary file never becomes a source of truth.
    pub fn load(dir: &Path) -> Self {
        let mut history = Self::default();
        let Ok(file) = File::open(dir.join(FILE)) else {
            return history;
        };
        let mut data = String::new();
        if file.take(MAX_FILE + 1).read_to_string(&mut data).is_err()
            || data.len() > MAX_FILE as usize
        {
            history.dirty = true;
            return history;
        }
        let mut lines = data.lines();
        if lines.next() != Some(HEADER) {
            history.dirty = true;
            return history;
        }
        let mut seen = [false; 2];
        for line in lines {
            let mut fields = line.split('\t');
            let role = match fields.next() {
                Some("0") => 0,
                Some("1") => 1,
                _ => {
                    history.dirty = true;
                    continue;
                }
            };
            if seen[role] {
                // Ambiguous observations are unusable, even when both parse.
                history.slots[role] = None;
                history.dirty = true;
                continue;
            }
            seen[role] = true;
            history.slots[role] = (|| {
                let at = fields.next()?.parse::<u64>().ok()?;
                let kind = fields.next()?;
                let value = fields.next()?;
                let name = fields.next()?;
                // Les cinq champs de la 1.2 ne différenciaient pas les homonymes.
                // Le marqueur v1 préserve cette provenance si l'autre rôle est réécrit.
                let (id, legacy) = match fields.next() {
                    None | Some("v1") => (None, true),
                    Some("-") => (None, false),
                    Some(hex) if hex.len() == 32 && hex.bytes().all(|b| b.is_ascii_hexdigit()) => (
                        Some(u128::from_str_radix(hex, 16).ok().filter(|n| *n != 0)?),
                        false,
                    ),
                    _ => return None,
                };
                if fields.next().is_some() || !text_ok(name) || eq_name(name, ROLES[role]) {
                    return None;
                }
                let value = match kind {
                    "P" => State::Percent(value.parse::<u8>().ok()?),
                    "V" => State::Voltage(value.parse::<u16>().ok()?),
                    "L" => State::Label(value.to_owned()),
                    "HD" | "HC" | "HF" if role == 1 && eq_name(name, PRO_X_NAME) => {
                        State::ProXReading {
                            mv: value.parse::<u16>().ok()?,
                            mode: match kind {
                                "HD" => Power::OnBattery,
                                "HC" => Power::Charging,
                                _ => Power::Full,
                            },
                        }
                    }
                    _ => return None,
                };
                real(&value).then(|| Entry {
                    id,
                    legacy,
                    name: name.to_owned(),
                    at,
                    value,
                })
            })();
            if history.slots[role].is_none() {
                history.dirty = true
            }
        }
        history
    }

    /// Le collecteur doit avoir confirmé l'unicité du récepteur du modèle
    /// lors de CE relevé HID++. Ne jamais appeler sur la seule foi d'un nom.
    pub fn bind_legacy_if_unique(&mut self, role: usize, id: u128, name: &str) {
        let expected = match role {
            0 => "PRO X SUPERLIGHT",
            1 => PRO_X_NAME,
            _ => return,
        };
        if id == 0 || !eq_name(name, expected) {
            return;
        }
        if let Some(e) = &mut self.slots[role] {
            if e.legacy && e.id.is_none() && eq_name(&e.name, name) {
                e.id = Some(id);
                e.legacy = false;
                self.dirty = true;
            }
        }
    }

    #[cfg(test)]
    pub fn apply(&mut self, raw: [Sample; 2], now: u64) -> [Sample; 2] {
        self.apply_identified(raw, now, [None, None])
    }
    pub fn apply_identified(
        &mut self,
        mut raw: [Sample; 2],
        now: u64,
        ids: [Option<u128>; 2],
    ) -> [Sample; 2] {
        for (role, s) in raw.iter_mut().enumerate() {
            let slot = &mut self.slots[role];
            let id = ids[role].filter(|n| *n != 0);
            if slot
                .as_ref()
                .and_then(|e| e.id)
                .zip(id)
                .is_some_and(|(a, b)| a != b)
            {
                *slot = None;
                self.dirty = true;
            }
            if matches!(s.state, State::ProXReading { .. })
                && (role != 1 || !eq_name(&s.name, PRO_X_NAME))
            {
                s.state = State::Unavailable;
            }
            // Once expired or dated in the future, discard it before rendering.
            if slot.as_ref().is_some_and(|e| !active(e.at, now)) {
                *slot = None;
                self.dirty = true;
            }
            let generic_name = s.name.is_empty() || eq_name(&s.name, ROLES[role]);
            let generic_absence = s.link == ABSENT && generic_name;
            // Une panne de l'énumération sans identité n'est pas un changement de souris.
            let unknown_error = generic_name && matches!(s.state, State::Unavailable);
            if slot
                .as_ref()
                .is_some_and(|e| !generic_absence && !unknown_error && !eq_name(&e.name, &s.name))
            {
                *slot = None;
                self.dirty = true;
            }
            if !real(&s.state) && !matches!(s.state, State::Offline | State::Unavailable) {
                // A stale display state or a malformed reading is never a new observation.
                s.state = State::Unavailable;
            }
            if real(&s.state) && text_ok(&s.name) && !eq_name(&s.name, ROLES[role]) {
                let new = Entry {
                    // Une nouvelle mesure sans identité n'hérite pas de l'ancien id.
                    id,
                    legacy: false,
                    name: s.name.clone(),
                    at: now,
                    value: s.state.clone(),
                };
                if slot.as_ref() != Some(&new) {
                    *slot = Some(new);
                    self.dirty = true;
                }
            } else if matches!(s.state, State::Offline) {
                // Une disparition générale peut afficher le dernier appareil de ce rôle.
                // Une attribution à une identité nouvelle exige la même identité connue.
                let disappearance = id.is_none() && s.link == ABSENT;
                if let Some(e) = slot
                    .as_ref()
                    .filter(|e| disappearance || (!e.legacy && e.id == id))
                {
                    s.name = e.name.clone();
                    s.state = State::Cached {
                        value: Box::new(e.value.clone()),
                        observed_at: e.at,
                    };
                }
            }
            // A currently connected device without a measurement stays Unavailable.
        }
        raw
    }

    /// A failed write leaves dirty set so the next refresh can retry. Both files
    /// are on the same local volume. Windows rename replaces the destination atomically.
    pub fn save(&mut self, dir: &Path) -> io::Result<()> {
        if !self.dirty {
            return Ok(());
        }
        let temp = dir.join(TEMP);
        {
            let mut out = File::create(&temp)?;
            writeln!(out, "{HEADER}")?;
            for (i, e) in self.slots.iter().enumerate() {
                let Some(e) = e else { continue };
                let (kind, v) = match &e.value {
                    State::Percent(v) => ("P", v.to_string()),
                    State::Voltage(v) => ("V", v.to_string()),
                    State::Label(s) => ("L", s.clone()),
                    State::ProXReading { mv, mode } => (
                        match mode {
                            Power::OnBattery => "HD",
                            Power::Charging => "HC",
                            Power::Full => "HF",
                        },
                        mv.to_string(),
                    ),
                    _ => continue,
                };
                let id = e.id.map(|v| format!("{v:032x}")).unwrap_or_else(|| {
                    if e.legacy {
                        "v1".into()
                    } else {
                        "-".into()
                    }
                });
                writeln!(out, "{i}\t{}\t{kind}\t{v}\t{}\t{id}", e.at, e.name)?;
            }
            out.sync_all()?;
        }
        fs::rename(temp, dir.join(FILE))?;
        self.dirty = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stores_raw_headset_mode_and_rejects_misattributed_records() {
        let dir = Scratch::new();
        let mut history = History::default();
        for mode in [Power::OnBattery, Power::Charging, Power::Full] {
            let raw = State::ProXReading { mode, mv: 3800 };
            let mut s = samples(State::Offline, raw.clone());
            s[1].name = PRO_X_NAME.to_owned();
            history.apply(s, 100);
            history.save(&dir.0).unwrap();
            let mut restored = History::load(&dir.0);
            let mut off = samples(State::Offline, State::Offline);
            off[1].name = PRO_X_NAME.to_owned();
            let display = restored.apply(off, 101);
            assert_eq!(
                display[1].state,
                State::Cached {
                    value: Box::new(raw),
                    observed_at: 100
                }
            );
        }
        fs::write(
            dir.0.join(FILE),
            format!("{HEADER}\n0\t123\tHD\t3800\t{PRO_X_NAME}\n1\t123\tHD\t3800\tAutre casque\n"),
        )
        .unwrap();
        let mut restored = History::load(&dir.0);
        assert!(restored.slots.iter().all(Option::is_none));
        let s = samples(
            State::ProXReading {
                mode: Power::OnBattery,
                mv: 3800,
            },
            State::Estimated {
                percent: 63,
                mv: 3800,
            },
        );
        let discarded = restored.apply(s, 124);
        assert!(discarded.iter().all(|s| s.state == State::Unavailable));
    }
    #[test]
    fn a_failed_enumeration_is_not_a_device_change() {
        let mut h = History::default();
        h.apply(samples(State::Percent(25), State::Offline), 100);
        let mut failed = samples(State::Unavailable, State::Offline);
        failed[0].name = ROLES[0].into();
        failed[0].link = "Énumération USB indisponible".into();
        assert_eq!(h.apply(failed, 120)[0].state, State::Unavailable);
        let off = h.apply(samples(State::Offline, State::Offline), 130);
        assert_eq!(
            off[0].state,
            State::Cached {
                value: Box::new(State::Percent(25)),
                observed_at: 100
            }
        );
    }
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };
    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "BatteriesLogitech-history-{}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            for f in [FILE, TEMP] {
                let p = self.0.join(f);
                let _ = fs::remove_file(&p);
                let _ = fs::remove_dir(&p);
            }
            let _ = fs::remove_dir(&self.0);
        }
    }
    fn samples(mouse: State, headset: State) -> [Sample; 2] {
        [
            Sample {
                name: "Souris A".into(),
                link: "USB".into(),
                state: mouse,
            },
            Sample {
                name: "Casque B".into(),
                link: "USB".into(),
                state: headset,
            },
        ]
    }
    fn cached(s: State, at: u64) -> State {
        State::Cached {
            value: Box::new(s),
            observed_at: at,
        }
    }
    #[test]
    fn exact_timeout_and_independent_updates() {
        let mut h = History::default();
        h.apply(samples(State::Percent(0), State::Voltage(3850)), 1000);
        let a = h.apply(
            samples(State::Percent(68), State::Offline),
            1000 + 2 * 3600 + 59 * 60,
        );
        assert_eq!(a[1].state, cached(State::Voltage(3850), 1000));
        assert_eq!(a[0].state, State::Percent(68));
        let b = h.apply(samples(State::Offline, State::Offline), 1000 + TTL);
        assert_eq!(b[1].state, State::Offline);
        assert_eq!(b[0].state, cached(State::Percent(68), 1000 + 10740));
    }
    #[test]
    fn reconnect_and_change_of_device() {
        let mut h = History::default();
        h.apply(
            samples(State::Unavailable, State::Label("Faible".into())),
            100,
        );
        let a = h.apply(samples(State::Offline, State::Offline), 140);
        assert_eq!(a[0].state, State::Offline);
        assert_eq!(a[1].state, cached(State::Label("Faible".into()), 100));
        assert_eq!(
            h.apply(samples(State::Offline, State::Unavailable), 150)[1].state,
            State::Unavailable
        );
        assert_eq!(
            h.apply(samples(State::Offline, State::Percent(4)), 160)[1].state,
            State::Percent(4)
        );
        let mut changed = samples(State::Offline, State::Offline);
        changed[1].name = "Casque C".into();
        assert_eq!(h.apply(changed, 165)[1].state, State::Offline);
        let mut absent = samples(State::Offline, State::Offline);
        absent[1].name = ROLES[1].into();
        absent[1].link = ABSENT.into();
        assert_eq!(h.apply(absent, 166)[1].state, State::Offline);
    }
    #[test]
    fn restart_after_explicit_disconnect_then_generic_absence() {
        let d = Scratch::new();
        let mut h = History::load(&d.0);
        h.apply(
            samples(State::Percent(0), State::Label("Très faible".into())),
            1000,
        );
        h.save(&d.0).unwrap();
        h.apply(samples(State::Offline, State::Offline), 1001);
        h.save(&d.0).unwrap();
        let mut h = History::load(&d.0);
        let both = std::array::from_fn(|i| Sample {
            name: ROLES[i].into(),
            link: ABSENT.into(),
            state: State::Offline,
        });
        let read = h.apply(both, 1030);
        assert_eq!(read[0].name, "Souris A");
        assert_eq!(read[0].state, cached(State::Percent(0), 1000));
        assert_eq!(read[1].name, "Casque B");
        assert_eq!(
            read[1].state,
            cached(State::Label("Très faible".into()), 1000)
        );
        h.apply(samples(State::Offline, State::Offline), 1000 + TTL);
        h.save(&d.0).unwrap();
        assert!(!fs::read_to_string(d.0.join(FILE))
            .unwrap()
            .contains("Souris A"));
        assert_eq!(
            History::load(&d.0).apply(samples(State::Offline, State::Offline), 1000 + TTL)[1].state,
            State::Offline
        );
    }
    #[test]
    fn failed_save_or_partial_write_does_not_destroy_committed_reading() {
        let d = Scratch::new();
        let mut h = History::load(&d.0);
        h.apply(samples(State::Voltage(3917), State::Percent(24)), 1000);
        h.save(&d.0).unwrap();
        fs::create_dir(d.0.join(TEMP)).unwrap();
        // Same instant and states: no disk write. Changed measurement: writing fails.
        h.apply(samples(State::Voltage(3917), State::Percent(24)), 1000);
        h.save(&d.0).unwrap();
        h.apply(samples(State::Voltage(3870), State::Percent(25)), 1100);
        assert!(h.save(&d.0).is_err());
        fs::remove_dir(d.0.join(TEMP)).unwrap();
        fs::write(d.0.join(TEMP), b"incomplet").unwrap();
        assert_eq!(
            History::load(&d.0).apply(samples(State::Offline, State::Offline), 1110)[0].state,
            cached(State::Voltage(3917), 1000)
        );
        h.save(&d.0).unwrap();
        assert_eq!(
            History::load(&d.0).apply(samples(State::Offline, State::Offline), 1120)[0].state,
            cached(State::Voltage(3870), 1100)
        );
    }
    #[test]
    fn generic_name_and_malformed_measurements_do_not_enter_history() {
        let mut h = History::default();
        let mut raw = samples(State::Percent(88), State::Percent(120));
        raw[0].name = ROLES[0].into();
        let read = h.apply(raw, 900);
        assert_eq!(read[0].state, State::Percent(88));
        assert_eq!(read[1].state, State::Unavailable);
        let read = h.apply(samples(State::Offline, State::Offline), 901);
        assert_eq!(read[0].state, State::Offline);
        assert_eq!(read[1].state, State::Offline);
    }
    #[test]
    fn two_equal_names_never_share_measurements_across_restarts() {
        let d = Scratch::new();
        let mut h = History::default();
        h.apply_identified(
            samples(State::Percent(80), State::Unavailable),
            100,
            [Some(2), None],
        );
        h.save(&d.0).unwrap();
        let mut r = History::load(&d.0);
        let b = r.apply_identified(
            samples(State::Offline, State::Unavailable),
            101,
            [Some(1), None],
        );
        assert_eq!(b[0].state, State::Offline);
        r.save(&d.0).unwrap();
        assert_eq!(
            History::load(&d.0).apply_identified(
                samples(State::Offline, State::Unavailable),
                102,
                [Some(2), None]
            )[0]
            .state,
            State::Offline
        );
    }
    #[test]
    fn confirmed_absence_and_same_device_return() {
        let d = Scratch::new();
        let mut h = History::default();
        h.apply_identified(
            samples(State::Percent(61), State::Unavailable),
            200,
            [Some(3), None],
        );
        let mut none = samples(State::Offline, State::Unavailable);
        none[0].name = ROLES[0].into();
        none[0].link = ABSENT.into();
        assert_eq!(
            h.apply_identified(none, 210, [None, None])[0].state,
            cached(State::Percent(61), 200)
        );
        h.save(&d.0).unwrap();
        let mut r = History::load(&d.0);
        assert_eq!(
            r.apply_identified(
                samples(State::Offline, State::Offline),
                235,
                [Some(3), None]
            )[0]
            .state,
            cached(State::Percent(61), 200)
        );
        assert_eq!(
            r.apply_identified(
                samples(State::Percent(67), State::Offline),
                241,
                [Some(3), None]
            )[0]
            .state,
            State::Percent(67)
        );
        assert_eq!(
            r.apply_identified(
                samples(State::Offline, State::Offline),
                243,
                [Some(3), None]
            )[0]
            .state,
            cached(State::Percent(67), 241)
        );
        // Une autre mesure valide mais sans identité remplace l'ancienne sans son id.
        r.apply_identified(
            samples(State::Percent(7), State::Offline),
            250,
            [None, None],
        );
        r.save(&d.0).unwrap();
        let mut r = History::load(&d.0);
        assert_eq!(
            r.apply_identified(
                samples(State::Offline, State::Offline),
                251,
                [Some(3), None]
            )[0]
            .state,
            State::Offline
        );
    }
    #[test]
    fn migration_of_unique_known_receivers_keeps_original_timestamps() {
        let d = Scratch::new();
        fs::write(
            d.0.join(FILE),
            format!("{HEADER}\n0\t50\tP\t42\tPRO X SUPERLIGHT\n1\t51\tHD\t3801\t{PRO_X_NAME}\n"),
        )
        .unwrap();
        let mut off = samples(State::Offline, State::Offline);
        off[0].name = "PRO X SUPERLIGHT".into();
        off[1].name = PRO_X_NAME.into();
        let mut h = History::load(&d.0);
        h.bind_legacy_if_unique(1, 111, "PRO X SUPERLIGHT");
        h.bind_legacy_if_unique(0, 0, "PRO X SUPERLIGHT");
        // Deux récepteurs homonymes peuvent aussi empêcher de déterminer un id.
        // Une ligne ancienne ne redevient pas attribuable pour autant.
        assert_eq!(
            h.apply_identified(off.clone(), 89, [None, None])[0].state,
            State::Offline
        );
        assert_eq!(
            h.apply_identified(off.clone(), 90, [Some(321), Some(123)])[0].state,
            State::Offline
        );
        h.bind_legacy_if_unique(0, 321, "PRO X SUPERLIGHT");
        h.save(&d.0).unwrap();
        let mut r = History::load(&d.0);
        r.bind_legacy_if_unique(1, 123, PRO_X_NAME);
        let result = r.apply_identified(off.clone(), 100, [Some(321), Some(123)]);
        assert_eq!(result[0].state, cached(State::Percent(42), 50));
        assert_eq!(
            result[1].state,
            cached(
                State::ProXReading {
                    mv: 3801,
                    mode: Power::OnBattery
                },
                51
            )
        );
        r.save(&d.0).unwrap();
        assert_eq!(
            History::load(&d.0).apply_identified(off, 110, [Some(500), Some(999)])[1].state,
            State::Offline
        );
    }
    #[test]
    fn invalid_and_future_never_turn_into_zero() {
        let d = Scratch::new();
        for line in [
            "0\t999999\tP\t42\tSouris A",
            "0\t1000\tP\t101\tSouris A",
            "0\t1000\tL\t\tSouris A",
            "0\t1000\tV\t0\tSouris A",
            "0\tabc\tP\t1\tSouris A",
            "0\t1000\tP\t1\tSouris A\tmalformé",
            "0\t1000\tP\t1\tSouris A\t00000000000000000000000000000000",
            "0\t1000\tP\t3\tSouris A\n0\t1000\tP\t4\tSouris A",
        ] {
            fs::write(
                d.0.join(FILE),
                format!("{HEADER}\n{line}\n1\t1000\tP\t0\tCasque B\n"),
            )
            .unwrap();
            let mut h = History::load(&d.0);
            let mut absent = samples(State::Offline, State::Offline);
            absent[1].link = ABSENT.into();
            let read = h.apply(absent, 1000);
            assert_eq!(read[0].state, State::Offline);
            assert_eq!(read[1].state, cached(State::Percent(0), 1000));
            h.save(&d.0).unwrap();
            assert!(!fs::read_to_string(d.0.join(FILE))
                .unwrap()
                .contains("Souris A"));
        }
    }
}
