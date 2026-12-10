//! Présentation facultative de la mesure. L'historique reste en unités matérielles.
use crate::{
    model::{Power, PRO_X_NAME},
    Sample, State,
};
use std::{
    fs, io,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        OnceLock,
    },
};

pub const FILE: &str = "affichage-casque.txt";
pub const TEMP: &str = "affichage-casque.part";
static OPTION: OnceLock<AtomicBool> = OnceLock::new();

fn read_mode(dir: &Path) -> bool {
    match fs::read_to_string(dir.join(FILE)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => true,
        Ok(s) => s.trim() == "estimation",
        Err(_) => false,
    }
}
fn pref() -> &'static AtomicBool {
    OPTION.get_or_init(|| AtomicBool::new(crate::session::directory().is_ok_and(|d| read_mode(&d))))
}
pub fn enabled() -> bool {
    pref().load(Ordering::Acquire)
}
fn write_mode(dir: &Path, yes: bool) -> io::Result<()> {
    let tmp = dir.join(TEMP);
    fs::write(&tmp, if yes { "estimation\n" } else { "volts\n" })?;
    fs::rename(tmp, dir.join(FILE))
}
pub fn set_enabled(yes: bool) -> Result<(), String> {
    let dir = crate::session::directory().map_err(|e| e.to_string())?;
    write_mode(&dir, yes)
        .map_err(|e| format!("Impossible d’enregistrer le réglage du casque. {e}"))?;
    pref().store(yes, Ordering::Release);
    Ok(())
}
fn convert(s: &State, option: bool, curve: &impl Fn(u16) -> Option<u8>) -> State {
    match s {
        State::Cached { value, observed_at } => State::Cached {
            value: Box::new(convert(value, option, curve)),
            observed_at: *observed_at,
        },
        State::ProXReading { mv, mode } => {
            if !option {
                return State::Voltage(*mv);
            }
            if *mode != Power::OnBattery {
                return s.clone();
            }
            curve(*mv).map_or(State::Voltage(*mv), |percent| State::Estimated {
                percent,
                mv: *mv,
            })
        }
        // An older V entry has no information about charging. Never infer a percentage.
        _ => s.clone(),
    }
}
pub fn present(s: &State, option: bool) -> State {
    convert(s, option, &|mv| {
        crate::calibration::estimate(mv).map(|p| p.0)
    })
}
pub fn project(samples: &mut [Sample; 2]) {
    let headset = &mut samples[1];
    if headset.name.eq_ignore_ascii_case(PRO_X_NAME) {
        headset.state = present(&headset.state, enabled());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn charge_modes_and_voltage_only_stay_honest() {
        let curve = |mv| (mv == 3800).then_some(63);
        let read = |mode| State::ProXReading { mv: 3800, mode };
        let r = read(Power::OnBattery);
        assert_eq!(
            convert(&r, true, &curve),
            State::Estimated {
                percent: 63,
                mv: 3800
            }
        );
        assert_eq!(convert(&r, false, &curve), State::Voltage(3800));
        assert_eq!(convert(&r, true, &|_| None), State::Voltage(3800));
        for mode in [Power::Charging, Power::Full] {
            assert_eq!(convert(&read(mode), true, &|_| panic!()), read(mode));
            assert_eq!(
                convert(&read(mode), false, &|_| panic!()),
                State::Voltage(3800)
            );
        }
        for s in [
            State::Voltage(3800),
            State::Offline,
            State::Unavailable,
            State::Percent(40),
        ] {
            assert_eq!(convert(&s, true, &|_| panic!()), s);
        }
    }
    #[test]
    fn cached_toggle_preserves_provenance_and_time() {
        let wrap = |s| State::Cached {
            value: Box::new(s),
            observed_at: 123,
        };
        let raw = wrap(State::ProXReading {
            mv: 3800,
            mode: Power::OnBattery,
        });
        assert_eq!(
            convert(&raw, true, &|_| Some(63)),
            wrap(State::Estimated {
                mv: 3800,
                percent: 63
            })
        );
        assert_eq!(
            convert(&raw, false, &|_| panic!()),
            wrap(State::Voltage(3800))
        );
        assert_eq!(
            convert(&wrap(State::Voltage(3800)), true, &|_| panic!()),
            wrap(State::Voltage(3800))
        );
    }
    #[test]
    fn preference_survives_reload() {
        let dir = std::env::temp_dir().join(format!(
            "BatteriesLogitech-mode-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        assert!(read_mode(&dir));
        write_mode(&dir, false).unwrap();
        assert!(!read_mode(&dir));
        write_mode(&dir, true).unwrap();
        assert!(read_mode(&dir));
        fs::remove_file(dir.join(FILE)).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
