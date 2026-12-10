//! Lectures Logitech HID++ avec deux collections sur la souris (réponses longues,
//! erreurs courtes). Aucune commande de configuration, d’appairage ou d’alimentation.
//! Références et traces matérielles : voir le guide et les tests en fin de module.
use crate::{Sample, State};
use hidapi::{DeviceInfo, HidApi, HidDevice};
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const LIGHTSPEED: u16 = 0xc547;
const SUPERLIGHT_CABLE: u16 = 0xc094;
const PRO_X: u16 = 0x0aba;
const VENDOR: u16 = 0x046d;
const SHORT: u8 = 0x10;
const LONG: u8 = 0x11;
const CLIENT: u8 = 0x0d;
const MOUSE: &str = "PRO X SUPERLIGHT";
const HEADSET: &str = crate::model::PRO_X_NAME;

#[derive(Debug, Copy, Clone, PartialEq)]
enum ErrCode {
    Io,
    Timeout,
    Protocol1(u8),
    Protocol2(u8),
}
type ResultH<T> = Result<T, ErrCode>;

fn sample(name: &str, link: &str, state: State) -> Sample {
    Sample {
        name: name.into(),
        link: link.into(),
        state,
    }
}

struct Channel {
    short: Option<HidDevice>,
    long: HidDevice,
}
struct Reply {
    data: [u8; 16],
    len: usize,
}
impl Reply {
    fn bytes(&self) -> &[u8] {
        &self.data[..self.len]
    }
}
fn matching(
    frame: &[u8],
    slot: u8,
    feature: u8,
    function: u8,
    echoed: Option<u8>,
) -> Option<ResultH<Reply>> {
    if !matches!(frame.first(), Some(&SHORT) | Some(&LONG)) || frame.len() < 7 || frame[1] != slot {
        return None;
    }
    if frame[2] == feature && frame[3] == function && echoed.is_none_or(|x| frame[4] == x) {
        let n = (frame.len() - 4).min(16);
        let mut data = [0; 16];
        data[..n].copy_from_slice(&frame[4..4 + n]);
        return Some(Ok(Reply { data, len: n }));
    }
    if frame[3] == feature && frame[4] == function {
        match (frame[0], frame[2]) {
            (SHORT, 0x8f) => return Some(Err(ErrCode::Protocol1(frame[5]))),
            (LONG, 0xff) => return Some(Err(ErrCode::Protocol2(frame[5]))),
            _ => (),
        }
    }
    None
}

impl Channel {
    fn exchange(
        &self,
        slot: u8,
        feature: u8,
        function: u8,
        args: &[u8],
        register: bool,
    ) -> ResultH<Reply> {
        let mut payload = [0u8; 20];
        let (writer, size) = if register {
            (self.short.as_ref().ok_or(ErrCode::Io)?, 7)
        } else {
            (&self.long, 20)
        };
        let report = if register { SHORT } else { LONG };
        payload[..4].copy_from_slice(&[report, slot, feature, function]);
        payload[4..4 + args.len()].copy_from_slice(args);
        writer.write(&payload[..size]).map_err(|_| ErrCode::Io)?;
        let mut buf = [0; 64];
        let end = Instant::now() + Duration::from_millis(850);
        // Une seule requête envoyée. L’attente lit également la collection courte :
        // sous Windows, un dongle C547 y signale une perte de liaison.
        while Instant::now() < end {
            for (h, wait) in [
                (
                    Some(&self.long),
                    if self.short.is_some() { 35 } else { 120 },
                ),
                (self.short.as_ref(), 0),
            ] {
                let Some(h) = h else {
                    continue;
                };
                let n = h.read_timeout(&mut buf, wait).map_err(|_| ErrCode::Io)?;
                if let Some(r) = matching(
                    &buf[..n],
                    slot,
                    feature,
                    function,
                    if register {
                        args.first().copied()
                    } else {
                        None
                    },
                ) {
                    return r;
                }
            }
        }
        Err(ErrCode::Timeout)
    }
    fn ask(&self, slot: u8, feature: u8, func: u8, data: &[u8]) -> ResultH<Reply> {
        self.exchange(slot, feature, (func << 4) | CLIENT, data, false)
    }
    fn feature(&self, slot: u8, feature: u16) -> ResultH<u8> {
        Ok(self.ask(slot, 0, 0, &feature.to_be_bytes())?.data[0])
    }
    fn pairing(&self, selector: u8) -> ResultH<Reply> {
        self.exchange(255, 0x83, 0xb5, &[selector], true)
    }
}

fn unified(caps: &[u8], p: &[u8]) -> State {
    if caps.len() < 2 || p.len() < 3 {
        return State::Unavailable;
    }
    if caps[1] & 2 != 0 && p[0] <= 100 {
        return State::Percent(p[0]);
    }
    let level = match p[1] & caps[0] {
        1 => "Critique",
        2 => "Faible",
        4 => "Bon",
        8 => "Plein",
        _ => return State::Unavailable,
    };
    State::Label(level.into())
}
fn error_state(e: ErrCode, radio_slot: bool) -> State {
    match e {
        ErrCode::Protocol1(0x04 | 0x08) if radio_slot => State::Offline,
        _ => State::Unavailable,
    }
}
fn mouse_battery(c: &Channel, slot: u8) -> ResultH<State> {
    let unified_idx = c.feature(slot, 0x1004)?;
    if unified_idx != 0 {
        let caps = c.ask(slot, unified_idx, 0, &[])?;
        let status = c.ask(slot, unified_idx, 1, &[])?;
        return Ok(unified(caps.bytes(), status.bytes()));
    }
    let legacy = c.feature(slot, 0x1000)?;
    if legacy != 0 {
        let data = c.ask(slot, legacy, 0, &[])?;
        // x1000, contrairement à x1004 avec jauge, réserve 0 à « inconnu ».
        return Ok(match data.data[0] {
            n @ 1..=100 => State::Percent(n),
            _ => State::Unavailable,
        });
    }
    Ok(State::Unavailable)
}
fn adc(reply: ResultH<&[u8]>) -> (State, String) {
    match reply {
        // Cette interprétation de 05 est spécifique à la fonction de lecture ADC.
        Err(ErrCode::Protocol2(5)) => (State::Offline, String::new()),
        Ok(p) if p.len() >= 3 && p[2] & 1 == 0 => (State::Offline, String::new()),
        Ok(p) if p.len() >= 3 && matches!(p[2], 1 | 3 | 7) => {
            let mv = u16::from_be_bytes([p[0], p[1]]);
            let mode = match p[2] {
                3 => "en charge",
                7 => "charge complète",
                _ => "sur batterie",
            };
            let state = if mv != 0 {
                let mode = match p[2] {
                    3 => crate::model::Power::Charging,
                    7 => crate::model::Power::Full,
                    _ => crate::model::Power::OnBattery,
                };
                State::ProXReading { mv, mode }
            } else {
                match p[2] {
                    3 => State::Label("En charge".into()),
                    7 => State::Label("Plein".into()),
                    _ => State::Unavailable,
                }
            };
            (state, format!(" · {mode}"))
        }
        _ => (State::Unavailable, String::new()),
    }
}
fn headset(c: &Channel, link: &str) -> Sample {
    let idx = c.feature(255, 0x1f20);
    let read = match idx {
        Ok(i) if i != 0 => c.ask(255, i, 0, &[]),
        _ => Err(ErrCode::Io),
    };
    let (state, detail) = adc(read.as_ref().map(Reply::bytes).map_err(|e| *e));
    sample(HEADSET, &format!("{link}{detail}"), state)
}
fn known_mouse(id: u16, name: Option<&[u8]>) -> String {
    if id == 0x4093 {
        return MOUSE.into();
    }
    name.and_then(|p| p.get(2..2 + usize::from(*p.get(1)?)))
        .and_then(|b| std::str::from_utf8(b).ok())
        .filter(|s| !s.is_empty() && s.chars().all(|c| !c.is_control()))
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Souris Logitech {id:04X}"))
}
fn mouse(c: &Channel, link: &str, direct: bool) -> Option<Sample> {
    if direct {
        let state = mouse_battery(c, 255).unwrap_or_else(|e| error_state(e, false));
        return Some(sample(MOUSE, link, state));
    }
    // C547 est également fourni avec des claviers. Vérifier le TYPE d’appairage.
    for slot in 1..=2 {
        let p = match c.pairing(0x20 + slot - 1) {
            Ok(p) => p,
            Err(ErrCode::Protocol1(8 | 9)) => continue,
            Err(_) => return Some(sample("Souris Logitech", link, State::Unavailable)),
        };
        let p = p.bytes();
        if p.len() < 8 {
            return Some(sample("Souris Logitech", link, State::Unavailable));
        }
        if p[7] & 0x0f != 2 {
            continue;
        }
        let id = u16::from_be_bytes([p[3], p[4]]);
        let n = if id != 0x4093 {
            c.pairing(0x40 + slot - 1).ok()
        } else {
            None
        };
        let name = known_mouse(id, n.as_ref().map(Reply::bytes));
        let state = mouse_battery(c, slot).unwrap_or_else(|e| error_state(e, true));
        return Some(sample(&name, link, state));
    }
    None
}
fn collection_group(info: &DeviceInfo) -> Option<String> {
    // Les collections d’une même interface USB partagent le préfixe de
    // l’instance PnP. Ne pas associer les deux collections de dongles distincts.
    let path = info.path().to_string_lossy().to_ascii_lowercase();
    let mut parts = path.split('#');
    let iface = parts.nth(1)?.split("&col").next()?;
    let instance = parts.next()?.rsplit_once('&')?.0;
    Some(format!("{iface}#{instance}"))
}
static CHANGE: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();
static WATCHING: OnceLock<Mutex<HashSet<Vec<u8>>>> = OnceLock::new();

pub fn watch(cb: impl Fn() + Send + Sync + 'static) {
    let _ = CHANGE.set(Box::new(cb));
}
// Notification HID++ 1.x de connexion/déconnexion, ou événement 2.x fn0
// (identifiant logiciel 0). Ne jamais se réveiller sur notre réponse ou celle de G HUB.
fn radio_event(frame: &[u8]) -> bool {
    frame.len() >= 7
        && matches!(frame[0], SHORT | LONG)
        && (frame[2] == 0x41 && frame[1] != 0xff
            || frame[2] > 0 && frame[2] < 0x40 && frame[3] == 0)
}
fn attach(api: &HidApi, dev: &DeviceInfo) {
    if CHANGE.get().is_none() {
        return;
    }
    let key = dev.path().to_bytes().to_vec();
    let set = WATCHING.get_or_init(|| Mutex::new(HashSet::new()));
    let Ok(mut guard) = set.lock() else { return };
    if guard.contains(&key) {
        return;
    }
    let Ok(handle) = dev.open_device(api) else {
        return;
    };
    guard.insert(key.clone());
    let worker_key = key.clone();
    let result = std::thread::Builder::new()
        .name("logitech-radio".into())
        .spawn(move || {
            // Lecture bloquante locale. Aucun paquet envoyé au matériel par ce thread.
            let mut buf = [0; 64];
            let mut last = None;
            while let Ok(n) = handle.read(&mut buf) {
                if n == 0 {
                    break;
                }
                if radio_event(&buf[..n])
                    && last.is_none_or(|t: Instant| t.elapsed() >= Duration::from_secs(2))
                {
                    last = Some(Instant::now());
                    if let Some(cb) = CHANGE.get() {
                        cb();
                    }
                }
            }
            if let Ok(mut g) = set.lock() {
                g.remove(&worker_key);
            }
            // Le prochain scan (diffusion Windows / timer) rouvre le nouveau chemin ;
            // ne pas déclencher une boucle de réouverture sur un accès refusé.
        });
    if result.is_err() {
        guard.remove(&key);
    }
}
pub fn scan(needed: [bool; 2]) -> [Option<Sample>; 2] {
    let mut found: [Option<Sample>; 2] = [None, None];
    if !needed.iter().any(|b| *b) {
        return found;
    }
    let api = match HidApi::new() {
        Ok(api) => api,
        Err(_) => {
            return std::array::from_fn(|i| {
                needed[i].then(|| {
                    sample(
                        ["Souris Logitech", "Casque Logitech"][i],
                        "Énumération USB indisponible",
                        State::Unavailable,
                    )
                })
            })
        }
    };
    // Le câble charge/données de la SUPERLIGHT peut coexister avec son récepteur.
    // Préférer une vraie lecture (puis une erreur) sur un récepteur déconnecté.
    for (pid, role, usage_page, usage, label) in [
        (SUPERLIGHT_CABLE, 0, 0xff00, 2, "USB · câble · C094"),
        (LIGHTSPEED, 0, 0xff00, 2, "USB · LIGHTSPEED · C547"),
        (PRO_X, 1, 0xff43, 0x0202, "USB · LIGHTSPEED · 0ABA"),
    ] {
        if !needed[role] {
            continue;
        }
        let candidates: Vec<_> = api
            .device_list()
            .filter(|d| d.vendor_id() == VENDOR && d.product_id() == pid)
            .collect();
        let endpoints: Vec<_> = candidates
            .iter()
            .filter(|d| d.usage_page() == usage_page && d.usage() == usage)
            .copied()
            .collect();
        if !candidates.is_empty() && endpoints.is_empty() && found[role].is_none() {
            found[role] = Some(sample(
                if role == 1 {
                    HEADSET
                } else {
                    "Souris Logitech"
                },
                label,
                State::Unavailable,
            ));
        }
        for d in endpoints {
            let short = if role == 0 {
                candidates
                    .iter()
                    .find(|f| {
                        f.usage_page() == 0xff00
                            && f.usage() == 1
                            && collection_group(f).is_some_and(|s| Some(s) == collection_group(d))
                    })
                    .copied()
            } else {
                None
            };
            attach(&api, d);
            if let Some(s) = short {
                attach(&api, s);
            }
            let answer = match d.open_device(&api) {
                Ok(long) => {
                    let c = Channel {
                        long,
                        short: short.and_then(|d| d.open_device(&api).ok()),
                    };
                    if role == 1 {
                        Some(headset(&c, label))
                    } else {
                        mouse(&c, label, pid == SUPERLIGHT_CABLE)
                    }
                }
                Err(_) => Some(sample(
                    if role == 1 {
                        HEADSET
                    } else {
                        "Souris Logitech"
                    },
                    label,
                    State::Unavailable,
                )),
            };
            fn rank(s: &Sample) -> u8 {
                match s.state {
                    State::Offline => 0,
                    State::Unavailable => 1,
                    _ => 2,
                }
            }
            if let Some(s) = answer {
                if found[role].as_ref().is_none_or(|old| rank(&s) > rank(old)) {
                    found[role] = Some(s);
                }
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unified_only_declared_values() {
        assert_eq!(
            unified(&[0x0f, 0], &[0, 2, 0]),
            State::Label("Faible".into())
        );
        assert_eq!(unified(&[0, 2], &[0, 0, 0]), State::Percent(0));
        assert_eq!(unified(&[0, 2], &[101, 0, 0]), State::Unavailable);
        assert_eq!(unified(&[], &[]), State::Unavailable);
    }
    #[test]
    fn pro_x_adc_has_no_percent() {
        assert_eq!(
            adc(Ok(&[0x0f, 0xa6, 1])),
            (
                State::ProXReading {
                    mv: 4006,
                    mode: crate::model::Power::OnBattery
                },
                " · sur batterie".into()
            )
        );
        assert_eq!(adc(Ok(&[0, 0, 0])).0, State::Offline);
        assert_eq!(
            adc(Ok(&[0x10, 0x22, 3])).0,
            State::ProXReading {
                mv: 4130,
                mode: crate::model::Power::Charging
            }
        );
        assert_eq!(
            adc(Ok(&[0x10, 0x22, 7])).0,
            State::ProXReading {
                mv: 4130,
                mode: crate::model::Power::Full
            }
        );
        assert_eq!(adc(Err(ErrCode::Protocol2(5))).0, State::Offline);
        assert_eq!(adc(Err(ErrCode::Timeout)).0, State::Unavailable);
        assert_eq!(adc(Ok(&[0, 0, 0xf])).0, State::Unavailable);
    }
    #[test]
    fn pairing_frame_from_receiver_and_matched_errors() {
        let mut frame = [0; 20];
        frame[..12].copy_from_slice(&[0x11, 255, 0x83, 0xb5, 0x20, 7, 8, 0x40, 0x93, 0x11, 0, 2]);
        let r = matching(&frame, 255, 0x83, 0xb5, Some(0x20))
            .unwrap()
            .unwrap();
        assert_eq!(
            known_mouse(u16::from_be_bytes([r.data[3], r.data[4]]), None),
            MOUSE
        );
        assert!(matching(&frame, 255, 0x83, 0xb5, Some(0x21)).is_none());
        let lost = [0x10, 1, 0x8f, 0, CLIENT, 8, 0];
        let e = matching(&lost, 1, 0, CLIENT, None).unwrap().err().unwrap();
        assert_eq!(error_state(e, true), State::Offline);
        assert!(matching(&lost, 2, 0, CLIENT, None).is_none());
        assert_eq!(error_state(ErrCode::Timeout, true), State::Unavailable);
    }
    #[test]
    fn receiver_wakes_only_on_events() {
        assert!(radio_event(&[0x11, 255, 6, 0, 0x0f, 0xa6, 1]));
        assert!(radio_event(&[0x10, 1, 0x41, 4, 0x42, 0, 0]));
        assert!(!radio_event(&[0x11, 255, 6, CLIENT, 0x0f, 0xa6, 1]));
        assert!(!radio_event(&[0x10, 1, 0x8f, 0, CLIENT, 8, 0]));
    }
}
