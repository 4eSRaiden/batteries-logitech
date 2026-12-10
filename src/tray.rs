//! Fenêtre Win32 invisible, boucle de messages et icônes de notification.
//! Le fil d'interface n'attend jamais une réponse de périphérique.
use crate::{
    extras::{Item, Kind},
    Sample, State,
};
#[path = "icons.rs"]
mod icons;

use std::cell::RefCell;
use std::collections::{BTreeSet, HashSet, VecDeque};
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
    Menu(u16),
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
        ICON => callback_id(lp).map(Event::Menu),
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

fn callback_id(lp: LPARAM) -> Option<u16> {
    let message = lp as u32;
    let id = (message >> 16) as u16;
    (message & 0xffff == WM_CONTEXTMENU && id != 0).then_some(id)
}
fn glyph(kind: Kind) -> usize {
    match kind {
        Kind::Mouse => 0,
        Kind::Headset => 1,
        Kind::Keyboard => 2,
        Kind::Gamepad => 3,
        Kind::Speaker => 4,
        Kind::Pen => 5,
        Kind::Other => 6,
    }
}
fn compact(s: &str, limit: usize) -> String {
    let mut name = String::new();
    for word in s
        .split(|c: char| c.is_control() || c.is_whitespace())
        .filter(|w| !w.is_empty())
    {
        if !name.is_empty() {
            name.push(' ');
        }
        name.push_str(word);
        if name.chars().count() > limit {
            break;
        }
    }
    if name.chars().count() > limit {
        let mut short = name
            .chars()
            .take(limit.saturating_sub(1))
            .collect::<String>();
        short.push('…');
        short
    } else {
        name
    }
}
fn extra_tip(kind: Kind, s: &Sample) -> String {
    let mut name = compact(&s.name, 40);
    if name.is_empty() {
        name = kind.label().into();
    }
    let mut tip = format!("{name} · {}", detail(&s.state));
    if !s.link.is_empty() {
        tip.push('\n');
        tip.push_str(&compact(&s.link, 70));
    }
    tip
}
/// UUID v8 du Shell, domaine différent des GUID v4 des deux icônes historiques.
/// FNV-1a 128 sur le domaine et l'identité complète, encodée en ordre réseau.
fn extra_guid_bits(id: u128) -> u128 {
    let mut h = 0x6c62272e07bb014262b821756295c58du128;
    for b in b"BatteriesLogitech/notification/extra/v1\0"
        .iter()
        .copied()
        .chain(id.to_be_bytes())
    {
        h = (h ^ u128::from(b)).wrapping_mul(0x0000000001000000000000000000013b);
    }
    (h & !0x00000000_0000_f000_c000_000000000000) | 0x00000000_0000_8000_8000_000000000000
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
        // Seule la trame du connecteur JBL engendre cette variante. Le nom
        // Bluetooth peut changer et le lien courant peut disparaître du cache.
        State::JblFlip3 {
            percent: 0..=100, ..
        } => state.readable(),
        State::Offline => "Déconnecté".into(),
        State::Cached { value, observed_at }
            if matches!(value.as_ref(), State::JblFlip3 { .. }) =>
        {
            format!(
                "Déconnecté\nDernière mesure du {} · {}",
                crate::model::observed_datetime(*observed_at),
                detail(value)
            )
        }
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
fn base(hwnd: HWND, key: Key) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: u32::from(key.callback),
        uFlags: NIF_GUID,
        guidItem: key.guid,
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
#[derive(Clone, Copy)]
struct Key {
    callback: u16,
    guid: GUID,
    extra: Option<u128>,
}
impl Key {
    fn fixed(i: usize) -> Self {
        Self {
            callback: i as u16 + 1,
            guid: IDS[i],
            extra: None,
        }
    }
    fn more(id: u128, callback: u16) -> Self {
        Self {
            callback,
            guid: GUID::from_u128(extra_guid_bits(id)),
            extra: Some(id),
        }
    }
}
struct Slot {
    kind: Kind,
    key: Key,
    sample: Sample,
    registered: bool,
    icon: Option<Icon>,
}
impl Slot {
    fn present(&mut self, hwnd: HWND, side: usize) {
        let Some(icon) = make_icon(glyph(self.kind), &self.sample.state, side) else {
            self.registered = false;
            unsafe {
                SetTimer(hwnd, REPAIR, 4000, None);
            }
            return;
        };
        let mut n = base(hwnd, self.key);
        n.uFlags |= NIF_ICON | NIF_TIP | NIF_MESSAGE | NIF_SHOWTIP;
        n.uCallbackMessage = ICON;
        n.hIcon = icon.0;
        let tip = if self.key.extra.is_some() {
            extra_tip(self.kind, &self.sample)
        } else {
            tooltip(usize::from(self.key.callback - 1), &self.sample)
        };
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
                let mut v = base(hwnd, self.key);
                v.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                Shell_NotifyIconW(NIM_SETVERSION, &v);
                self.icon = Some(icon);
            }
        }
    }
}

fn update_samples(slots: &mut [Slot], samples: [Sample; 2], hwnd: HWND, side: usize) {
    for (i, sample) in samples.into_iter().enumerate() {
        if sample != slots[i].sample || !slots[i].registered {
            slots[i].sample = sample;
            slots[i].present(hwnd, side);
        }
    }
}
#[derive(Copy, Clone)]
enum Change {
    Present,
    Remove,
}
fn apply_change(hwnd: HWND, side: usize, s: &mut Slot, c: Change) {
    match c {
        Change::Present => s.present(hwnd, side),
        Change::Remove => unsafe {
            Shell_NotifyIconW(NIM_DELETE, &base(hwnd, s.key));
        },
    }
}
fn next_callback(cursor: &mut u16, slots: &[Slot]) -> Option<u16> {
    for _ in 3..=u16::MAX {
        let v = (*cursor).max(3);
        *cursor = v.checked_add(1).unwrap_or(3);
        if !slots.iter().any(|s| s.key.callback == v) {
            return Some(v);
        }
    }
    None
}
fn reconcile(
    slots: &mut Vec<Slot>,
    cursor: &mut u16,
    items: &[Item],
    mut apply: impl FnMut(&mut Slot, Change),
) {
    let pins: HashSet<u128> = items
        .iter()
        .filter(|v| v.pinned)
        .map(|v| v.device.id)
        .collect();
    slots.retain_mut(|s| {
        if s.key.extra.is_some_and(|id| !pins.contains(&id)) {
            apply(s, Change::Remove);
            false
        } else {
            true
        }
    });
    for item in items.iter().filter(|v| v.pinned) {
        let dev = &item.device;
        let s = if let Some(at) = slots.iter().position(|s| s.key.extra == Some(dev.id)) {
            let s = &mut slots[at];
            if s.sample == dev.sample && s.kind == dev.kind && s.registered {
                continue;
            }
            s
        } else {
            let Some(callback) = next_callback(cursor, slots) else {
                continue;
            };
            slots.push(Slot {
                key: Key::more(dev.id, callback),
                kind: dev.kind,
                sample: dev.sample.clone(),
                registered: false,
                icon: None,
            });
            slots.last_mut().expect("entrée ajoutée")
        };
        s.kind = dev.kind;
        s.sample = dev.sample.clone();
        apply(s, Change::Present);
    }
}
const MENU_FIRST: i32 = 256;
struct Choice {
    id: u128,
    name: String,
    pinned: bool,
    offline: bool,
}
fn menu_choices(items: &[Item]) -> Vec<Choice> {
    let mut seen = BTreeSet::new();
    let mut v: Vec<Choice> = items
        .iter()
        .filter(|v| seen.insert(v.device.id))
        .map(|item| {
            let d = &item.device;
            let mut name = compact(&d.sample.name, 48);
            if name.is_empty() {
                name = d.kind.label().into();
            }
            Choice {
                id: d.id,
                name,
                pinned: item.pinned,
                offline: matches!(d.sample.state, State::Offline | State::Cached { .. }),
            }
        })
        .collect();
    v.sort_by_cached_key(|c| (c.name.to_lowercase(), c.id));
    let mut start = 0;
    while start < v.len() {
        let mut end = start + 1;
        while end < v.len() && v[start].name.eq_ignore_ascii_case(&v[end].name) {
            end += 1;
        }
        if end > start + 1 {
            for (i, c) in v[start..end].iter_mut().enumerate() {
                c.name.push_str(&format!(" ({})", i + 1));
            }
        }
        start = end;
    }
    for c in &mut v {
        if c.offline {
            c.name.push_str(" · déconnecté");
        }
        c.name = c.name.replace('&', "&&");
    }
    v
}
fn selection(command: i32, choices: &[Choice]) -> Option<(u128, bool)> {
    let i = usize::try_from(command.checked_sub(MENU_FIRST)?).ok()?;
    choices.get(i).map(|v| (v.id, !v.pinned))
}
fn submenu(parent: HMENU, choices: &[Choice], scanned: bool) {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        if choices.is_empty() {
            AppendMenuW(
                menu,
                MF_STRING | MF_GRAYED,
                0,
                if scanned {
                    w!("Aucun appareil supplémentaire détecté")
                } else {
                    w!("Recherche en cours…")
                },
            );
        } else {
            for (i, c) in choices
                .iter()
                .enumerate()
                .take((u16::MAX as i32 - MENU_FIRST + 1) as usize)
            {
                AppendMenuW(
                    menu,
                    MF_STRING | if c.pinned { MF_CHECKED } else { 0 },
                    MENU_FIRST as usize + i,
                    utf16z(&c.name).as_ptr(),
                );
            }
        }
        if AppendMenuW(
            parent,
            MF_POPUP,
            menu as usize,
            w!("Appareils supplémentaires"),
        ) == 0
        {
            DestroyMenu(menu);
        }
    }
}
fn open_menu(
    hwnd: HWND,
    key: Key,
    autostart: bool,
    estimate: bool,
    choices: &[Choice],
    scanned: bool,
) -> i32 {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return 0;
        }
        AppendMenuW(menu, MF_STRING, 1, w!("Actualiser maintenant"));
        submenu(menu, choices, scanned);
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
            uID: u32::from(key.callback),
            guidItem: key.guid,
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
        Shell_NotifyIconW(NIM_SETFOCUS, &base(hwnd, key));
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
    let mut slots: Vec<_> = blank()
        .into_iter()
        .enumerate()
        .map(|(i, sample)| Slot {
            key: Key::fixed(i),
            kind: if i == 0 { Kind::Mouse } else { Kind::Headset },
            sample,
            registered: false,
            icon: None,
        })
        .collect();
    let mut cursor = 3;
    let mut scanned = false;
    let mut side = dimensions(hwnd);
    unsafe {
        SetTimer(hwnd, PERIOD, PERIOD_MS, None);
        SetTimer(hwnd, REPAIR, 4000, None);
    }
    for s in &mut slots {
        s.present(hwnd, side);
    }
    reconcile(&mut slots, &mut cursor, &crate::extra_items(), |s, c| {
        apply_change(hwnd, side, s, c)
    });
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
                        for s in &mut slots {
                            if e == Event::Shell {
                                s.registered = false;
                            }
                            s.present(hwnd, side);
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
                    for s in &mut slots {
                        if !s.registered {
                            s.present(hwnd, side);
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
                    scanned = true;
                    reconcile(&mut slots, &mut cursor, &crate::extra_items(), |s, c| {
                        apply_change(hwnd, side, s, c)
                    });
                    scheduler.busy = false;
                    if scheduler.again {
                        scheduler.again = false;
                        scheduler.later(hwnd);
                    }
                }
                Event::Menu(id) => {
                    let items = crate::extra_items();
                    reconcile(&mut slots, &mut cursor, &items, |s, c| {
                        apply_change(hwnd, side, s, c)
                    });
                    let Some(key) = slots.iter().find(|s| s.key.callback == id).map(|s| s.key)
                    else {
                        continue;
                    };
                    let choices = menu_choices(&items);
                    let enabled = autorun();
                    let estimate = crate::estimate::enabled();
                    match open_menu(hwnd, key, enabled, estimate, &choices, scanned) {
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
                        c => {
                            if let Some((id, on)) = selection(c, &choices) {
                                match crate::set_extra_pinned(id, on) {
                                    Ok(()) => {
                                        reconcile(
                                            &mut slots,
                                            &mut cursor,
                                            &crate::extra_items(),
                                            |s, c| apply_change(hwnd, side, s, c),
                                        );
                                        if on {
                                            scheduler.start(hwnd);
                                        }
                                    }
                                    Err(e) => unsafe {
                                        MessageBoxW(
                                            hwnd,
                                            utf16z(&e).as_ptr(),
                                            w!("Appareils supplémentaires"),
                                            MB_OK | MB_ICONWARNING,
                                        );
                                    },
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    HWND_ACTIVE.store(0, Ordering::Release);
    drop(scheduler);
    unsafe {
        for s in &slots {
            Shell_NotifyIconW(NIM_DELETE, &base(hwnd, s.key));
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
    fn flip3_tip_has_reported_percent_and_its_five_step_representation() {
        for (n, k) in [
            (0, 0),
            (1, 1),
            (20, 1),
            (21, 2),
            (40, 2),
            (41, 3),
            (60, 3),
            (61, 4),
            (80, 4),
            (81, 5),
            (100, 5),
        ] {
            let item = choice_item(
                99,
                "JBL Flip 3",
                true,
                Kind::Speaker,
                State::JblFlip3 {
                    percent: n,
                    charging: false,
                },
            );
            let tip = extra_tip(Kind::Speaker, &item.device.sample);
            assert!(tip.starts_with(&format!("JBL Flip 3 · {n} % · {k}/5")));
            assert!(tip.contains("sur batterie"));
            assert!(!tip.contains('≈'));
        }
        let generic = choice_item(99, "JBL Flip 3", true, Kind::Speaker, State::Percent(60));
        assert!(!extra_tip(Kind::Speaker, &generic.device.sample).contains("/5"));
        let now = State::JblFlip3 {
            percent: 10,
            charging: true,
        };
        assert!(detail(&now).contains("en charge"));
        let t = 1770000000;
        let cached = Sample {
            name: "Enceinte du salon".into(),
            link: "Absent de l’inventaire Windows".into(),
            state: State::Cached {
                value: Box::new(now),
                observed_at: t,
            },
        };
        let tip = extra_tip(Kind::Speaker, &cached);
        for field in [
            "Déconnecté",
            "Dernière mesure",
            &crate::model::observed_datetime(t),
            "10 % · 1/5",
            "en charge",
        ] {
            assert!(tip.contains(field));
        }
        assert!(!detail(&State::JblFlip3 {
            percent: 101,
            charging: false
        })
        .contains("/5"));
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
    fn choice_item(id: u128, name: &str, pinned: bool, kind: Kind, state: State) -> Item {
        Item {
            device: crate::extras::Device {
                id,
                kind,
                sample: Sample {
                    name: name.into(),
                    link: "Bluetooth".into(),
                    state,
                },
            },
            pinned,
        }
    }

    #[test]
    fn menu_routes_using_its_snapshot_and_escapes_device_names() {
        let a = choice_item(
            21,
            "  A&B\tMedia ",
            false,
            Kind::Keyboard,
            State::Percent(75),
        );
        let b = choice_item(34, "Console", true, Kind::Gamepad, State::Offline);
        let choices = menu_choices(&[b, a]);
        assert_eq!(
            (choices[0].name.as_str(), choices[1].name.as_str()),
            ("A&&B Media", "Console · déconnecté")
        );
        assert_eq!(selection(MENU_FIRST, &choices), Some((21, true)));
        assert_eq!(selection(MENU_FIRST + 1, &choices), Some((34, false)));
        for unknown in [-1, 0, 1, 2, 3, 4, MENU_FIRST + 2] {
            assert_eq!(selection(unknown, &choices), None);
        }
        unsafe {
            let menu = CreatePopupMenu();
            assert!(!menu.is_null());
            submenu(menu, &choices, true);
            let sub = GetSubMenu(menu, 0);
            let count = GetMenuItemCount(sub);
            let ids = [GetMenuItemID(sub, 0), GetMenuItemID(sub, 1)];
            let checked = GetMenuState(sub, MENU_FIRST as u32 + 1, MF_BYCOMMAND) & MF_CHECKED != 0;
            DestroyMenu(menu);
            assert_eq!(count, 2);
            assert_eq!(ids, [MENU_FIRST as u32, MENU_FIRST as u32 + 1]);
            assert!(checked);
        }
        let title = extra_tip(
            Kind::Keyboard,
            &choice_item(
                1,
                "",
                false,
                Kind::Keyboard,
                State::Cached {
                    value: Box::new(State::Percent(80)),
                    observed_at: 20,
                },
            )
            .device
            .sample,
        );
        assert!(title.contains("Clavier · Déconnecté"));
        assert!(title.contains("80 %"));
    }

    #[test]
    fn shell_keys_are_stable_across_unpins_and_dont_alias_primary_icons() {
        let a = Key::fixed(0);
        let b = Key::fixed(1);
        assert_eq!((a.callback, b.callback), (1, 2));
        assert_eq!(a.guid.data1, 0x3551decf);
        assert_eq!(b.guid.data1, 0x8f4dc7b8);
        let mut v = vec![];
        let mut cursor = 3;
        let item = choice_item(0x1234, "Essai", true, Kind::Gamepad, State::Percent(11));
        let mut actions = vec![];
        let mut touch = |slot: &mut Slot, c: Change| {
            slot.registered = true;
            actions.push(matches!(c, Change::Present));
        };
        reconcile(&mut v, &mut cursor, std::slice::from_ref(&item), &mut touch);
        let first = v[0].key;
        assert_eq!(
            callback_id(((first.callback as isize) << 16) | WM_CONTEXTMENU as isize),
            Some(first.callback)
        );
        assert!(callback_id(((first.callback as isize) << 16) | WM_MOUSEMOVE as isize).is_none());
        assert!(callback_id(WM_CONTEXTMENU as isize).is_none());
        let guid = extra_guid_bits(0x1234);
        assert_eq!((guid >> 76) & 15, 8);
        let names: HashSet<_> = (0..128).map(|k| extra_guid_bits(1 << k)).collect();
        assert_eq!(names.len(), 128);
        reconcile(&mut v, &mut cursor, std::slice::from_ref(&item), &mut touch); // stable, pas de doublon
        reconcile(&mut v, &mut cursor, &[], &mut touch);
        assert!(v.is_empty());
        reconcile(&mut v, &mut cursor, &[item], &mut touch);
        assert_ne!(first.callback, v[0].key.callback);
        assert_eq!(first.guid.data1, v[0].key.guid.data1);
        assert_eq!(first.guid.data4, v[0].key.guid.data4);
        assert_eq!(actions, vec![true, false, true]);
    }

    /// Ne pas lancer dans les tests ordinaires. Exige une session avec Explorer.
    /// Utilise un identifiant éphémère, sans lire de matériel ni écrire les réglages.
    #[test]
    #[ignore = "recette visuelle facultative avec l’Explorateur Windows"]
    fn extra_icon_registers_then_disappears_from_explorer() {
        let dev_id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            ^ ((std::process::id() as u128) << 96);
        let item = choice_item(
            dev_id,
            "Recette · appareil fictif",
            true,
            Kind::Keyboard,
            State::Unavailable,
        );
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("Recette icône facultative"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            )
        };
        assert!(!hwnd.is_null());
        let mut v = vec![];
        let mut cursor = 3;
        reconcile(&mut v, &mut cursor, &[item], |s, c| {
            apply_change(hwnd, 16, s, c)
        });
        let key = v[0].key;
        let registered = v[0].registered;
        let id = NOTIFYICONIDENTIFIER {
            cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: hwnd,
            uID: key.callback.into(),
            guidItem: key.guid,
        };
        let mut rect = RECT::default();
        let mut before = -1;
        for _ in 0..15 {
            before = unsafe { Shell_NotifyIconGetRect(&id, &mut rect) };
            if before >= 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let geometry = (rect.right - rect.left, rect.bottom - rect.top);
        reconcile(&mut v, &mut cursor, &[], |s, c| {
            apply_change(hwnd, 16, s, c)
        });
        let mut after = 0;
        for _ in 0..15 {
            after = unsafe { Shell_NotifyIconGetRect(&id, &mut rect) };
            if after < 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        unsafe {
            DestroyWindow(hwnd);
        }
        println!("NIM_ADD={registered} GetRect avant={before:#x}, taille={geometry:?}, après NIM_DELETE={after:#x}");
        assert!(registered);
        assert!(before >= 0);
        assert!(geometry.0 > 0 && geometry.1 > 0);
        assert!(after < 0);
        assert!(v.is_empty());
    }
}
