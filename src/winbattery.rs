//! Windows Plug-and-Play properties, paired Bluetooth endpoints and the standard BAS.
//! All measurements are read-only. No pairing, scanning for new radios or forced connection.
use crate::{Sample, State};
use std::{
    collections::BTreeMap,
    marker::PhantomData,
    ptr,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    time::Duration,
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
    Foundation::DEVPROPKEY,
};

const CONNECTED: &str = "System.Devices.Aep.IsConnected";
const CONTAINER: &str = "System.Devices.Aep.ContainerId";
const ADDRESS: &str = "System.Devices.Aep.DeviceAddress";
const LIFE: &str = "System.Devices.BatteryLife";
const APPEARANCE: &str = "System.Devices.Aep.Bluetooth.Le.Appearance";
const COD: &str = "System.Devices.Aep.Bluetooth.Cod.Major";
const COD_MINOR: &str = "System.Devices.Aep.Bluetooth.Cod.Minor";
const MANUFACTURER: &str = "System.Devices.Manufacturer";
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
fn wait<T: RuntimeType + 'static>(op: IAsyncOperation<T>) -> Option<T> {
    let (tx, rx) = mpsc::sync_channel(1);
    op.SetCompleted(&AsyncOperationCompletedHandler::<T>::new(move |_, s| {
        let _ = tx.try_send(s);
        Ok(())
    }))
    .ok()?;
    if rx.recv_timeout(Duration::from_secs(5)).ok() != Some(AsyncStatus::Completed) {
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
fn container_info(guid: &GUID) -> Option<DeviceInformation> {
    let id = HSTRING::from(format!("{{{:?}}}", guid));
    wait(
        DeviceInformation::CreateFromIdAsyncWithKindAndAdditionalProperties(
            &id,
            &props(&[LIFE, MANUFACTURER])?,
            DeviceInformationKind::DeviceContainer,
        )
        .ok()?,
    )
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
    level: Option<u8>,
    bt_address: Option<u64>,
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
fn pnp() -> BTreeMap<u128, Group> {
    let mut groups = BTreeMap::<u128, Group>::new();
    let set = unsafe {
        SetupDiGetClassDevsW(
            ptr::null(),
            ptr::null(),
            ptr::null_mut(),
            DIGCF_ALLCLASSES | DIGCF_PRESENT,
        )
    };
    if set == -1 {
        return groups;
    }
    for i in 0.. {
        let mut dev = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        if unsafe { SetupDiEnumDeviceInfo(set, i, &mut dev) } == 0 {
            break;
        }
        let mut id = [0u16; 512];
        let mut n = 0;
        if unsafe {
            SetupDiGetDeviceInstanceIdW(set, &dev, id.as_mut_ptr(), id.len() as u32, &mut n)
        } == 0
        {
            continue;
        }
        let id = String::from_utf16_lossy(&id[..(n as usize).saturating_sub(1)]).to_uppercase();
        if !(id.starts_with("BTH")
            || id.starts_with("HID\\")
            || id.starts_with("SWD\\MMDEVAPI\\")
            || (id.starts_with("USB\\") && has_vendor(&id)))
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
            continue;
        };
        if guid.to_u128() == 0 || guid.to_u128() == 0x00000000_0000_0000_ffff_ffffffffffff {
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
        g.logitech |= has_vendor(&id)
            || has_vendor(&string(&DEVPKEY_Device_HardwareIds).to_uppercase())
            || branded(&friendly)
            || branded(&bus)
            || branded(&string(&DEVPKEY_Device_Manufacturer));
        g.usb |= id.starts_with("USB\\") && has_vendor(&id);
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
                    g.level = g.level.or_else(|| percent(*v))
                }
            }
        }
    }
    unsafe { SetupDiDestroyDeviceInfoList(set) };
    groups
}

fn gatt(id: &HSTRING) -> Option<u8> {
    let dev = wait(BluetoothLEDevice::FromIdAsync(id).ok()?)?;
    if dev.ConnectionStatus().ok()? != BluetoothConnectionStatus::Connected {
        return None;
    }
    // Use cached topology; the battery value itself is always requested uncached.
    let sr = wait(
        dev.GetGattServicesForUuidAsync(GattServiceUuids::Battery().ok()?)
            .ok()?,
    )?;
    if sr.Status().ok()? != GattCommunicationStatus::Success {
        return None;
    }
    let services = sr.Services().ok()?;
    // Multiple services can represent different batteries. Do not select one arbitrarily.
    if services.Size().ok()? != 1 {
        return None;
    }
    let svc = services.GetAt(0).ok()?;
    let cr = wait(
        svc.GetCharacteristicsForUuidAsync(GattCharacteristicUuids::BatteryLevel().ok()?)
            .ok()?,
    )?;
    if cr.Status().ok()? != GattCommunicationStatus::Success {
        return None;
    }
    let c = cr.Characteristics().ok()?.GetAt(0).ok()?;
    let r = wait(
        c.ReadValueWithCacheModeAsync(BluetoothCacheMode::Uncached)
            .ok()?,
    )?;
    if r.Status().ok()? != GattCommunicationStatus::Success {
        return None;
    }
    let buf = r.Value().ok()?;
    if buf.Length().ok()? != 1 {
        return None;
    }
    percent(DataReader::FromBuffer(&buf).ok()?.ReadByte().ok()?)
}

fn bluetooth_role(
    name: &str,
    group: Option<&Group>,
    appearance: u16,
    major: u16,
    minor: u16,
) -> Option<usize> {
    named_role(name).or_else(|| {
        if group.is_some_and(|g| g.headset) {
            Some(1)
        } else if group.is_some_and(|g| g.mouse)
            || appearance == 0x03c2
            || (major == 5 && (minor & 0x20) != 0)
        {
            Some(0)
        } else if matches!(appearance, 0x0941..=0x0943)
            || (major == 4 && matches!(minor, 1 | 2 | 6))
        {
            Some(1)
        } else {
            None
        }
    })
}
fn parse_address(raw: &str) -> Option<u64> {
    let s = raw.replace([':', '-'], "");
    if s.len() != 12 {
        return None;
    }
    u64::from_str_radix(&s, 16).ok()
}
fn inspect_bt(
    di: &DeviceInformation,
    le: bool,
    groups: &BTreeMap<u128, Group>,
) -> Option<(usize, Sample)> {
    let name = di.Name().ok()?.to_string();
    let guid = prop(di, CONTAINER).and_then(|p| p.GetGuid().ok());
    let group = guid
        .as_ref()
        .and_then(|k| groups.get(&k.to_u128()))
        .or_else(|| {
            let address = parse_address(&prop(di, ADDRESS)?.GetString().ok()?.to_string())?;
            groups.values().find(|g| g.bt_address == Some(address))
        });
    let container = guid.as_ref().and_then(container_info);
    let maker = container
        .as_ref()
        .and_then(|c| prop(c, MANUFACTURER))
        .and_then(|p| p.GetString().ok());
    if !branded(&name)
        && !group.is_some_and(|g| g.logitech)
        && !maker.is_some_and(|s| branded(&s.to_string()))
    {
        return None;
    }
    let integer = |key: &str| {
        prop(di, key)
            .and_then(|p| p.GetUInt16().ok())
            .unwrap_or_default()
    };
    let idx = bluetooth_role(
        &name,
        group,
        integer(APPEARANCE),
        integer(COD),
        integer(COD_MINOR),
    )?;
    let connected = prop(di, CONNECTED).and_then(|p| p.GetBoolean().ok());
    let mut link = if le {
        "Bluetooth LE · Windows"
    } else {
        "Bluetooth · Windows"
    };
    let state = match connected {
        Some(false) => State::Offline,
        None => State::Unavailable,
        Some(true) => {
            let win = device_life(di)
                .or_else(|| group.and_then(|g| g.level))
                .or_else(|| container.as_ref().and_then(device_life));
            if let Some(v) = win {
                State::Percent(v)
            } else if let Some(v) = le.then(|| di.Id().ok().and_then(|id| gatt(&id))).flatten() {
                link = "Bluetooth LE · service de batterie";
                State::Percent(v)
            } else {
                State::Unavailable
            }
        }
    };
    Some((
        idx,
        Sample {
            name,
            link: link.into(),
            state,
        },
    ))
}
fn selector(le: bool) -> Option<HSTRING> {
    if le {
        BluetoothLEDevice::GetDeviceSelectorFromPairingState(true).ok()
    } else {
        BluetoothDevice::GetDeviceSelectorFromPairingState(true).ok()
    }
}
pub fn scan() -> [Option<Sample>; 2] {
    let _apartment = Apartment::new(false);
    let mut out: [Option<Sample>; 2] = [None, None];
    let mut scores = [0; 2];
    let mut choose = |i: usize, score: u8, s: Sample| {
        if score > scores[i] {
            scores[i] = score;
            out[i] = Some(s)
        }
    };
    let groups = pnp();
    for (id, g) in &groups {
        if !g.usb || !g.logitech {
            continue;
        }
        let idx = if g.headset {
            1
        } else if g.mouse {
            0
        } else {
            continue;
        };
        let c = container_info(&GUID::from_u128(*id));
        let level = g.level.or_else(|| c.as_ref().and_then(device_life));
        // A receiver-wide percentage could survive radio disconnect or belong to a second
        // device on a multi-device receiver. Only direct USB devices qualify here.
        let state = level
            .filter(|_| !g.receiver)
            .map(State::Percent)
            .unwrap_or(State::Unavailable);
        let score = if matches!(state, State::Percent(_)) {
            5
        } else {
            1
        };
        choose(
            idx,
            score,
            Sample {
                name: g.name.clone(),
                link: "USB · Windows".into(),
                state,
            },
        );
    }
    // Keep only device names. An enumeration failure must never replay a percentage
    // or change a known paired peripheral to "disconnected".
    static KNOWN: Mutex<[[Option<String>; 2]; 2]> = Mutex::new([[None, None], [None, None]]);
    let mut failures = 0;
    for (transport, le) in [true, false].into_iter().enumerate() {
        let scan = paired(le, &groups);
        let mut names = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
        failures += u8::from(scan.is_none());
        merge_paired(&mut names[transport], scan, le, &mut choose);
    }
    if failures == 2 {
        for (i, s) in out.iter_mut().enumerate() {
            if s.is_none() {
                *s = Some(Sample {
                    name: ["Souris Logitech", "Casque Logitech"][i].into(),
                    link: "Énumération Bluetooth indisponible".into(),
                    state: State::Unavailable,
                });
            }
        }
    }
    out
}
fn merge_paired(
    names: &mut [Option<String>; 2],
    scan: Option<Vec<(usize, Sample)>>,
    le: bool,
    mut choose: impl FnMut(usize, u8, Sample),
) {
    match scan {
        Some(results) => {
            *names = [None, None];
            for (idx, s) in results {
                names[idx] = Some(s.name.clone());
                let score = match s.state {
                    State::Percent(_) | State::Label(_) | State::Voltage(_) => 6,
                    State::Unavailable => 3,
                    State::Offline => 2,
                    State::Cached { .. } | State::ProXReading { .. } | State::Estimated { .. } => {
                        continue
                    } // not emitted by this backend
                };
                choose(idx, score, s);
            }
        }
        None => {
            for (idx, name) in names.iter().enumerate() {
                if let Some(name) = name {
                    choose(
                        idx,
                        3,
                        Sample {
                            name: name.clone(),
                            link: if le {
                                "Bluetooth LE · lecture Windows impossible"
                            } else {
                                "Bluetooth · lecture Windows impossible"
                            }
                            .into(),
                            state: State::Unavailable,
                        },
                    );
                }
            }
        }
    }
}
fn paired(le: bool, groups: &BTreeMap<u128, Group>) -> Option<Vec<(usize, Sample)>> {
    let sel = selector(le)?;
    let p = props(&[
        CONNECTED, CONTAINER, ADDRESS, LIFE, APPEARANCE, COD, COD_MINOR,
    ])?;
    let op = DeviceInformation::FindAllAsyncWithKindAqsFilterAndAdditionalProperties(
        &sel,
        &p,
        DeviceInformationKind::AssociationEndpoint,
    )
    .ok()?;
    let devices = wait(op)?;
    let mut found = Vec::new();
    for i in 0..devices.Size().ok()? {
        if let Some(d) = inspect_bt(&devices.GetAt(i).ok()?, le, groups) {
            found.push(d);
        }
    }
    Some(found)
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
    #[test]
    fn enumeration_error_keeps_identity_but_never_a_stale_level() {
        let mut names = [None, None];
        let first = Sample {
            name: "MX Master".into(),
            link: "Bluetooth LE".into(),
            state: State::Percent(82),
        };
        merge_paired(&mut names, Some(vec![(0, first)]), true, |_, _, _| {});
        let mut observed = None;
        merge_paired(&mut names, None, true, |slot, _, s| {
            assert_eq!(slot, 0);
            assert_eq!(s.name, "MX Master");
            observed = Some(s.state);
        });
        assert!(matches!(observed, Some(State::Unavailable)));
        merge_paired(&mut names, Some(vec![]), true, |_, _, _| {});
        assert_eq!(names, [None, None]);
    }
    #[test]
    fn no_invented_percentage() {
        assert_eq!(
            (percent(0), percent(100), percent(101), percent(255)),
            (Some(0), Some(100), None, None)
        );
    }
    #[test]
    fn distinguish_device_types() {
        assert_eq!(bluetooth_role("Logitech", None, 0x03c2, 0, 0), Some(0));
        assert_eq!(bluetooth_role("Logitech", None, 0, 4, 1), Some(1));
        assert_eq!(bluetooth_role("Logitech", None, 0x03c1, 0, 0), None);
        assert_eq!(bluetooth_role("Logitech", None, 0, 4, 4), None);
    }
    #[test]
    fn vendor_requires_evidence() {
        assert!(has_vendor("HID\\VID&0002046D_PID&4055"));
        assert!(!has_vendor("USB\\VID_1234&PID_046D"));
        assert!(!branded("Headphone"));
    }
}
