//! Fenêtre Win32 invisible, boucle de messages et icônes de notification.
//! Le fil d'interface n'attend jamais une réponse de périphérique.
use crate::{Sample, State};
#[path = "icons.rs"]
mod icons;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::time::{Duration, Instant};
use windows_sys::core::{w, GUID};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::{HiDpi::*, Shell::*, WindowsAndMessaging::*};

const IDS: [GUID; 2] = [
    GUID::from_u128(0x3551decf_bca8_49ff_b4aa_793d27d1dca7),
    GUID::from_u128(0x8f4dc7b8_85ec_4ec3_91cb_65f2388232e5),
];
const DEVICES: [&str; 2] = ["Souris Logitech", "Casque Logitech"];
const WAKE: u32 = WM_APP + 1;
const ICON: u32 = WM_APP + 2;
const RESULTS: u32 = WM_APP + 3;
const CHANGED: u32 = WM_APP + 4;
const PERIOD: usize = 1;
const DELAY: usize = 2;
const REPAIR: usize = 3;
const PERIOD_MS: u32 = 60_000;
const MIN_GAP: Duration = Duration::from_secs(8);
static HWND_ACTIVE: AtomicUsize = AtomicUsize::new(0);
static EXPLORER_MESSAGE: AtomicU32 = AtomicU32::new(0);

/// Les watchers d'association peuvent signaler une mise à jour depuis n'importe quel fil.
pub fn connection_changed() {
    let win = HWND_ACTIVE.load(Ordering::Acquire);
    if win != 0 {
        unsafe {
            PostMessageW(win as HWND, CHANGED, 0, 0);
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum Event {
    Stop,
    Shell,
    Paint,
    Change,
    Tick,
    Delayed,
    Repair,
    Result,
    Menu(usize),
}
thread_local! { static QUEUE: RefCell<VecDeque<Event>> = const { RefCell::new(VecDeque::new()) }; }

fn enqueue(hwnd: HWND, event: Event) {
    // Une fenêtre contextuelle utilise sa propre boucle Windows. Les notifications
    // arrivées pendant le menu sont conservées jusqu'au retour à la boucle principale.
    let wake = QUEUE.with(|cell| {
        let mut q = cell.borrow_mut();
        if q.contains(&event) {
            return false;
        }
        q.push_back(event);
        true
    });
    if wake {
        unsafe {
            PostMessageW(hwnd, WAKE, 0, 0);
        }
    }
}
unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let event = match msg {
        WM_CLOSE => Some(Event::Stop),
        WM_ENDSESSION if wp != 0 => Some(Event::Stop),
        WM_QUERYENDSESSION => return 1,
        WM_DEVICECHANGE
            if matches!(
                wp as u32,
                DBT_DEVICEARRIVAL | DBT_DEVICEREMOVECOMPLETE | DBT_DEVNODES_CHANGED
            ) =>
        {
            Some(Event::Change)
        }
        WM_POWERBROADCAST
            if matches!(
                wp as u32,
                PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND | PBT_APMRESUMECRITICAL
            ) =>
        {
            Some(Event::Change)
        }
        WM_DPICHANGED | WM_DISPLAYCHANGE | WM_SETTINGCHANGE => Some(Event::Paint),
        WM_TIMER if wp == PERIOD => Some(Event::Tick),
        WM_TIMER if wp == DELAY => Some(Event::Delayed),
        WM_TIMER if wp == REPAIR => Some(Event::Repair),
        RESULTS => Some(Event::Result),
        CHANGED => Some(Event::Change),
        ICON if (lp as u32 & 0xffff) == WM_CONTEXTMENU => Some(Event::Menu(
            (((lp as u32 >> 16) & 0xffff).saturating_sub(1) as usize).min(1),
        )),
        m if m != 0 && m == EXPLORER_MESSAGE.load(Ordering::Relaxed) => Some(Event::Shell),
        WAKE => return 0,
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    };
    if let Some(e) = event {
        enqueue(hwnd, e);
    }
    if msg == WM_POWERBROADCAST {
        1
    } else {
        0
    }
}

fn detail(state: &State) -> String {
    match state {
        State::Percent(n) if *n <= 100 => format!("{n} %"),
        State::Voltage(mv) => format!(
            "{},{:03} V · Pourcentage indisponible",
            mv / 1000,
            mv % 1000
        ),
        State::Label(s) => s.clone(),
        State::Estimated { .. } | State::ProXReading { .. } => state.readable(),
        State::Offline => "Déconnecté".into(),
        State::Cached { value, observed_at } => format!(
            "Déconnecté\nDernière mesure à {} · {}",
            crate::model::observed_time(*observed_at),
            detail(value)
        ),
        _ => "Niveau indisponible".into(),
    }
}
fn tooltip(slot: usize, s: &Sample) -> String {
    let mut tip = format!("{} · {}", DEVICES[slot], detail(&s.state));
    let mut details = Vec::new();
    if !s.name.is_empty() && s.name != DEVICES[slot] {
        details.push(s.name.as_str());
    }
    if !s.link.is_empty() {
        details.push(s.link.as_str());
    }
    if !details.is_empty() {
        tip.push('\n');
        tip.push_str(&details.join(" · "));
    }
    tip
}
fn blank() -> [Sample; 2] {
    DEVICES.map(|name| Sample {
        name: name.into(),
        link: String::new(),
        state: State::Unavailable,
    })
}
fn utf16z(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

struct Icon(HICON);
impl Drop for Icon {
    fn drop(&mut self) {
        unsafe {
            DestroyIcon(self.0);
        }
    }
}
fn make_icon(slot: usize, state: &State, side: usize) -> Option<Icon> {
    let pixels = icons::raster(slot, state, side);
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: side as i32,
            biHeight: -(side as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        let mut plane = null_mut();
        let color = CreateDIBSection(null_mut(), &info, DIB_RGB_COLORS, &mut plane, null_mut(), 0);
        if color.is_null() || plane.is_null() {
            if !color.is_null() {
                DeleteObject(color);
            }
            return None;
        }
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), plane.cast::<u32>(), pixels.len());
        // Masque monochrome explicite, scanlines alignées sur des mots de 16 bits.
        let stride = side.div_ceil(16) * 2;
        let mut and_mask = vec![0u8; stride * side];
        for y in 0..side {
            for x in 0..side {
                if pixels[y * side + x] == 0 {
                    and_mask[(side - 1 - y) * stride + x / 8] |= 0x80 >> (x % 8);
                }
            }
        }
        let mask = CreateBitmap(side as i32, side as i32, 1, 1, and_mask.as_ptr().cast());
        let icon = if mask.is_null() {
            null_mut()
        } else {
            let i = ICONINFO {
                fIcon: 1,
                hbmMask: mask,
                hbmColor: color,
                ..Default::default()
            };
            let h = CreateIconIndirect(&i);
            DeleteObject(mask);
            h
        };
        DeleteObject(color);
        (!icon.is_null()).then(|| Icon(icon))
    }
}
fn base(hwnd: HWND, slot: usize) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: slot as u32 + 1,
        uFlags: NIF_GUID,
        guidItem: IDS[slot],
        ..Default::default()
    }
}
fn dimensions(hwnd: HWND) -> usize {
    unsafe {
        let taskbar = FindWindowW(w!("Shell_TrayWnd"), null());
        let dpi = GetDpiForWindow(if taskbar.is_null() { hwnd } else { taskbar });
        GetSystemMetricsForDpi(SM_CXSMICON, dpi.max(96)).clamp(16, 128) as usize
    }
}
struct Slot {
    sample: Sample,
    registered: bool,
    icon: Option<Icon>,
}
impl Slot {
    fn present(&mut self, hwnd: HWND, i: usize, side: usize) {
        let Some(icon) = make_icon(i, &self.sample.state, side) else {
            self.registered = false;
            unsafe {
                SetTimer(hwnd, REPAIR, 4000, None);
            }
            return;
        };
        let mut n = base(hwnd, i);
        n.uFlags |= NIF_ICON | NIF_TIP | NIF_MESSAGE | NIF_SHOWTIP;
        n.uCallbackMessage = ICON;
        n.hIcon = icon.0;
        let tip = tooltip(i, &self.sample);
        let mut wide: Vec<u16> = tip.encode_utf16().take(127).collect();
        if wide.last().is_some_and(|v| (0xd800..=0xdbff).contains(v)) {
            wide.pop();
        }
        n.szTip[..wide.len()].copy_from_slice(&wide);
        unsafe {
            let ops = if self.registered {
                [NIM_MODIFY, NIM_ADD]
            } else {
                [NIM_ADD, NIM_MODIFY]
            };
            let ok = ops.into_iter().any(|op| Shell_NotifyIconW(op, &n) != 0);
            self.registered = ok;
            if !ok {
                SetTimer(hwnd, REPAIR, 4000, None);
            }
            if ok {
                let mut v = base(hwnd, i);
                v.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                Shell_NotifyIconW(NIM_SETVERSION, &v);
                self.icon = Some(icon);
            }
        }
    }
}

fn update_samples(slots: &mut [Slot; 2], samples: [Sample; 2], hwnd: HWND, side: usize) {
    for (i, sample) in samples.into_iter().enumerate() {
        if sample != slots[i].sample || !slots[i].registered {
            slots[i].sample = sample;
            slots[i].present(hwnd, i, side);
        }
    }
}
fn open_menu(hwnd: HWND, slot: usize, autostart: bool, estimate: bool) -> i32 {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return 0;
        }
        AppendMenuW(menu, MF_STRING, 1, w!("Actualiser maintenant"));
        AppendMenuW(
            menu,
            MF_STRING | if estimate { MF_CHECKED } else { 0 },
            4,
            w!("Estimer le % du casque"),
        );
        AppendMenuW(
            menu,
            MF_STRING | if autostart { MF_CHECKED } else { 0 },
            2,
            w!("Lancer à l’ouverture de session"),
        );
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(menu, MF_STRING, 3, w!("Quitter"));
        let mut p = POINT::default();
        GetCursorPos(&mut p);
        let mut rect = RECT::default();
        let id = NOTIFYICONIDENTIFIER {
            cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: hwnd,
            uID: slot as u32 + 1,
            guidItem: IDS[slot],
        };
        if Shell_NotifyIconGetRect(&id, &mut rect) >= 0
            && (p.x < rect.left || p.x >= rect.right || p.y < rect.top || p.y >= rect.bottom)
        {
            p.x = (rect.left + rect.right) / 2;
            p.y = rect.top;
        }
        SetForegroundWindow(hwnd);
        let command = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
            p.x,
            p.y,
            0,
            hwnd,
            null(),
        );
        DestroyMenu(menu);
        PostMessageW(hwnd, WM_NULL, 0, 0);
        Shell_NotifyIconW(NIM_SETFOCUS, &base(hwnd, slot));
        command
    }
}
struct Scheduler {
    jobs: SyncSender<()>,
    last: Option<Instant>,
    pending: bool,
    busy: bool,
    again: bool,
}
impl Scheduler {
    fn later(&mut self, hwnd: HWND) {
        if self.pending {
            return;
        }
        let remaining = self
            .last
            .map_or(Duration::ZERO, |t| MIN_GAP.saturating_sub(t.elapsed()));
        let wait = remaining.max(Duration::from_millis(1500));
        self.pending = unsafe { SetTimer(hwnd, DELAY, wait.as_millis() as u32, None) } != 0;
    }
    fn start(&mut self, hwnd: HWND) {
        if self.busy {
            self.again = true;
            return;
        }
        if self.last.is_some_and(|t| t.elapsed() < MIN_GAP) {
            self.later(hwnd);
            return;
        }
        self.busy = self.jobs.try_send(()).is_ok();
        if self.busy {
            self.last = Some(Instant::now());
            self.again = false;
        }
    }
}

pub fn run(
    scan: fn() -> [Sample; 2],
    autorun: fn() -> bool,
    set_autorun: fn(bool) -> Result<(), String>,
) -> Result<(), String> {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let class = w!("BatteriesLogitech.Tray.v1");
    let instance = unsafe { GetModuleHandleW(null()) };
    let wc = WNDCLASSW {
        lpfnWndProc: Some(wndproc),
        hInstance: instance,
        lpszClassName: class,
        ..Default::default()
    };
    if unsafe { RegisterClassW(&wc) } == 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    EXPLORER_MESSAGE.store(
        unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
        Ordering::Relaxed,
    );
    // Fenêtre de premier niveau cachée (une fenêtre HWND_MESSAGE manquerait les diffusions).
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class,
            w!("Batteries Logitech"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            instance,
            null(),
        )
    };
    if hwnd.is_null() {
        return Err(std::io::Error::last_os_error().to_string());
    }

    let filter = DEV_BROADCAST_DEVICEINTERFACE_W {
        dbcc_size: size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
        dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE,
        dbcc_classguid: GUID::from_u128(0x4d1e55b2_f16f_11cf_88cb_001111000030),
        ..Default::default()
    };
    let devices = unsafe {
        RegisterDeviceNotificationW(
            hwnd,
            (&filter as *const DEV_BROADCAST_DEVICEINTERFACE_W).cast(),
            DEVICE_NOTIFY_WINDOW_HANDLE,
        )
    };
    let (jobs, requests) = mpsc::sync_channel::<()>(1);
    let (out, incoming) = mpsc::channel::<[Sample; 2]>();
    let win = hwnd as usize;
    let worker = std::thread::Builder::new()
        .name("battery-reader".into())
        .spawn(move || {
            while let Ok(()) = requests.recv() {
                let result = std::panic::catch_unwind(scan).unwrap_or_else(|_| blank());
                if out.send(result).is_err() {
                    break;
                }
                unsafe {
                    PostMessageW(win as HWND, RESULTS, 0, 0);
                }
            }
        });
    if let Err(e) = worker {
        unsafe {
            if !devices.is_null() {
                UnregisterDeviceNotification(devices);
            }
            DestroyWindow(hwnd);
        }
        return Err(e.to_string());
    }
    HWND_ACTIVE.store(win, Ordering::Release);
    let mut scheduler = Scheduler {
        jobs,
        last: None,
        pending: false,
        busy: false,
        again: false,
    };
    let mut slots = blank().map(|sample| Slot {
        sample,
        registered: false,
        icon: None,
    });
    let mut side = dimensions(hwnd);
    unsafe {
        SetTimer(hwnd, PERIOD, PERIOD_MS, None);
        SetTimer(hwnd, REPAIR, 4000, None);
    }
    for (i, s) in slots.iter_mut().enumerate() {
        s.present(hwnd, i, side);
    }
    scheduler.start(hwnd);
    let mut error = None;
    let mut msg = MSG::default();
    'outer: loop {
        let r = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
        if r <= 0 {
            if r < 0 {
                error = Some(std::io::Error::last_os_error().to_string());
            }
            break;
        }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        while let Some(e) = QUEUE.with(|q| q.borrow_mut().pop_front()) {
            match e {
                Event::Stop => break 'outer,
                Event::Shell | Event::Paint => {
                    let actual = dimensions(hwnd);
                    if e == Event::Shell || actual != side {
                        side = actual;
                        for (i, s) in slots.iter_mut().enumerate() {
                            if e == Event::Shell {
                                s.registered = false;
                            }
                            s.present(hwnd, i, side);
                        }
                    }
                }
                Event::Change => scheduler.later(hwnd),
                Event::Tick => scheduler.start(hwnd),
                Event::Delayed => {
                    unsafe {
                        KillTimer(hwnd, DELAY);
                    }
                    scheduler.pending = false;
                    scheduler.start(hwnd);
                }
                Event::Repair => {
                    for (i, s) in slots.iter_mut().enumerate() {
                        if !s.registered {
                            s.present(hwnd, i, side);
                        }
                    }
                    if slots.iter().all(|s| s.registered) {
                        unsafe {
                            KillTimer(hwnd, REPAIR);
                        }
                    }
                }
                Event::Result => {
                    while let Ok(samples) = incoming.try_recv() {
                        update_samples(
                            &mut slots,
                            crate::current_display().unwrap_or(samples),
                            hwnd,
                            side,
                        );
                    }
                    scheduler.busy = false;
                    if scheduler.again {
                        scheduler.again = false;
                        scheduler.later(hwnd);
                    }
                }
                Event::Menu(i) => {
                    let enabled = autorun();
                    let estimate = crate::estimate::enabled();
                    match open_menu(hwnd, i, enabled, estimate) {
                        1 => scheduler.start(hwnd),
                        2 => {
                            if let Err(e) = set_autorun(!enabled) {
                                unsafe {
                                    MessageBoxW(
                                        hwnd,
                                        utf16z(&e).as_ptr(),
                                        w!("Démarrage de Batteries Logitech"),
                                        MB_OK | MB_ICONWARNING,
                                    );
                                }
                            }
                        }
                        3 => break 'outer,
                        4 => match crate::estimate::set_enabled(!estimate) {
                            Ok(()) => {
                                if let Some(samples) = crate::current_display() {
                                    update_samples(&mut slots, samples, hwnd, side);
                                } else {
                                    scheduler.start(hwnd);
                                }
                            }
                            Err(e) => unsafe {
                                MessageBoxW(
                                    hwnd,
                                    utf16z(&e).as_ptr(),
                                    w!("Estimation du casque"),
                                    MB_OK | MB_ICONWARNING,
                                );
                            },
                        },
                        _ => (),
                    }
                }
            }
        }
    }
    HWND_ACTIVE.store(0, Ordering::Release);
    drop(scheduler);
    unsafe {
        for i in 0..2 {
            Shell_NotifyIconW(NIM_DELETE, &base(hwnd, i));
        }
        if !devices.is_null() {
            UnregisterDeviceNotification(devices);
        }
        DestroyWindow(hwnd);
        UnregisterClassW(class, instance);
    }
    error.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn qualitative_value_survives_and_no_false_zero() {
        let mut s = blank()[0].clone();
        s.state = State::Label("Faible".into());
        assert_eq!(tooltip(0, &s), "Souris Logitech · Faible");
        s.state = State::Voltage(3805);
        assert!(tooltip(1, &s).starts_with("Casque Logitech · 3,805 V · Pourcentage indisponible"));
        s.state = State::Unavailable;
        assert_eq!(
            tooltip(1, &s),
            "Casque Logitech · Niveau indisponible\nSouris Logitech"
        );
        s.state = State::Offline;
        assert!(tooltip(0, &s).ends_with("Déconnecté"));
    }
    #[test]
    fn cached_tooltip_exposes_disconnection_time_value_and_device() {
        let s = Sample {
            name: "PRO X".into(),
            link: "USB LIGHTSPEED".into(),
            state: State::Cached {
                value: Box::new(State::Voltage(3805)),
                observed_at: 1770000000,
            },
        };
        let tip = tooltip(1, &s);
        for field in [
            "Déconnecté",
            "Dernière mesure",
            &crate::model::observed_time(1770000000),
            "3,805 V",
            "PRO X",
            "USB LIGHTSPEED",
        ] {
            assert!(tip.contains(field));
        }
        assert!(tip.encode_utf16().count() < 128);
    }
    #[test]
    fn native_icons_are_created_at_standard_dpis() {
        for side in [16, 20, 24, 32, 48] {
            for i in 0..2 {
                let icon = make_icon(i, &State::Percent(100), side).unwrap();
                unsafe {
                    let mut info = ICONINFO::default();
                    assert_ne!(GetIconInfo(icon.0, &mut info), 0);
                    assert_ne!(info.fIcon, 0);
                    let mut bitmap = BITMAP::default();
                    assert!(
                        GetObjectW(
                            info.hbmColor,
                            size_of::<BITMAP>() as i32,
                            (&mut bitmap as *mut BITMAP).cast()
                        ) > 0
                    );
                    assert_eq!(
                        (bitmap.bmWidth, bitmap.bmHeight),
                        (side as i32, side as i32)
                    );
                    DeleteObject(info.hbmColor);
                    DeleteObject(info.hbmMask);
                }
            }
        }
    }
}
