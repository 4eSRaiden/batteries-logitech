#![windows_subsystem = "windows"]

mod calibration;
mod estimate;
mod extras;
mod history;
mod jbl;
mod model;
mod receiver;
mod session;
mod tray;
mod winbattery;

pub use model::{Sample, State};
use std::{
    env, fs, io,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, OnceLock,
    },
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Foundation::SYSTEMTIME,
    System::SystemInformation::GetLocalTime,
    UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK},
};

static LAST: Mutex<Option<[Sample; 2]>> = Mutex::new(None);
static DISPLAY_INPUT: Mutex<Option<([Sample; 2], SYSTEMTIME)>> = Mutex::new(None);
static HISTORY: OnceLock<Mutex<history::History>> = OnceLock::new();
static CATALOG: OnceLock<Mutex<extras::Catalog>> = OnceLock::new();
static INVENTORY_COMPLETE: AtomicBool = AtomicBool::new(false);

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn catalog() -> &'static Mutex<extras::Catalog> {
    CATALOG.get_or_init(|| {
        Mutex::new(
            session::directory()
                .map(|d| extras::Catalog::load(&d))
                .unwrap_or_default(),
        )
    })
}
pub(crate) fn extra_items() -> Vec<extras::Item> {
    catalog()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .items(unix_now())
}
pub(crate) fn set_extra_pinned(id: u128, on: bool) -> Result<(), String> {
    let dir = session::directory().map_err(|e| e.to_string())?;
    let mut c = catalog().lock().unwrap_or_else(|e| e.into_inner());
    let mut next = c.clone();
    next.set_pinned(id, on)?;
    next.save(&dir)
        .map_err(|e| format!("Impossible d’enregistrer ce choix. {e}"))?;
    *c = next;
    drop(c);
    // Keep on-demand diagnostics in sync even when unpinning does not trigger a scan.
    let _ = current_display();
    Ok(())
}
struct Primary {
    samples: [Sample; 2],
    ids: [Option<u128>; 2],
    from_radio: [bool; 2],
}
fn collect(save_extra: bool) -> Primary {
    // Never hold the selection lock while a device is answering.
    let pinned = catalog()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pinned_ids();
    let (mut win, inventory, identities) = winbattery::scan_identified(&pinned);
    {
        let mut c = catalog().lock().unwrap_or_else(|e| e.into_inner());
        INVENTORY_COMPLETE.store(inventory.complete, Ordering::Release);
        c.apply(inventory, unix_now());
        if save_extra {
            if let Ok(d) = session::directory() {
                let _ = c.save(&d);
            }
        }
    }
    let needed = std::array::from_fn(|i| model::needs_receiver(win[i].as_ref()));
    let mut radio = if needed.iter().any(|b| *b) {
        receiver::scan(needed)
    } else {
        [None, None]
    };
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let chosen: [model::Chosen; 2] = std::array::from_fn(|i| {
        model::select_identified(
            i,
            win[i].take(),
            radio[i].take(),
            last.as_ref().map(|s| &s[i]),
            identities.windows[i],
            identities.radio[i],
        )
    });
    let ids = chosen.each_ref().map(|c| c.id);
    let from_radio = chosen.each_ref().map(|c| c.from_radio);
    let samples = chosen.map(|c| c.sample);
    *last = Some(samples.clone());
    Primary {
        samples,
        ids,
        from_radio,
    }
}

fn local_time() -> SYSTEMTIME {
    let mut now = unsafe { std::mem::zeroed() };
    unsafe {
        GetLocalTime(&mut now);
    }
    now
}
fn report(s: &[Sample; 2], now: SYSTEMTIME) -> String {
    let mut text = format!("Batteries Logitech {}\r\nLecture du {:02}/{:02}/{} à {:02}:{:02}:{:02} (heure du poste)\r\n", env!("CARGO_PKG_VERSION"), now.wDay, now.wMonth, now.wYear, now.wHour, now.wMinute, now.wSecond);
    for (i, sample) in s.iter().enumerate() {
        text.push_str(&format!(
            "\r\n{} · {}\r\n  {}\r\n  {}\r\n",
            model::ROLES[i],
            sample.state.readable(),
            sample.name,
            sample.link
        ));
    }
    text.push_str("\r\nAppareils supplémentaires\r\n");
    let items = extra_items();
    if items.is_empty() {
        text.push_str("  Aucun accessoire supplémentaire détecté.\r\n");
    }
    if !INVENTORY_COMPLETE.load(Ordering::Acquire) {
        text.push_str("  Inventaire Windows partiel.\r\n");
    }
    for i in items {
        let s = i.device.sample;
        text.push_str(&format!(
            "  [{}] {} · {} · {} · {}\r\n",
            if i.pinned {
                "épinglé"
            } else {
                "disponible dans le menu"
            },
            s.name,
            i.device.kind.label(),
            s.state.readable(),
            s.link
        ));
    }
    text
}
fn refresh() -> [Sample; 2] {
    let Primary {
        samples: mut s,
        ids,
        from_radio,
    } = collect(true);
    if let Ok(d) = session::directory() {
        let history = HISTORY.get_or_init(|| Mutex::new(history::History::load(&d)));
        let mut history = history.lock().unwrap_or_else(|e| e.into_inner());
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        for i in 0..2 {
            if from_radio[i] && s[i].name == ["PRO X SUPERLIGHT", model::PRO_X_NAME][i] {
                if let Some(id) = ids[i] {
                    history.bind_legacy_if_unique(i, id, &s[i].name);
                }
            }
        }
        s = history.apply_identified(s, now, ids);
        let _ = history.save(&d);
    }
    *DISPLAY_INPUT.lock().unwrap_or_else(|e| e.into_inner()) = Some((s.clone(), local_time()));
    // Prime the read-only local model on the worker. No foreground radio reads.
    estimate::project(&mut s);
    s
}
pub(crate) fn current_display() -> Option<[Sample; 2]> {
    let (mut s, at) = DISPLAY_INPUT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    for sample in &mut s {
        if matches!(sample.state,State::Cached{observed_at,..} if now.checked_sub(observed_at).is_none_or(|age|age>=history::TTL))
        {
            sample.state = State::Offline;
        }
    }
    estimate::project(&mut s);
    if let Ok(d) = session::directory() {
        let tmp = d.join("etat.part");
        if fs::write(&tmp, report(&s, at)).is_ok() {
            let _ = fs::rename(tmp, d.join(session::STATE_FILE));
        }
    }
    Some(s)
}

fn run() -> io::Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [arg] if arg == "--desinstaller" => return session::uninstall(),
        [arg] if arg == "--mettre-a-jour" => return session::update(),
        [arg, file] if arg == "--diagnostic" => {
            // Une deuxième sonde ne doit pas interférer avec le dialogue radio en cours.
            if let Some(_instance) = session::lock("Session")? {
                let mut s = collect(false).samples;
                estimate::project(&mut s);
                return fs::write(Path::new(file), report(&s, local_time()));
            }
            let snapshot = fs::read(session::directory()?.join(session::STATE_FILE))?;
            return fs::write(Path::new(file), snapshot);
        }
        [] => (),
        _ => {
            return Err(io::Error::other(
                "Options disponibles : --diagnostic <fichier>, --mettre-a-jour, --desinstaller.",
            ))
        }
    }
    if session::dispatch_install()? {
        return Ok(());
    }
    let Some(_instance) = session::lock("Session")? else {
        return Ok(());
    };
    // L'interface ne dépend pas du temps d'initialisation des observateurs.
    let _bluetooth = winbattery::watch(tray::connection_changed);
    receiver::watch(tray::connection_changed);
    tray::run(refresh, session::auto, session::set_auto).map_err(io::Error::other)
}

fn main() {
    if let Err(e) = run() {
        let text = session::wide(format!("Batteries Logitech\n\n{e}"));
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                session::wide("Batteries Logitech").as_ptr(),
                MB_ICONERROR | MB_OK,
            );
        }
        std::process::exit(1);
    }
}
