//! Windows Plug-and-Play properties, paired Bluetooth endpoints and the standard BAS.
//! All measurements are read-only. No pairing, scanning for new radios or forced connection.
use crate::{
    extras::{Device, Inventory, Kind},
    Sample, State,
};
use std::{
    collections::BTreeMap,
    marker::PhantomData,
    ptr,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};
use windows::{
    core::{IInspectable, Interface, RuntimeType, GUID, HSTRING},
    Devices::{
        Bluetooth::{
            BluetoothCacheMode, BluetoothConnectionStatus, BluetoothDevice, BluetoothLEDevice,
            GenericAttributeProfile::{
                GattCharacteristicUuids, GattCommunicationStatus, GattServiceUuids,
            },
        },
        Enumeration::{
            DeviceInformation, DeviceInformationKind, DeviceInformationUpdate, DeviceWatcher,
        },
    },
    Foundation::{
        AsyncOperationCompletedHandler, AsyncStatus, Collections::IIterable, IAsyncOperation,
        IPropertyValue, PropertyType, TypedEventHandler,
    },
    Storage::Streams::DataReader,
    Win32::System::WinRT::{
        RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED, RO_INIT_SINGLETHREADED,
    },
};
use windows_sys::Win32::{
    Devices::{DeviceAndDriverInstallation::*, Properties::*},
    Foundation::{GetLastError, DEVPROPKEY, ERROR_NO_MORE_ITEMS},
};

const CONNECTED: &str = "System.Devices.Aep.IsConnected";
const CONTAINER: &str = "System.Devices.Aep.ContainerId";
const ADDRESS: &str = "System.Devices.Aep.DeviceAddress";
const LIFE: &str = "System.Devices.BatteryLife";
const APPEARANCE: &str = "System.Devices.Aep.Bluetooth.Le.Appearance";
const COD: &str = "System.Devices.Aep.Bluetooth.Cod.Major";
const COD_MINOR: &str = "System.Devices.Aep.Bluetooth.Cod.Minor";
const MANUFACTURER: &str = "System.Devices.Manufacturer";
const CATEGORIES: &str = "System.Devices.CategoryIds";
const CLASS_OF_DEVICE: DEVPROPKEY = DEVPROPKEY {
    fmtid: windows_sys::core::GUID::from_u128(0x2bd67d8b_8beb_48d5_87e0_6cda3428040a),
    pid: 10,
};
const BATTERY: DEVPROPKEY = DEVPROPKEY {
    fmtid: windows_sys::core::GUID::from_u128(0x104ea319_6ee2_4701_bd47_8ddbf425bbe5),
    pid: 2,
};
const BATTERY_LIFE: DEVPROPKEY = DEVPROPKEY {
    fmtid: windows_sys::core::GUID::from_u128(0x49cd1f76_5626_4b17_a4e8_18b4aa1a2213),
    pid: 10,
};

struct Apartment(bool, PhantomData<Rc<()>>);
impl Apartment {
    fn new(gui: bool) -> Self {
        let result = unsafe {
            RoInitialize(if gui {
                RO_INIT_SINGLETHREADED
            } else {
                RO_INIT_MULTITHREADED
            })
        };
        // A thread already initialized in the other mode may use its existing apartment.
        Self(result.is_ok(), PhantomData)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe { RoUninitialize() }
        }
    }
}

// Bound each WinRT read and cancel on timeout. No spin or radio retry loop.
fn wait_until<T: RuntimeType + 'static>(op: IAsyncOperation<T>, until: Instant) -> Option<T> {
    let (tx, rx) = mpsc::sync_channel(1);
    op.SetCompleted(&AsyncOperationCompletedHandler::<T>::new(move |_, s| {
        let _ = tx.try_send(s);
        Ok(())
    }))
    .ok()?;
    if rx
        .recv_timeout(until.saturating_duration_since(Instant::now()))
        .ok()
        != Some(AsyncStatus::Completed)
    {
        let _ = op.Cancel();
        return None;
    }
    op.GetResults().ok()
}
fn props(keys: &[&str]) -> Option<IIterable<HSTRING>> {
    keys.iter()
        .map(|s| HSTRING::from(*s))
        .collect::<Vec<_>>()
        .try_into()
        .ok()
}
fn prop(di: &DeviceInformation, key: &str) -> Option<IPropertyValue> {
    di.Properties().ok()?.Lookup(&key.into()).ok()?.cast().ok()
}
fn device_life(di: &DeviceInformation) -> Option<u8> {
    let p = prop(di, LIFE)?;
    if p.Type().ok()? != PropertyType::UInt8 {
        return None;
    }
    percent(p.GetUInt8().ok()?)
}
fn percent(v: u8) -> Option<u8> {
    (v <= 100).then_some(v)
}
fn container_info(guid: &GUID, until: Instant) -> Option<DeviceInformation> {
    let id = HSTRING::from(format!("{{{:?}}}", guid));
    let p = props(&[LIFE, MANUFACTURER, CATEGORIES])?;
    timed(until, || {
        DeviceInformation::CreateFromIdAsyncWithKindAndAdditionalProperties(
            &id,
            &p,
            DeviceInformationKind::DeviceContainer,
        )
    })
}
#[derive(Default)]
struct Levels {
    first: Option<u8>,
    conflict: bool,
}
impl Levels {
    fn add(&mut self, v: u8) {
        if let Some(v) = percent(v) {
            self.conflict |= self.first.is_some_and(|p| p != v);
            self.first.get_or_insert(v);
        }
    }
    fn value(&self) -> Option<u8> {
        self.first.filter(|_| !self.conflict)
    }
}
#[derive(Default)]
struct Group {
    logitech: bool,
    mouse: bool,
    headset: bool,
    usb: bool,
    receiver: bool,
    name: String,
    name_score: u8,
    levels: Levels,
    bt_address: Option<u64>,
    cod: u32,
    keyb: bool,
    gamepad: bool,
    pen: bool,
    audio: bool,
    virtual_device: bool,
    usb_root_name: String,
    radio: Option<usize>,
    flip3: bool,
}
fn radio_role(id: &str) -> Option<usize> {
    let hardware = id.strip_prefix("USB\\")?.split('\\').next()?;
    if hardware.contains("&MI_") || hardware.contains("&LAMPARRAY") {
        return None;
    }
    match hardware {
        "VID_046D&PID_0ABA" => Some(1),
        "VID_046D&PID_C547" | "VID_046D&PID_C094" => Some(0),
        _ => None,
    }
}
fn has_vendor(id: &str) -> bool {
    [
        "VID_046D",
        "VID&0002046D",
        "VID&02046D",
        "VID&000101DA",
        "VID&0101DA",
    ]
    .iter()
    .any(|marker| id.contains(marker))
}
fn branded(name: &str) -> bool {
    let s = name.to_lowercase();
    s.contains("logitech")
        || s.starts_with("logi ")
        || s.starts_with("mx master")
        || s.starts_with("mx anywhere")
        || s.starts_with("mx vertical")
        || s.starts_with("mx ergo")
        || s.starts_with("logi zone")
        || s.starts_with("logi bolt")
}
fn named_role(name: &str) -> Option<usize> {
    let n = name.to_lowercase();
    if [
        "headset",
        "headphone",
        "casque",
        "écouteur",
        "earbud",
        "zone wireless",
        "zone vibe",
    ]
    .iter()
    .any(|x| n.contains(x))
    {
        Some(1)
    } else if [
        "mouse",
        "souris",
        "trackball",
        "mx master",
        "mx anywhere",
        "mx vertical",
        "mx ergo",
    ]
    .iter()
    .any(|x| n.contains(x))
    {
        Some(0)
    } else {
        None
    }
}
fn string_prop(raw: &[u8]) -> String {
    let utf: Vec<_> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .collect();
    String::from_utf16_lossy(&utf)
        .trim_end_matches('\0')
        .replace('\0', " ")
}
fn read_prop(set: HDEVINFO, dev: &SP_DEVINFO_DATA, key: &DEVPROPKEY) -> Option<(u32, Vec<u8>)> {
    let mut buf = [0u8; 2048];
    let mut size = 0;
    let mut ty = 0;
    if unsafe {
        SetupDiGetDevicePropertyW(
            set,
            dev,
            key,
            &mut ty,
            buf.as_mut_ptr(),
            buf.len() as u32,
            &mut size,
            0,
        )
    } == 0
    {
        return None;
    }
    Some((ty, buf.get(..size as usize)?.to_vec()))
}
fn guid_from_bytes(bytes: &[u8]) -> Option<GUID> {
    if bytes.len() != 16 {
        return None;
    }
    Some(GUID::from_values(
        u32::from_le_bytes(bytes[..4].try_into().ok()?),
        u16::from_le_bytes(bytes[4..6].try_into().ok()?),
        u16::from_le_bytes(bytes[6..8].try_into().ok()?),
        bytes[8..].try_into().ok()?,
    ))
}
fn pnp() -> (BTreeMap<u128, Group>, bool) {
    let mut groups = BTreeMap::<u128, Group>::new();
    let mut complete = true;
    let set = unsafe {
        SetupDiGetClassDevsW(
            ptr::null(),
            ptr::null(),
            ptr::null_mut(),
            DIGCF_ALLCLASSES | DIGCF_PRESENT,
        )
    };
    if set == -1 {
        return (groups, false);
    }
    for i in 0.. {
        let mut dev = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        if unsafe { SetupDiEnumDeviceInfo(set, i, &mut dev) } == 0 {
            complete &= unsafe { GetLastError() } == ERROR_NO_MORE_ITEMS;
            break;
        }
        let mut id = [0u16; 512];
        let mut n = 0;
        if unsafe {
            SetupDiGetDeviceInstanceIdW(set, &dev, id.as_mut_ptr(), id.len() as u32, &mut n)
        } == 0
        {
            complete = false;
            continue;
        }
        let id = String::from_utf16_lossy(&id[..(n as usize).saturating_sub(1)]).to_uppercase();
        if !(id.starts_with("BTH")
            || id.starts_with("HID\\")
            || id.starts_with("SWD\\MMDEVAPI\\")
            || id.starts_with("USB\\VID_"))
            || id.contains("&LAMPARRAY")
        {
            continue;
        }
        let raw = |key: &DEVPROPKEY| read_prop(set, &dev, key);
        let Some(guid) = raw(&DEVPKEY_Device_ContainerId).and_then(|(ty, b)| {
            (ty == DEVPROP_TYPE_GUID)
                .then(|| guid_from_bytes(&b))
                .flatten()
        }) else {
            complete &= radio_role(&id).is_none();
            continue;
        };
        if guid.to_u128() == 0 || guid.to_u128() == 0x00000000_0000_0000_ffff_ffffffffffff {
            complete &= radio_role(&id).is_none();
            continue;
        }
        let g = groups.entry(guid.to_u128()).or_default();
        if let Some(address) = id
            .strip_prefix("BTHENUM\\DEV_")
            .or_else(|| id.strip_prefix("BTHLE\\DEV_"))
            .and_then(|s| s.split('\\').next())
            .and_then(parse_address)
        {
            g.bt_address = Some(address);
        }
        let string = |key: &DEVPROPKEY| {
            raw(key)
                .filter(|(t, _)| *t == DEVPROP_TYPE_STRING || *t == DEVPROP_TYPE_STRING_LIST)
                .map(|(_, b)| string_prop(&b))
                .unwrap_or_default()
        };
        let friendly = string(&DEVPKEY_Device_FriendlyName);
        let bus = string(&DEVPKEY_Device_BusReportedDeviceDesc);
        let class = string(&DEVPKEY_Device_Class);
        let hw = string(&DEVPKEY_Device_HardwareIds).to_uppercase();
        g.flip3 |= crate::jbl::flip3_hardware_id(&id) || crate::jbl::flip3_hardware_id(&hw);
        g.logitech |= has_vendor(&id)
            || has_vendor(&hw)
            || branded(&friendly)
            || branded(&bus)
            || branded(&string(&DEVPKEY_Device_Manufacturer));
        let root_usb = id.starts_with("USB\\VID_")
            && !id.split('\\').nth(1).unwrap_or_default().contains("&MI_");
        g.usb |= root_usb;
        if root_usb && !bus.is_empty() {
            g.usb_root_name = bus.clone()
        }
        g.radio = g.radio.or_else(|| radio_role(&id));
        g.virtual_device |= [&bus, &friendly].iter().any(|s| is_virtual(s));
        g.keyb |= class.eq_ignore_ascii_case("Keyboard");
        g.gamepad |= hw.contains("UP:0001_U:0005") || hw.contains("UP:0001_U:0004");
        g.pen |= hw.contains("UP:000D_U:0002")
            || hw.contains("UP:000D_U:0020")
            || hw.contains("UP:000D_U:0021");
        g.audio |=
            class.eq_ignore_ascii_case("MEDIA") || class.eq_ignore_ascii_case("AudioEndpoint");
        if id.starts_with("BTHENUM\\DEV_") {
            if let Some((DEVPROP_TYPE_UINT32, bytes)) = raw(&CLASS_OF_DEVICE) {
                if let Ok(b) = bytes.try_into() {
                    g.cod = u32::from_le_bytes(b)
                }
            }
        }
        g.mouse |= class.eq_ignore_ascii_case("Mouse");
        g.headset |= named_role(&friendly) == Some(1) || named_role(&bus) == Some(1);
        g.receiver |= id.contains("VID_046D&PID_0ABA")
            || id.contains("VID_046D&PID_C547")
            || [&bus, &friendly].iter().any(|s| {
                let n = s.to_lowercase();
                n.contains("receiver") || n.contains("récepteur")
            });
        for (s, base) in [(&friendly, 2), (&bus, 1)] {
            let score = base
                + u8::from(branded(s)) * 3
                + u8::from(named_role(s).is_some()) * 3
                + u8::from(class.eq_ignore_ascii_case("MEDIA")) * 2;
            if !s.is_empty() && score > g.name_score {
                g.name = s.to_string();
                g.name_score = score
            }
        }
        for key in [&BATTERY, &BATTERY_LIFE] {
            if let Some((DEVPROP_TYPE_BYTE, v)) = raw(key) {
                if let [v] = v.as_slice() {
                    g.levels.add(*v)
                }
            }
        }
    }
    unsafe { SetupDiDestroyDeviceInfoList(set) };
    (groups, complete)
}

pub(crate) fn timed<T: RuntimeType + 'static>(
    until: Instant,
    op: impl FnOnce() -> windows::core::Result<IAsyncOperation<T>>,
) -> Option<T> {
    if Instant::now() >= until {
        return None;
    }
    wait_until(op().ok()?, until)
}
fn gatt(id: &HSTRING, until: Instant) -> Option<u8> {
    let dev = timed(until, || BluetoothLEDevice::FromIdAsync(id))?;
    if dev.ConnectionStatus().ok()? != BluetoothConnectionStatus::Connected {
        return None;
    }
    // Use cached topology; the battery value itself is always requested uncached.
    let sr = timed(until, || {
        dev.GetGattServicesForUuidAsync(GattServiceUuids::Battery()?)
    })?;
    if sr.Status().ok()? != GattCommunicationStatus::Success {
        return None;
    }
    let services = sr.Services().ok()?;
    // Multiple services can represent different batteries. Do not select one arbitrarily.
    if services.Size().ok()? != 1 {
        return None;
    }
    let svc = services.GetAt(0).ok()?;
    let cr = timed(until, || {
        svc.GetCharacteristicsForUuidAsync(GattCharacteristicUuids::BatteryLevel()?)
    })?;
    if cr.Status().ok()? != GattCommunicationStatus::Success {
        return None;
    }
    let chars = cr.Characteristics().ok()?;
    if chars.Size().ok()? != 1 {
        return None;
    }
    let c = chars.GetAt(0).ok()?;
    let r = timed(until, || {
        c.ReadValueWithCacheModeAsync(BluetoothCacheMode::Uncached)
    })?;
    if r.Status().ok()? != GattCommunicationStatus::Success {
        return None;
    }
    let buf = r.Value().ok()?;
    if buf.Length().ok()? != 1 {
        return None;
    }
    percent(DataReader::FromBuffer(&buf).ok()?.ReadByte().ok()?)
}

fn parse_address(raw: &str) -> Option<u64> {
    let s = raw.replace([':', '-'], "");
    if s.len() != 12 {
        return None;
    }
    u64::from_str_radix(&s, 16).ok().filter(|v| *v != 0)
}
fn is_virtual(name: &str) -> bool {
    let n = name.to_lowercase();
    n.contains("virtual") || n.contains("virtuel") || n.contains("loopback")
}
fn kind_for(
    name: &str,
    categories: &str,
    g: Option<&Group>,
    appearance: u16,
    major: u16,
    minor: u16,
    has_level: bool,
) -> Option<Kind> {
    let n = name.to_lowercase();
    let cat = categories.to_ascii_lowercase();
    if name.trim().is_empty()
        || is_virtual(name)
        || g.is_some_and(|g| g.virtual_device)
        || matches!(major, 1 | 2)
        || matches!(appearance >> 6, 1 | 2)
        || cat
            .split_whitespace()
            .any(|c| c.starts_with("computer") || c.starts_with("phone"))
        || ["smartphone", "iphone", "téléphone", "windows phone"]
            .iter()
            .any(|x| n.contains(x))
    {
        return None;
    }
    // Standardized device type, not a local audio endpoint's generic display name.
    let a = match appearance {
        0x03c1 => Some(Kind::Keyboard),
        0x03c2 => Some(Kind::Mouse),
        0x03c3 | 0x03c4 => Some(Kind::Gamepad),
        0x03c7 => Some(Kind::Pen),
        0x0941..=0x0943 => Some(Kind::Headset),
        0x0841..=0x0843 => Some(Kind::Speaker),
        _ => None,
    };
    if let Some(k) = a {
        return Some(k);
    }
    if major == 4 {
        match minor {
            1 | 2 | 6 => return Some(Kind::Headset),
            5 | 7 | 8 | 10 => return Some(Kind::Speaker),
            _ => (),
        }
    } else if major == 5 {
        match minor & 0x0f {
            1 | 2 => return Some(Kind::Gamepad),
            7 => return Some(Kind::Pen),
            _ => (),
        }
        if minor & 0x20 != 0 {
            return Some(Kind::Mouse);
        }
        if minor & 0x10 != 0 {
            return Some(Kind::Keyboard);
        }
    }
    let contains = |list: &[&str]| list.iter().any(|word| n.contains(word));
    if cat.contains("input.gaming")
        || g.is_some_and(|g| g.gamepad)
        || contains(&[
            "gamepad",
            "game controller",
            "wireless controller",
            "xbox controller",
            "dualsense",
            "dualshock",
            "manette",
            "joystick",
        ])
    {
        Some(Kind::Gamepad)
    } else if cat.contains("input.pen")
        || g.is_some_and(|g| g.pen)
        || contains(&["stylus", "stylet", "surface pen", "digital pen"])
    {
        Some(Kind::Pen)
    } else if cat.contains("audio.speaker")
        || contains(&["speaker", "enceinte", "haut-parleur", "soundbar"])
    {
        Some(Kind::Speaker)
    } else if cat.contains("audio.head")
        || named_role(name) == Some(1)
        || g.is_some_and(|g| g.headset)
    {
        Some(Kind::Headset)
    } else if cat.contains("input.mouse")
        || named_role(name) == Some(0)
        || g.is_some_and(|g| g.mouse)
    {
        Some(Kind::Mouse)
    } else if cat.contains("input.keyboard")
        || contains(&["keyboard", "clavier"])
        || g.is_some_and(|g| g.keyb)
    {
        Some(Kind::Keyboard)
    } else if major == 4
        || major == 5
        || matches!(appearance >> 6, 0x0f | 0x21 | 0x25)
        || has_level
        || cat
            .split_whitespace()
            .any(|s| s.starts_with("audio") || s.starts_with("input"))
        || g.is_some_and(|g| g.audio)
    {
        Some(Kind::Other)
    } else {
        None
    }
}
fn role(kind: Kind) -> Option<usize> {
    match kind {
        Kind::Mouse => Some(0),
        Kind::Headset => Some(1),
        _ => None,
    }
}
struct Containers {
    items: BTreeMap<u128, Option<DeviceInformation>>,
    until: Instant,
    complete: bool,
}
fn load_container(cache: &mut Containers, id: u128) -> Option<&DeviceInformation> {
    cache
        .items
        .entry(id)
        .or_insert_with(|| {
            let c = container_info(&GUID::from_u128(id), cache.until);
            if c.is_none() && Instant::now() >= cache.until {
                cache.complete = false
            }
            c
        })
        .as_ref()
}
fn categories(c: Option<&DeviceInformation>) -> String {
    let mut a = windows::core::Array::<HSTRING>::new();
    if c.and_then(|d| prop(d, CATEGORIES))
        .and_then(|p| p.GetStringArray(&mut a).ok())
        .is_some()
    {
        return a
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>()
            .join(" ");
    }
    String::new()
}
// Stable fallback for paired endpoints that lack a physical container. Deliberately
// do not hash the display name: two identical models must stay independent.
fn fallback_id(address: Option<u64>, endpoint: &str) -> u128 {
    if let Some(a) = address {
        return 0x618bc031_d817_8662_8d23_000000000000 | u128::from(a);
    }
    let mut hash = 0xcbf29ce484222325u64;
    for b in endpoint.bytes() {
        hash ^= u64::from(b.to_ascii_lowercase());
        hash = hash.wrapping_mul(0x100000001b3)
    }
    0x618bc031_d817_82f0_0000_000000000000 | u128::from(hash)
}
#[derive(Clone)]
struct Candidate {
    id: u128,
    address: Option<u64>,
    identity_quality: u8,
    kind: Kind,
    sample: Sample,
    default_role: Option<usize>,
    radio: Option<usize>,
    rank: u8,
    gatt: Option<HSTRING>,
    jbl: Option<HSTRING>,
}
fn direct_endpoint(
    le: bool,
    connected: Option<bool>,
    native: Option<u8>,
    name: &str,
    identified: bool,
    kind: Kind,
) -> bool {
    !le && connected == Some(true)
        && native.is_none()
        && name.eq_ignore_ascii_case("JBL Flip 3")
        && identified
        && kind == Kind::Speaker
}
fn inspect_bt(
    di: &DeviceInformation,
    le: bool,
    groups: &BTreeMap<u128, Group>,
    cache: &mut Containers,
) -> Option<Candidate> {
    let name = di.Name().ok()?.to_string();
    let endpoint = di.Id().ok()?;
    let guid = prop(di, CONTAINER)
        .and_then(|p| p.GetGuid().ok())
        .map(|g| g.to_u128())
        .filter(|g| *g != 0 && *g != 0x00000000_0000_0000_ffff_ffffffffffff);
    let addr = prop(di, ADDRESS)
        .and_then(|p| p.GetString().ok())
        .and_then(|s| parse_address(&s.to_string()));
    let physical = guid
        .and_then(|id| groups.get_key_value(&id))
        .or_else(|| addr.and_then(|a| groups.iter().find(|(_, g)| g.bt_address == Some(a))));
    let g = physical.map(|(_, g)| g);
    let canonical = physical.map(|(i, _)| *i).or(guid);
    let address = addr.or_else(|| g.and_then(|g| g.bt_address));
    let physical_id = canonical.unwrap_or_else(|| fallback_id(address, &endpoint.to_string()));
    let c = canonical.and_then(|id| load_container(cache, id));
    let maker = c
        .and_then(|d| prop(d, MANUFACTURER))
        .and_then(|p| p.GetString().ok());
    let is_logi = branded(&name)
        || g.is_some_and(|g| g.logitech)
        || maker.is_some_and(|s| branded(&s.to_string()));
    let integer = |key: &str| {
        prop(di, key)
            .and_then(|p| p.GetUInt16().ok())
            .unwrap_or_default()
    };
    let cod = g.map_or(0, |g| g.cod);
    let mut major = integer(COD);
    let mut minor = integer(COD_MINOR);
    if major == 0 && cod != 0 {
        major = ((cod >> 8) & 31) as u16;
        minor = ((cod >> 2) & 63) as u16;
    }
    let native = device_life(di)
        .or_else(|| c.and_then(device_life))
        .or_else(|| g.and_then(|g| g.levels.value()));
    let kind = kind_for(
        &name,
        &categories(c),
        g,
        integer(APPEARANCE),
        major,
        minor,
        native.is_some(),
    )?;
    let connected = prop(di, CONNECTED).and_then(|p| p.GetBoolean().ok());
    let rank = match connected {
        Some(true) if native.is_some() => 7,
        Some(true) => 4,
        None => 3,
        Some(false) => 2,
    };
    let state = match connected {
        Some(false) => State::Offline,
        Some(true) => native.map(State::Percent).unwrap_or(State::Unavailable),
        None => State::Unavailable,
    };
    let direct = direct_endpoint(
        le,
        connected,
        native,
        &name,
        g.is_some_and(|group| group.flip3),
        kind,
    );
    Some(Candidate {
        id: physical_id,
        address,
        identity_quality: if physical.is_some() {
            3
        } else if guid.is_some() {
            2
        } else {
            1
        },
        kind,
        sample: Sample {
            name,
            link: format!(
                "{} · Windows{}",
                if le { "Bluetooth LE" } else { "Bluetooth" },
                match connected {
                    Some(true) => " · connecté",
                    None => " · connexion à vérifier",
                    Some(false) => "",
                }
            ),
            state,
        },
        default_role: is_logi.then(|| role(kind)).flatten(),
        radio: None,
        rank,
        gatt: (le && rank == 4).then(|| endpoint.clone()),
        jbl: direct.then_some(endpoint),
    })
}
fn selector(le: bool) -> Option<HSTRING> {
    if le {
        BluetoothLEDevice::GetDeviceSelectorFromPairingState(true).ok()
    } else {
        BluetoothDevice::GetDeviceSelectorFromPairingState(true).ok()
    }
}
fn paired(le: bool) -> Option<Vec<DeviceInformation>> {
    let p = props(&[
        CONNECTED, CONTAINER, ADDRESS, LIFE, APPEARANCE, COD, COD_MINOR,
    ])?;
    let sel = selector(le)?;
    let ds = timed(Instant::now() + Duration::from_secs(2), || {
        DeviceInformation::FindAllAsyncWithKindAqsFilterAndAdditionalProperties(
            &sel,
            &p,
            DeviceInformationKind::AssociationEndpoint,
        )
    })?;
    (0..ds.Size().ok()?).map(|i| ds.GetAt(i).ok()).collect()
}
fn usb(id: u128, g: &Group, cache: &mut Containers, pinned: &[u128]) -> Option<Candidate> {
    if !g.usb || g.virtual_device {
        return None;
    }
    let c = load_container(cache, id);
    let level = if g.receiver {
        None
    } else {
        c.and_then(device_life).or_else(|| g.levels.value())
    };
    let name = if !g.usb_root_name.is_empty() {
        g.usb_root_name.clone()
    } else {
        g.name.clone()
    };
    let kind = kind_for(
        &name,
        &categories(c),
        Some(g),
        0,
        0,
        0,
        level.is_some() || pinned.contains(&id),
    )?;
    let default_role = g.logitech.then(|| role(kind)).flatten();
    // A plugged-in dongle cannot assert the remote peripheral is online. Leave
    // supported Logitech receivers to HID++; never publish their receiver-wide level.
    if default_role.is_none() && (g.receiver || (level.is_none() && !pinned.contains(&id))) {
        return None;
    }
    Some(Candidate {
        id,
        address: None,
        identity_quality: 3,
        kind,
        sample: Sample {
            name,
            link: "USB · Windows".into(),
            state: level.map(State::Percent).unwrap_or(State::Unavailable),
        },
        default_role,
        radio: g.radio,
        rank: if level.is_some() { 6 } else { 1 },
        gatt: None,
        jbl: None,
    })
}
fn dedup(mut all: Vec<Candidate>, pinned: &[u128]) -> BTreeMap<u128, Candidate> {
    // A dual-mode accessory can have two association endpoints. A shared physical
    // container or the same Bluetooth address can prove those endpoints belong together.
    let mut aliases = BTreeMap::<u64, (bool, u8, u128)>::new();
    for c in &all {
        if let Some(a) = c.address {
            let priority = (pinned.contains(&c.id), c.identity_quality, c.id);
            let e = aliases.entry(a).or_insert(priority);
            *e = (*e).max(priority);
            let fallback = fallback_id(Some(a), "");
            if pinned.contains(&fallback) {
                *e = (*e).max((true, 1, fallback));
            }
        }
    }
    let mut result = BTreeMap::<u128, Candidate>::new();
    for mut c in all.drain(..) {
        if let Some(k) = c.address.and_then(|a| aliases.get(&a)) {
            c.id = k.2
        }
        if let Some(previous) = result.get_mut(&c.id) {
            if c.rank > previous.rank {
                std::mem::swap(previous, &mut c)
            }
            if previous.gatt.is_none() {
                previous.gatt = c.gatt
            }
            if previous.jbl.is_none() {
                previous.jbl = c.jbl;
            }
            previous.default_role = previous.default_role.or(c.default_role);
            previous.radio = previous.radio.or(c.radio);
            if previous.kind == Kind::Other && c.kind != Kind::Other {
                previous.kind = c.kind
            }
        } else {
            result.insert(c.id, c);
        }
    }
    result
}
fn jbl_targets(all: &BTreeMap<u128, Candidate>, pinned: &[u128], after: Option<u128>) -> Vec<u128> {
    let ids = all
        .values()
        .filter(|c| {
            pinned.contains(&c.id)
                && c.rank == 4
                && c.jbl.is_some()
                && matches!(c.sample.state, State::Unavailable)
        })
        .map(|c| c.id)
        .collect();
    rotate_after(ids, after)
}
fn resolve_jbl(
    all: &mut BTreeMap<u128, Candidate>,
    pinned: &[u128],
    last: &mut Option<u128>,
    mut query: impl FnMut(&HSTRING, Instant) -> Option<crate::jbl::Reading>,
) {
    // Shared for the entire scan, including service lookup, connection and I/O.
    // One exchange per selected physical device, at most two devices per scan.
    let deadline = Instant::now() + Duration::from_secs(3);
    for id in jbl_targets(all, pinned, *last).into_iter().take(2) {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        *last = Some(id);
        let c = all.get_mut(&id).unwrap();
        if let Some(v) = c
            .jbl
            .as_ref()
            .and_then(|endpoint| query(endpoint, deadline.min(now + Duration::from_secs(2))))
        {
            c.sample.state = State::JblFlip3 {
                percent: v.percent,
                charging: v.charging,
            };
            c.sample.link = "Bluetooth · JBL direct".into();
            c.rank = 7;
        }
    }
}
fn rotate_after(mut ids: Vec<u128>, last: Option<u128>) -> Vec<u128> {
    // ids inherit BTreeMap order. If a previously slow device disappears, resume
    // at its successor; a new hot-plug must not reset the round-robin cursor.
    if let Some(last) = last {
        let pos = ids.partition_point(|id| *id <= last);
        ids.rotate_left(pos);
    }
    ids
}
fn read_selected(
    all: &mut BTreeMap<u128, Candidate>,
    best: &[Option<u128>; 2],
    pinned: &[u128],
    mut query: impl FnMut(&HSTRING, Instant) -> Option<u8>,
) {
    const TOTAL: Duration = Duration::from_secs(4);
    const SLICE: Duration = Duration::from_secs(2);
    static LAST: Mutex<[Option<u128>; 2]> = Mutex::new([None, None]);
    let mut lanes = [Vec::new(), Vec::new()];
    for c in all.values() {
        if c.rank == 4 && c.gatt.is_some() {
            if best.contains(&Some(c.id)) {
                lanes[0].push(c.id)
            } else if pinned.contains(&c.id) {
                lanes[1].push(c.id)
            }
        }
    }
    let start = Instant::now();
    let end = start + TOTAL;
    let has_extras = !lanes[1].is_empty();
    for (lane, ids) in lanes.into_iter().enumerate() {
        let last = LAST.lock().unwrap_or_else(|e| e.into_inner())[lane];
        let deadline = if lane == 0 && has_extras {
            start + SLICE
        } else {
            end
        };
        for id in rotate_after(ids, last) {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            LAST.lock().unwrap_or_else(|e| e.into_inner())[lane] = Some(id);
            let c = all.get_mut(&id).unwrap();
            if let Some(v) = c
                .gatt
                .as_ref()
                .and_then(|endpoint| query(endpoint, deadline.min(now + SLICE)))
                .and_then(percent)
            {
                c.sample.state = State::Percent(v);
                c.sample.link = "Bluetooth LE · service de batterie".into();
                c.rank = 7;
            }
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PrimaryIds {
    pub windows: [Option<u128>; 2],
    pub radio: [Option<u128>; 2],
}
fn radio_ids(groups: &BTreeMap<u128, Group>, pnp_complete: bool) -> [Option<u128>; 2] {
    std::array::from_fn(|r| {
        if !pnp_complete {
            return None;
        }
        let mut ids = groups
            .iter()
            .filter(|(_, g)| g.usb && g.radio == Some(r))
            .map(|(id, _)| *id);
        let id = ids.next()?;
        ids.next().is_none().then_some(id)
    })
}
fn gather(
    all: Vec<Candidate>,
    pinned: &[u128],
    complete: bool,
    radio: [Option<u128>; 2],
    query: impl FnMut(&HSTRING, Instant) -> Option<u8>,
) -> ([Option<Sample>; 2], Inventory, PrimaryIds) {
    let mut all = dedup(all, pinned);
    let best: [Option<u128>; 2] = std::array::from_fn(|r| {
        all.values()
            .filter(|c| c.default_role == Some(r) && !pinned.contains(&c.id))
            .max_by_key(|c| (c.rank, std::cmp::Reverse(c.id)))
            .map(|c| c.id)
    });
    read_selected(&mut all, &best, pinned, query);
    // Windows and a standard BLE Battery Service always have priority. Concurrent
    // refreshes coalesce; there is no second writer to the speaker's serial port.
    static LAST_JBL: Mutex<Option<u128>> = Mutex::new(None);
    if let Ok(mut cursor) = LAST_JBL.try_lock() {
        resolve_jbl(&mut all, pinned, &mut cursor, crate::jbl::read);
    }
    let ids = PrimaryIds {
        windows: std::array::from_fn(|r| {
            best[r].filter(|id| all.get(id).is_some_and(|c| c.identity_quality > 0))
        }),
        radio,
    };
    let defaults = std::array::from_fn(|i| {
        best[i]
            .and_then(|id| all.get(&id))
            .map(|d| d.sample.clone())
            .or_else(|| all.values().any(|d|d.default_role==Some(i) && pinned.contains(&d.id)).then(|| Sample {
                name: ["Souris Logitech","Casque Logitech"][i].into(),
                link: "Appareil suivi par son icône épinglée · aucun autre appareil pour cette icône".into(),
                state: State::Unavailable,
            }))
    });
    let occupied: [Option<u128>; 2] = std::array::from_fn(|r| {
        // model::select uses a confirmed Logitech USB receiver before an unavailable
        // BT candidate. Keep that other paired Logitech selectable in the extra list.
        let candidate = best[r].and_then(|id| all.get(&id));
        if candidate.is_some_and(|c| c.rank < 6) {
            radio[r]
                .filter(|id| {
                    !pinned.contains(id)
                        && all
                            .get(id)
                            .is_some_and(|d| d.radio == Some(r) && d.default_role == Some(r))
                })
                .or(best[r])
        } else {
            best[r]
        }
    });
    let devices = all
        .into_values()
        .filter(|c| {
            !occupied.contains(&Some(c.id))
                && (pinned.contains(&c.id) || !(c.sample.link.starts_with("USB") && c.rank < 6))
        })
        .map(|c| Device {
            id: c.id,
            kind: c.kind,
            sample: c.sample,
        })
        .collect();
    (defaults, Inventory { devices, complete }, ids)
}
type NamesByRole = [Option<(u128, String)>; 2];
fn remember(names: &mut NamesByRole, found: Option<Vec<Candidate>>, le: bool) -> Vec<Candidate> {
    if let Some(v) = found {
        *names = std::array::from_fn(|r| {
            v.iter()
                .filter(|x| x.default_role == Some(r))
                .max_by_key(|x| x.rank)
                .map(|x| (x.id, x.sample.name.clone()))
        });
        return v;
    }
    names
        .iter()
        .enumerate()
        .filter_map(|(r, n)| {
            n.as_ref().map(|(id, name)| Candidate {
                id: *id,
                address: None,
                identity_quality: 0, // name retained after failed transport enumeration, no current identity
                kind: if r == 0 { Kind::Mouse } else { Kind::Headset },
                sample: Sample {
                    name: name.clone(),
                    link: if le {
                        "Bluetooth LE · lecture Windows impossible"
                    } else {
                        "Bluetooth · lecture Windows impossible"
                    }
                    .into(),
                    state: State::Unavailable,
                },
                default_role: Some(r),
                radio: None,
                rank: 3,
                gatt: None,
                jbl: None,
            })
        })
        .collect()
}
/// Passive inventory first. Active GATT traffic is reserved for selected slots with
/// a connected LE transport and no usable battery property from Windows.
pub fn scan_identified(pinned: &[u128]) -> ([Option<Sample>; 2], Inventory, PrimaryIds) {
    let _apartment = Apartment::new(false);
    let (groups, pnp_ok) = pnp();
    let endpoints = [(true, paired(true)), (false, paired(false))];
    let mut cache = Containers {
        items: BTreeMap::new(),
        until: Instant::now() + Duration::from_secs(3),
        complete: true,
    };
    let mut all: Vec<_> = groups
        .iter()
        .filter_map(|(id, g)| usb(*id, g, &mut cache, pinned))
        .collect();
    static KNOWN: Mutex<[NamesByRole; 2]> = Mutex::new([[None, None], [None, None]]);
    let mut failures = 0;
    for (transport, (le, endpoint)) in endpoints.into_iter().enumerate() {
        let found = endpoint.map(|list| {
            list.iter()
                .filter_map(|di| inspect_bt(di, le, &groups, &mut cache))
                .collect()
        });
        failures += u8::from(found.is_none());
        let mut guard = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
        all.extend(remember(&mut guard[transport], found, le));
    }
    let (mut out, inventory, ids) = gather(
        all,
        pinned,
        pnp_ok && failures == 0 && cache.complete,
        radio_ids(&groups, pnp_ok),
        gatt,
    );
    if failures == 2 || !pnp_ok {
        for (i, s) in out.iter_mut().enumerate() {
            if s.is_none() {
                *s = Some(Sample {
                    name: ["Souris Logitech", "Casque Logitech"][i].into(),
                    link: "Énumération Windows indisponible".into(),
                    state: State::Unavailable,
                })
            }
        }
    }
    (out, inventory, ids)
}

struct Watch {
    devices: Vec<DeviceWatcher>,
    _apartment: Apartment,
}
impl Drop for Watch {
    fn drop(&mut self) {
        for w in self.devices.drain(..) {
            let _ = w.Stop();
        }
    }
}
/// Keep the returned guard on the calling thread beside the message loop.
pub fn watch(wake: impl Fn() + Send + Sync + 'static) -> impl Drop {
    let mut guard = Watch {
        devices: vec![],
        _apartment: Apartment::new(true),
    };
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
    for le in [true, false] {
        let Some(sel) = selector(le) else { continue };
        let Some(p) = props(&[CONNECTED]) else {
            continue;
        };
        let Ok(w) = DeviceInformation::CreateWatcherWithKindAqsFilterAndAdditionalProperties(
            &sel,
            &p,
            DeviceInformationKind::AssociationEndpoint,
        ) else {
            continue;
        };
        let ready = Arc::new(AtomicBool::new(false));
        let r = ready.clone();
        let e = w.EnumerationCompleted(&TypedEventHandler::<DeviceWatcher, IInspectable>::new(
            move |_, _| {
                r.store(true, Ordering::Release);
                Ok(())
            },
        ));
        let a = wake.clone();
        let r = ready.clone();
        let added = w.Added(&TypedEventHandler::<DeviceWatcher, DeviceInformation>::new(
            move |_, _| {
                if r.load(Ordering::Acquire) {
                    a()
                }
                Ok(())
            },
        ));
        let rem = wake.clone();
        let removed = w.Removed(
            &TypedEventHandler::<DeviceWatcher, DeviceInformationUpdate>::new(move |_, _| {
                rem();
                Ok(())
            }),
        );
        let upd = wake.clone();
        let updated = w.Updated(
            &TypedEventHandler::<DeviceWatcher, DeviceInformationUpdate>::new(move |_, d| {
                if ready.load(Ordering::Acquire)
                    && d.as_ref()
                        .and_then(|d| d.Properties().ok())
                        .is_some_and(|p| p.HasKey(&CONNECTED.into()).unwrap_or(false))
                {
                    upd()
                }
                Ok(())
            }),
        );
        if e.is_ok() && added.is_ok() && removed.is_ok() && updated.is_ok() && w.Start().is_ok() {
            guard.devices.push(w)
        }
    }
    guard
}

#[cfg(test)]
mod tests {
    use super::*;
    fn candidate(id: u128, name: &str, kind: Kind, rank: u8, base: Option<usize>) -> Candidate {
        Candidate {
            id,
            address: None,
            identity_quality: 3,
            kind,
            sample: Sample {
                name: name.into(),
                link: "Bluetooth · Windows".into(),
                state: match rank {
                    2 => State::Offline,
                    7 => State::Percent(35),
                    _ => State::Unavailable,
                },
            },
            default_role: base,
            radio: None,
            rank,
            gatt: (rank == 4).then(|| HSTRING::from("LE")),
            jbl: None,
        }
    }
    #[test]
    fn enumeration_error_keeps_identity_but_never_a_stale_level() {
        let mut names = [None, None];
        remember(
            &mut names,
            Some(vec![candidate(3, "MX Master", Kind::Mouse, 7, Some(0))]),
            true,
        );
        let v = remember(&mut names, None, true);
        assert!(matches!(v[0].sample.state, State::Unavailable));
        assert_eq!(v[0].id, 3);
        remember(&mut names, Some(vec![]), true);
        assert_eq!(names, [None, None])
    }
    #[test]
    fn no_invented_percentage() {
        assert_eq!(
            (percent(0), percent(100), percent(101), percent(255)),
            (Some(0), Some(100), None, None)
        );
    }
    #[test]
    fn bluetooth_classes_before_vendor_or_friendly_name() {
        let k = |n, a, maj, min| kind_for(n, "", None, a, maj, min, false);
        assert_eq!(k("JBL Flip 3", 0, 4, 5), Some(Kind::Speaker));
        assert_eq!(k("Tests", 0, 4, 1), Some(Kind::Headset));
        assert_eq!(k("Tests", 0x03c1, 0, 0), Some(Kind::Keyboard));
        assert_eq!(k("Tests", 0x03c2, 0, 0), Some(Kind::Mouse));
        assert_eq!(k("Tests", 0x03c4, 0, 0), Some(Kind::Gamepad));
        assert_eq!(k("Tests", 0x03c7, 0, 0), Some(Kind::Pen));
        assert_eq!(k("PC", 0, 1, 1), None);
        assert_eq!(k("iPhone", 0, 0, 0), None);
        assert_eq!(k("Parsec Virtual Mouse", 0, 0, 0), None);
        assert_eq!(k("Autre", 0, 0, 0), None);
        assert_eq!(k("Autre", 0, 5, 0), Some(Kind::Other));
    }
    #[test]
    fn two_transports_share_one_slot_and_no_cached_or_unsolicited_ble_read() {
        let mut a = candidate(10, "Identique", Kind::Mouse, 4, None);
        a.address = Some(0x1234);
        let mut b = candidate(11, "Identique", Kind::Mouse, 2, None);
        b.address = a.address;
        let other = candidate(12, "Identique", Kind::Mouse, 4, None);
        let (base, inv, _) = gather(
            vec![a.clone(), b.clone(), other.clone()],
            &[],
            true,
            [None, None],
            |_, _| panic!(),
        );
        assert!(base[0].is_none());
        assert_eq!(inv.devices.len(), 2);
        let mut reads = 0;
        let (_, inv, _) = gather(vec![a, b, other], &[10], true, [None, None], |_, _| {
            reads += 1;
            Some(0)
        });
        assert_eq!(reads, 1);
        assert_eq!(
            inv.devices
                .iter()
                .find(|x| x.id == 10)
                .unwrap()
                .sample
                .state,
            State::Percent(0)
        );
        assert_eq!(
            inv.devices
                .iter()
                .find(|x| x.id == 12)
                .unwrap()
                .sample
                .state,
            State::Unavailable
        );
    }
    #[test]
    fn native_sample_wins_over_ble_and_only_default_identity_is_omitted() {
        let top = candidate(5, "MX Master", Kind::Mouse, 7, Some(0));
        let other = candidate(6, "MX Anywhere", Kind::Mouse, 2, Some(0));
        let mut a = candidate(8, "Casque", Kind::Headset, 7, None);
        a.address = Some(0xabcd);
        let mut b = candidate(9, "Casque", Kind::Headset, 4, None);
        b.address = a.address;
        let (base, inv, _) = gather(
            vec![top, other, a, b],
            &[8],
            true,
            [None, None],
            |_, _| panic!(),
        );
        assert_eq!(base[0].as_ref().unwrap().name, "MX Master");
        assert_eq!(inv.devices.len(), 2);
        assert!(inv
            .devices
            .iter()
            .any(|d| d.id == 6 && d.sample.state == State::Offline));
        assert!(inv
            .devices
            .iter()
            .any(|d| d.id == 8 && d.sample.state == State::Percent(35)));
    }
    #[test]
    fn an_existing_pin_keeps_its_live_state_when_the_historical_mouse_leaves() {
        let newer = candidate(6, "MX Anywhere", Kind::Mouse, 4, Some(0));
        let original = candidate(5, "MX Master", Kind::Mouse, 2, Some(0));
        let (base, inv, _) = gather(
            vec![newer.clone(), original],
            &[6],
            true,
            [None, None],
            |_, _| Some(81),
        );
        assert_eq!(base[0].as_ref().unwrap().name, "MX Master");
        assert_eq!(inv.devices[0].sample.state, State::Percent(81));
        let (base, inv, _) = gather(vec![newer], &[6], true, [None, None], |_, _| Some(80));
        assert_eq!(base[0].as_ref().unwrap().state, State::Unavailable);
        assert_eq!(inv.devices.len(), 1);
        assert_eq!(inv.devices[0].id, 6);
        assert_eq!(inv.devices[0].sample.state, State::Percent(80));
    }
    #[test]
    fn child_levels_must_agree_and_an_explicit_parent_value_takes_precedence() {
        let mut children = Levels::default();
        assert_eq!(children.value(), None);
        children.add(0);
        children.add(255);
        children.add(0);
        assert_eq!(children.value(), Some(0));
        children.add(85);
        children.add(0);
        assert_eq!(children.value(), None);
        let parent = Some(55u8);
        assert_eq!(parent.or_else(|| children.value()), Some(55));
    }
    #[test]
    fn jbl_gate_requires_known_hardware_classic_connection_and_no_windows_level() {
        let exact = "JBL Flip 3";
        let sp = Kind::Speaker;
        assert!(direct_endpoint(false, Some(true), None, exact, true, sp));
        for (le, con, batt, name, known, kind) in [
            (true, Some(true), None, exact, true, sp),
            (false, None, None, exact, true, sp),
            (false, Some(false), None, exact, true, sp),
            (false, Some(true), Some(0), exact, true, sp),
            (false, Some(true), None, "JBL Flip 4", true, sp),
            (false, Some(true), None, exact, false, sp),
            (false, Some(true), None, exact, true, Kind::Headset),
        ] {
            assert!(!direct_endpoint(le, con, batt, name, known, kind))
        }
    }
    #[test]
    fn jbl_queries_only_pins_after_standard_sources_and_rotates_with_a_limit() {
        let mut all = BTreeMap::new();
        for id in 1..=7 {
            let mut c = candidate(id, "JBL Flip 3", Kind::Speaker, 4, None);
            c.jbl = Some(HSTRING::from(id.to_string()));
            all.insert(id, c);
        }
        all.get_mut(&1).unwrap().sample.state = State::Percent(25);
        all.get_mut(&1).unwrap().rank = 7; // Windows
        all.get_mut(&2).unwrap().sample.state = State::Percent(0);
        all.get_mut(&2).unwrap().rank = 7; // BLE
        all.get_mut(&3).unwrap().rank = 2;
        all.get_mut(&3).unwrap().sample.state = State::Offline;
        let pins = [1, 2, 3, 4, 5, 6]; // 7 unpinned
        let mut cb = Vec::new();
        let mut last = None;
        resolve_jbl(&mut all, &pins, &mut last, |endpoint, _| {
            cb.push(endpoint.to_string());
            None
        });
        assert_eq!(cb, ["4", "5"]);
        assert_eq!(all[&4].sample.state, State::Unavailable);
        cb.clear();
        resolve_jbl(&mut all, &pins, &mut last, |endpoint, _| {
            cb.push(endpoint.to_string());
            Some(crate::jbl::Reading {
                percent: 60,
                charging: false,
            })
        });
        assert_eq!(cb, ["6", "4"]);
        assert_eq!(
            all[&6].sample.state,
            State::JblFlip3 {
                percent: 60,
                charging: false
            }
        );
        assert_eq!(all[&1].sample.state, State::Percent(25));
        assert_eq!(all[&2].sample.state, State::Percent(0));
        assert_eq!(all[&3].sample.state, State::Offline);
    }
    #[test]
    fn read_schedule_rotates_after_timeouts_and_removals() {
        assert_eq!(rotate_after(vec![2, 6, 9, 13], Some(6)), vec![9, 13, 2, 6]);
        assert_eq!(rotate_after(vec![2, 9, 13], Some(6)), vec![9, 13, 2]);
        assert_eq!(rotate_after(vec![2, 9], Some(13)), vec![2, 9]);
        assert!(rotate_after(Vec::new(), Some(3)).is_empty());
    }
    #[test]
    fn identity_describes_the_specific_observation_and_never_a_placeholder() {
        let a = candidate(0x10, "Même souris", Kind::Mouse, 2, Some(0));
        let b = candidate(0x20, "Même souris", Kind::Mouse, 7, Some(0));
        let (_, _, ids) = gather(
            vec![a.clone(), b.clone()],
            &[],
            true,
            [Some(0x10), None],
            |_, _| panic!(),
        );
        assert_eq!(ids.windows, [Some(0x20), None]);
        assert_eq!(ids.radio, [Some(0x10), None]);
        let (_, _, ids) = gather(
            vec![a, b],
            &[0x10, 0x20],
            true,
            [None, None],
            |_, _| panic!(),
        );
        assert_eq!(ids.windows, [None, None]);
        let stale = remember(&mut [Some((0x20, "Même souris".into())), None], None, true);
        let (_, _, ids) = gather(stale, &[], false, [None, None], |_, _| panic!());
        assert_eq!(ids.windows, [None, None]);
    }
    #[test]
    fn radio_is_identified_only_by_an_unambiguous_physical_usb_root() {
        let mut g = BTreeMap::new();
        let dongle = |r| Group {
            usb: true,
            radio: Some(r),
            ..Default::default()
        };
        assert_eq!(radio_role(r"USB\VID_046D&PID_C547\INSTANCE"), Some(0));
        assert_eq!(radio_role(r"HID\VID_046D&PID_C547\INSTANCE"), None);
        assert_eq!(radio_role(r"USB\VID_046D&PID_C094&MI_00\INSTANCE"), None);
        g.insert(10, dongle(0));
        g.insert(42, dongle(1));
        assert_eq!(radio_ids(&g, true), [Some(10), Some(42)]);
        g.insert(20, dongle(0));
        assert_eq!(radio_ids(&g, true), [None, Some(42)]);
        assert_eq!(radio_ids(&g, false), [None, None]);
    }
    #[test]
    fn pinned_address_survives_later_windows_container_and_enumeration_order() {
        let address = 0xaabbccddee77;
        let saved = fallback_id(Some(address), "");
        let mut a = candidate(100, "Radio", Kind::Speaker, 4, None);
        a.address = Some(address);
        let mut b = candidate(200, "Radio", Kind::Speaker, 2, None);
        b.address = Some(address);
        for list in [vec![a.clone(), b.clone()], vec![b, a]] {
            let m = dedup(list, &[saved]);
            assert_eq!(m.len(), 1);
            assert!(m.contains_key(&saved));
        }
    }
    #[test]
    fn fallback_ids_do_not_depend_on_names() {
        assert_eq!(
            fallback_id(Some(0x0102), "a"),
            fallback_id(Some(0x0102), "b")
        );
        assert_ne!(
            fallback_id(Some(0x0102), "a"),
            fallback_id(Some(0x0103), "a")
        );
        assert_eq!(fallback_id(None, "Aep:One"), fallback_id(None, "aep:one"));
        assert_ne!(fallback_id(None, "Aep:One"), fallback_id(None, "Aep:Two"));
        assert!(has_vendor("HID\\VID&0002046D_PID&4055"));
        assert!(!has_vendor("USB\\VID_1234&PID_046D"));
    }
    #[test]
    #[ignore = "Contrôle local facultatif, sans épinglage ni modification des appareils"]
    fn passive_inventory_on_this_pc() {
        let _apartment = Apartment::new(false);
        // Optional narrowly scoped evidence for a named, already paired device.
        // Do not print addresses, endpoint IDs or container GUIDs.
        if let Ok(name) = std::env::var("BATTERIES_TEST_DEVICE") {
            let (groups, _) = pnp();
            for le in [false, true] {
                for d in paired(le)
                    .into_iter()
                    .flatten()
                    .filter(|d| d.Name().is_ok_and(|s| s == name.as_str()))
                {
                    let cid = prop(&d, CONTAINER).and_then(|p| p.GetGuid().ok());
                    let addr = prop(&d, ADDRESS)
                        .and_then(|p| p.GetString().ok())
                        .and_then(|s| parse_address(&s.to_string()));
                    let physical = cid
                        .and_then(|id| groups.get_key_value(&id.to_u128()))
                        .or_else(|| {
                            addr.and_then(|a| groups.iter().find(|(_, g)| g.bt_address == Some(a)))
                        });
                    let container =
                        physical
                            .map(|(i, _)| GUID::from_u128(*i))
                            .or(cid)
                            .and_then(|id| {
                                container_info(&id, Instant::now() + Duration::from_secs(2))
                            });
                    println!("{name} · {} · IsConnected={:?} · charge endpoint={:?}, conteneur={:?}, enfants={:?}, conflit={}, matériel JBL Flip 3={}",
                        if le {"LE"}else{"Classic"},prop(&d,CONNECTED).and_then(|p|p.GetBoolean().ok()),device_life(&d),
                        container.as_ref().and_then(device_life),physical.and_then(|(_,g)|g.levels.value()),physical.is_some_and(|(_,g)|g.levels.conflict),physical.is_some_and(|(_,g)|g.flip3));
                }
            }
        }
        let (base, inv, ids) = scan_identified(&[]);
        println!(
            "Identités Windows disponibles : {:?} ; sources radio identifiées : {:?}",
            ids.windows.map(|i| i.is_some()),
            ids.radio.map(|i| i.is_some())
        );
        println!("Énumération complète : {}", inv.complete);
        for s in base.into_iter().flatten() {
            println!(
                "Logitech : {} · {} · {}",
                s.name,
                s.link,
                s.state.readable()
            );
        }
        for d in inv.devices {
            println!(
                "{:?} : {} · {} · {}",
                d.kind,
                d.sample.name,
                d.sample.link,
                d.sample.state.readable()
            );
        }
    }
}
