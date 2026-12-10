//! Catalogue local des appareils facultatifs. Seuls les choix d’épinglage
//! et leurs dernières mesures directes sont enregistrés pour la session suivante.
use crate::{Sample, State};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;

pub const FILE: &str = "appareils-epingles.tsv";
pub const TEMP: &str = "appareils-epingles.part";
const HEADER: &str = "BatteriesLogitech-Appareils\t1";
const TTL: u64 = crate::history::TTL;
const MAX_PINS: usize = 128;
const MAX_ITEMS: usize = 512;
const MAX_TEXT: usize = 256;
const MAX_FILE: usize = 128 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum Kind {
    Mouse,
    Headset,
    Keyboard,
    Gamepad,
    Speaker,
    Pen,
    Other,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Mouse => "Souris",
            Self::Headset => "Casque",
            Self::Keyboard => "Clavier",
            Self::Gamepad => "Manette",
            Self::Speaker => "Enceinte",
            Self::Pen => "Stylet",
            Self::Other => "Périphérique",
        }
    }
    fn code(self) -> &'static str {
        match self {
            Self::Mouse => "M",
            Self::Headset => "H",
            Self::Keyboard => "K",
            Self::Gamepad => "G",
            Self::Speaker => "S",
            Self::Pen => "P",
            Self::Other => "O",
        }
    }
    fn decode(code: &str) -> Option<Self> {
        Some(match code {
            "M" => Self::Mouse,
            "H" => Self::Headset,
            "K" => Self::Keyboard,
            "G" => Self::Gamepad,
            "S" => Self::Speaker,
            "P" => Self::Pen,
            "O" => Self::Other,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Device {
    pub id: u128,
    pub kind: Kind,
    pub sample: Sample,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Item {
    pub device: Device,
    pub pinned: bool,
}

#[derive(Clone, Default, Debug)]
pub struct Inventory {
    pub devices: Vec<Device>,
    /// Une absence ne confirme la déconnexion que si l’inventaire est complet.
    pub complete: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Measured {
    value: State,
    at: u64,
}
#[derive(Clone)]
struct Entry {
    device: Device,
    pinned: bool,
    last: Option<Measured>,
}
#[derive(Clone, Default)]
pub struct Catalog {
    entries: BTreeMap<u128, Entry>,
    dirty: bool,
}

fn valid_text(s: &str) -> bool {
    !s.trim().is_empty()
        && s.len() <= MAX_TEXT
        && !s.chars().any(|c| {
            c.is_control()
                || matches!(c,'\u{2028}'|'\u{2029}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        })
}
fn is_flip3(kind: Kind, name: &str) -> bool {
    kind == Kind::Speaker && name.trim().eq_ignore_ascii_case("JBL Flip 3")
}
fn measurement(s: &State, is_flip3: bool) -> bool {
    match s {
        State::Percent(0..=100) | State::Voltage(1..) => true,
        State::JblFlip3 {
            percent: 0..=100, ..
        } => is_flip3,
        State::Label(v) => valid_text(v),
        _ => false,
    }
}
fn fresh(seen: u64, now: u64) -> bool {
    now.checked_sub(seen).is_some_and(|age| age < TTL)
}
fn parse_value(t: &str, v: &str) -> Option<State> {
    match t {
        "P" => v
            .parse::<u8>()
            .ok()
            .filter(|n| *n <= 100)
            .map(State::Percent),
        "V" => v.parse::<u16>().ok().filter(|n| *n > 0).map(State::Voltage),
        "JB" | "JC" => v
            .parse::<u8>()
            .ok()
            .filter(|n| *n <= 100)
            .map(|percent| State::JblFlip3 {
                percent,
                charging: t == "JC",
            }),
        "L" if valid_text(v) => Some(State::Label(v.into())),
        _ => None,
    }
}
fn entry_from_line(s: &str) -> Option<Entry> {
    let mut f = s.split('\t');
    let key = f.next()?;
    if key.len() != 32 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let id = u128::from_str_radix(key, 16).ok().filter(|id| *id != 0)?;
    let kind = Kind::decode(f.next()?)?;
    let name = f.next()?;
    if !valid_text(name) {
        return None;
    }
    let (at, tag, data) = (f.next()?, f.next()?, f.next()?);
    if f.next().is_some() {
        return None;
    }
    // Une mesure corrompue ne fait pas perdre un épinglage valide.
    let last = at
        .parse()
        .ok()
        .zip(parse_value(tag, data).filter(|s| measurement(s, is_flip3(kind, name))))
        .map(|(at, value)| Measured { at, value });
    let device = Device {
        id,
        kind,
        sample: Sample {
            name: name.to_owned(),
            link: "Connexion à vérifier".into(),
            state: State::Unavailable,
        },
    };
    Some(Entry {
        device,
        pinned: true,
        last,
    })
}

impl Catalog {
    pub fn load(dir: &Path) -> Self {
        let mut c = Self::default();
        let Ok(file) = File::open(dir.join(FILE)) else {
            return c;
        };
        let mut text = String::new();
        if file
            .take((MAX_FILE + 1) as u64)
            .read_to_string(&mut text)
            .is_err()
            || text.len() > MAX_FILE
        {
            return c;
        }
        let mut lines = text.lines();
        if lines.next() != Some(HEADER) {
            return c;
        }
        for e in lines.filter_map(entry_from_line) {
            if c.entries.len() >= MAX_PINS {
                break;
            }
            c.entries.entry(e.device.id).or_insert(e);
        }
        c
    }
    pub fn pinned_ids(&self) -> Vec<u128> {
        self.entries
            .iter()
            .filter_map(|(id, e)| e.pinned.then_some(*id))
            .collect()
    }
    pub fn set_pinned(&mut self, id: u128, on: bool) -> Result<(), String> {
        let Some(old) = self.entries.get(&id) else {
            return if on {
                Err("Cet appareil n’est plus dans la liste.".into())
            } else {
                Ok(())
            };
        };
        if old.pinned == on {
            return Ok(());
        }
        if on && self.entries.values().filter(|e| e.pinned).count() >= MAX_PINS {
            return Err(format!(
                "Le maximum de {MAX_PINS} appareils épinglés est atteint."
            ));
        }
        if let Some(e) = self.entries.get_mut(&id) {
            e.pinned = on;
            self.dirty = true;
        }
        Ok(())
    }
    pub fn apply(&mut self, inv: Inventory, now: u64) {
        let mut seen = BTreeSet::new();
        let mut complete = inv.complete;
        // Réutiliser la mémoire des appareils déjà vus sans empêcher la découverte
        // de nouveaux appareils quand un ancien inventaire a atteint la limite.
        let (pinned, mut previous): (BTreeMap<_, _>, BTreeMap<_, _>) =
            std::mem::take(&mut self.entries)
                .into_iter()
                .partition(|(_, e)| e.pinned);
        self.entries = pinned;
        // Réserver la place des épinglés même dans un inventaire anormalement
        // volumineux. Le dépassement interdit toute déduction de déconnexion.
        for mut d in inv.devices {
            if d.id == 0 {
                complete = false;
                continue;
            }
            if !self.entries.contains_key(&d.id) && self.entries.len() >= MAX_ITEMS {
                complete = false;
                continue;
            }
            if !seen.insert(d.id) {
                // Une seconde source ne doit pas écraser la première ni sa date.
                continue;
            }
            if let Some(old) = previous.remove(&d.id) {
                self.entries.insert(d.id, old);
            }
            // Vérifier le modèle observé avant de restaurer un éventuel nom de secours.
            let jbl = is_flip3(d.kind, &d.sample.name);
            if !valid_text(&d.sample.name) {
                d.sample.name = self
                    .entries
                    .get(&d.id)
                    .map(|e| e.device.sample.name.clone())
                    .unwrap_or_else(|| d.kind.label().into());
            }
            if !valid_text(&d.sample.link) {
                d.sample.link = String::new();
            }
            if !(matches!(d.sample.state, State::Offline | State::Unavailable)
                || measurement(&d.sample.state, jbl))
            {
                d.sample.state = State::Unavailable;
            }
            let e = self.entries.entry(d.id).or_insert_with(|| Entry {
                device: d.clone(),
                pinned: false,
                last: None,
            });
            if e.pinned && (e.device.kind != d.kind || e.device.sample.name != d.sample.name) {
                self.dirty = true;
            }
            if e.last
                .as_ref()
                .is_some_and(|m| matches!(m.value, State::JblFlip3 { .. }))
                && !is_flip3(d.kind, &d.sample.name)
            {
                e.last = None;
                self.dirty |= e.pinned;
            }
            if measurement(&d.sample.state, jbl) {
                let new = Measured {
                    value: d.sample.state.clone(),
                    at: now,
                };
                if e.last.as_ref() != Some(&new) {
                    e.last = Some(new);
                    self.dirty |= e.pinned;
                }
            }
            e.device = d;
        }
        if !complete {
            let room = MAX_ITEMS.saturating_sub(self.entries.len());
            self.entries.extend(previous.into_iter().take(room));
        }
        self.entries.retain(|id, e| {
            if !seen.contains(id) {
                if complete && !e.pinned {
                    return false;
                }
                e.device.sample.state = if complete {
                    State::Offline
                } else {
                    State::Unavailable
                };
                e.device.sample.link = if complete {
                    "Absent de l’inventaire Windows"
                } else {
                    "Inventaire Windows incomplet"
                }
                .into();
            }
            if e.last.as_ref().is_some_and(|o| !fresh(o.at, now)) {
                e.last = None;
                self.dirty |= e.pinned;
            }
            true
        });
    }
    pub fn items(&self, now: u64) -> Vec<Item> {
        let mut items: Vec<_> = self
            .entries
            .values()
            .map(|e| {
                let mut d = e.device.clone();
                if matches!(d.sample.state, State::Offline) {
                    if let Some(old) = e.last.as_ref().filter(|o| fresh(o.at, now)) {
                        d.sample.state = State::Cached {
                            value: Box::new(old.value.clone()),
                            observed_at: old.at,
                        };
                    }
                }
                Item {
                    device: d,
                    pinned: e.pinned,
                }
            })
            .collect();
        items.sort_by_cached_key(|i| {
            (
                i.device.sample.name.to_lowercase(),
                i.device.kind,
                i.device.id,
            )
        });
        items
    }
    pub fn save(&mut self, dir: &Path) -> io::Result<()> {
        if !self.dirty {
            return Ok(());
        }
        let temp = dir.join(TEMP);
        {
            let mut out = File::create(&temp)?;
            writeln!(out, "{HEADER}")?;
            for e in self.entries.values().filter(|e| e.pinned) {
                let d = &e.device;
                write!(out, "{:032x}\t{}\t{}\t", d.id, d.kind.code(), d.sample.name)?;
                match e.last.as_ref().map(|m| (m.at, &m.value)) {
                    Some((at, State::Percent(p))) => writeln!(out, "{at}\tP\t{p}")?,
                    Some((at, State::JblFlip3 { percent, charging }))
                        if is_flip3(d.kind, &d.sample.name) && *percent <= 100 =>
                    {
                        writeln!(
                            out,
                            "{at}\t{}\t{percent}",
                            if *charging { "JC" } else { "JB" }
                        )?
                    }
                    Some((at, State::Voltage(v))) => writeln!(out, "{at}\tV\t{v}")?,
                    Some((at, State::Label(s))) => writeln!(out, "{at}\tL\t{s}")?,
                    _ => writeln!(out, "-\t-\t-")?,
                }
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
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };
    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            static N: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "logi-extra-{}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            for f in [FILE, TEMP] {
                let _ = fs::remove_file(self.0.join(f));
            }
            let _ = fs::remove_dir(&self.0);
        }
    }
    fn dev(id: u128, name: &str, state: State) -> Device {
        Device {
            id,
            kind: Kind::Keyboard,
            sample: Sample {
                name: name.into(),
                link: "Bluetooth LE".into(),
                state,
            },
        }
    }
    fn inv(devices: Vec<Device>, complete: bool) -> Inventory {
        Inventory { devices, complete }
    }
    fn state(c: &Catalog, now: u64) -> State {
        c.items(now).first().unwrap().device.sample.state.clone()
    }
    fn speaker(name: &str, state: State) -> Device {
        Device {
            kind: Kind::Speaker,
            ..dev(73, name, state)
        }
    }

    #[test]
    fn flip3_garde_la_valeur_exacte_le_bit_charge_et_la_date_sur_disque() {
        let d = Scratch::new();
        for (i, (percent, charging)) in [
            (0, false),
            (0, true),
            (60, false),
            (60, true),
            (100, false),
            (100, true),
        ]
        .into_iter()
        .enumerate()
        {
            let t = 300 + i as u64;
            let value = State::JblFlip3 { percent, charging };
            let mut c = Catalog::load(&d.0);
            c.apply(inv(vec![speaker("JBL Flip 3", value.clone())], true), t);
            c.set_pinned(73, true).unwrap();
            assert_eq!(state(&c, t), value);
            c.save(&d.0).unwrap();
            let expected = format!("\t{t}\t{}\t{percent}", if charging { "JC" } else { "JB" });
            assert!(fs::read_to_string(d.0.join(FILE))
                .unwrap()
                .lines()
                .any(|l| l.ends_with(&expected)));
            let mut r = Catalog::load(&d.0);
            assert_eq!(state(&r, t + 1), State::Unavailable);
            r.apply(inv(vec![], true), t + 1);
            assert_eq!(
                state(&r, t + TTL - 1),
                State::Cached {
                    value: Box::new(value),
                    observed_at: t
                }
            );
            assert_eq!(state(&r, t + TTL), State::Offline);
        }
    }

    #[test]
    fn flip3_refuse_mesure_invalide_estimation_autre_type_et_autre_modele() {
        let d = Scratch::new();
        let j = State::JblFlip3 {
            percent: 60,
            charging: false,
        };
        for device in [
            speaker("JBL Flip 3 SE", j.clone()),
            dev(73, "JBL Flip 3", j.clone()),
            speaker(
                "JBL Flip 3",
                State::JblFlip3 {
                    percent: 101,
                    charging: true,
                },
            ),
            speaker(
                "JBL Flip 3",
                State::Estimated {
                    percent: 60,
                    mv: 3800,
                },
            ),
        ] {
            let mut c = Catalog::default();
            c.apply(inv(vec![device], true), 10);
            assert_eq!(state(&c, 10), State::Unavailable);
            c.set_pinned(73, true).unwrap();
            c.apply(inv(vec![], true), 12);
            assert_eq!(state(&c, 12), State::Offline);
        }
        for (kind, name, tag, data) in [
            ("S", "JBL Flip 4", "JC", "45"),
            ("K", "JBL Flip 3", "JB", "0"),
            ("S", "JBL Flip 3", "JC", "255"),
        ] {
            fs::write(
                d.0.join(FILE),
                format!("{HEADER}\n{:032x}\t{kind}\t{name}\t10\t{tag}\t{data}\n", 73),
            )
            .unwrap();
            let mut c = Catalog::load(&d.0);
            assert_eq!(c.pinned_ids(), vec![73]);
            c.apply(inv(vec![], true), 11);
            assert_eq!(state(&c, 11), State::Offline);
        }
        // Une autre identité commerciale sous le même id ne récupère pas l'ancienne mesure JBL.
        let mut c = Catalog::default();
        c.apply(inv(vec![speaker("JBL Flip 3", j)], true), 10);
        c.set_pinned(73, true).unwrap();
        c.apply(
            inv(vec![speaker("Autre enceinte", State::Offline)], true),
            11,
        );
        assert_eq!(state(&c, 11), State::Offline);
    }
    #[test]
    fn remplacement_d_un_inventaire_sature_et_priorite_aux_epingles() {
        let mut c = Catalog::default();
        c.apply(
            inv(
                (1..=MAX_ITEMS)
                    .map(|id| dev(id as u128, "Clavier", State::Percent(7)))
                    .collect(),
                true,
            ),
            1,
        );
        c.set_pinned(1, true).unwrap();
        c.apply(
            inv(
                (2000..2000 + MAX_ITEMS * 2)
                    .map(|id| dev(id as u128, "Périphérique", State::Unavailable))
                    .collect(),
                true,
            ),
            2,
        );
        let v = c.items(2);
        assert_eq!(v.len(), MAX_ITEMS);
        assert_eq!(
            v.iter()
                .find(|i| i.device.id == 1)
                .unwrap()
                .device
                .sample
                .state,
            State::Unavailable
        );
        assert!(v.iter().any(|i| i.device.id == 2000));
        c.apply(
            inv(vec![dev(4000, "Autre", State::Label("Bon".into()))], true),
            3,
        );
        assert_eq!(c.items(3).len(), 2);
        assert_eq!(c.pinned_ids(), vec![1]);
    }
    #[test]
    fn epingler_apres_lecture_recharge_sans_pretendre_une_connexion() {
        let dir = Scratch::new();
        let mut c = Catalog::default();
        c.apply(
            inv(
                vec![
                    dev(11, "Mon clavier", State::Percent(0)),
                    dev(22, "Sans épingle", State::Voltage(3650)),
                ],
                true,
            ),
            1000,
        );
        assert!(c.pinned_ids().is_empty());
        c.save(&dir.0).unwrap();
        assert!(!dir.0.join(FILE).exists());
        c.set_pinned(11, true).unwrap();
        c.save(&dir.0).unwrap();
        let mut r = Catalog::load(&dir.0);
        assert_eq!(r.pinned_ids(), vec![11]);
        assert_eq!(state(&r, 1001), State::Unavailable);
        r.apply(inv(Vec::new(), false), 1001);
        assert_eq!(state(&r, 1001), State::Unavailable);
        r.apply(inv(Vec::new(), true), 1002);
        assert_eq!(
            state(&r, 1000 + TTL - 1),
            State::Cached {
                value: Box::new(State::Percent(0)),
                observed_at: 1000
            }
        );
        assert_eq!(state(&r, 1000 + TTL), State::Offline);
        assert_eq!(state(&r, 999), State::Offline);
        r.set_pinned(11, false).unwrap();
        r.save(&dir.0).unwrap();
        assert!(Catalog::load(&dir.0).items(1004).is_empty());
    }
    #[test]
    fn erreur_de_lecture_garde_le_libelle_sans_le_presenter_comme_actuel() {
        let d = Scratch::new();
        let mut c = Catalog::default();
        c.apply(
            inv(vec![dev(1, "Casque", State::Label("Faible".into()))], true),
            55,
        );
        c.apply(
            inv(vec![dev(1, "Casque renommé", State::Unavailable)], false),
            57,
        );
        c.set_pinned(1, true).unwrap();
        c.save(&d.0).unwrap();
        assert_eq!(state(&c, 58), State::Unavailable);
        let mut r = Catalog::load(&d.0);
        r.apply(
            inv(vec![dev(1, "Casque renommé", State::Offline)], false),
            61,
        );
        assert_eq!(
            state(&r, 61),
            State::Cached {
                value: Box::new(State::Label("Faible".into())),
                observed_at: 55
            }
        );
        r.apply(
            inv(vec![dev(1, "Casque renommé", State::Percent(33))], true),
            63,
        );
        assert_eq!(state(&r, 63), State::Percent(33));
    }
    #[test]
    fn noms_identiques_et_tri_restent_independants() {
        let mut c = Catalog::default();
        c.apply(
            inv(
                vec![
                    dev(2, "Égal", State::Percent(12)),
                    dev(10, "Z", State::Unavailable),
                    dev(1, "Égal", State::Percent(84)),
                ],
                true,
            ),
            1,
        );
        c.set_pinned(2, true).unwrap();
        let v = c.items(1);
        assert_eq!(
            v.iter().map(|i| i.device.id).collect::<Vec<_>>(),
            [10, 1, 2]
        );
        assert_eq!(c.pinned_ids(), vec![2]);
        c.apply(inv(Vec::new(), true), 2);
        assert_eq!(c.items(2).len(), 1);
        assert!(c.set_pinned(1, true).is_err());
    }
    #[test]
    fn donnees_locales_invalides_et_ecriture_interrompue() {
        let d = Scratch::new();
        fs::write(
            d.0.join(FILE),
            format!("{HEADER}\ntexte\n{:032x}\tK\tClavier\t5\tP\t255\n", 1),
        )
        .unwrap();
        let mut c = Catalog::load(&d.0);
        assert_eq!(c.pinned_ids(), vec![1]);
        c.apply(inv(Vec::new(), true), 9);
        assert_eq!(state(&c, 9), State::Offline);
        c.apply(inv(vec![dev(1, "Clavier", State::Voltage(3799))], true), 10);
        let before = fs::read(d.0.join(FILE)).unwrap();
        assert!(c.save(&d.0.join("absent")).is_err());
        assert_eq!(fs::read(d.0.join(FILE)).unwrap(), before);
        c.save(&d.0).unwrap();
        let mut r = Catalog::load(&d.0);
        r.apply(inv(Vec::new(), true), 11);
        assert_eq!(
            state(&r, 11),
            State::Cached {
                value: Box::new(State::Voltage(3799)),
                observed_at: 10
            }
        );
        fs::write(d.0.join(FILE), vec![b'a'; MAX_FILE + 1]).unwrap();
        assert!(Catalog::load(&d.0).pinned_ids().is_empty());
    }
}
