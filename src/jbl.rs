//! JBL Flip 3 only, Bluetooth SIG vendor 0057 / product 0023. Single read-only
//! GET_SPEAKER_INFO over the standard Serial Port service. Never open audio services.
use crate::winbattery::timed;
use std::{sync::mpsc, time::Instant};
use windows::{
    core::{Interface, HSTRING},
    Devices::Bluetooth::{
        BluetoothCacheMode, BluetoothConnectionStatus, BluetoothDevice, BluetoothError,
        Rfcomm::RfcommServiceId,
    },
    Foundation::{AsyncActionCompletedHandler, AsyncStatus, IAsyncAction},
    Networking::Sockets::StreamSocket,
    Storage::Streams::{DataReader, DataWriter, InputStreamOptions},
};

/// Windows BTHENUM uses a Bluetooth SIG vendor source in the high word.
pub(crate) fn flip3_hardware_id(ids: &str) -> bool {
    ids.split_ascii_whitespace()
        .filter_map(|s| s.strip_prefix("BTHENUM\\"))
        .filter_map(|s| s.split('\\').next())
        .any(|s| s.ends_with("_VID&00010057_PID&0023"))
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Reading {
    pub percent: u8,
    pub charging: bool,
}

fn payload(bytes: &[u8]) -> Option<Reading> {
    let (&index, mut remaining) = bytes.split_first()?;
    if index != 0 {
        return None;
    }
    let mut model = None;
    let mut battery = None;
    while let Some((&tag, rest)) = remaining.split_first() {
        // The name is length-prefixed. The other known fields have fixed widths.
        // Do not search raw bytes for 44: a name or product ID may contain it.
        let length = match tag {
            0xc1 => 1 + usize::from(*rest.first()?),
            0x42 => 2,
            0x43..=0x47 => 1,
            _ => return None,
        };
        let (value, next) = rest.split_at_checked(length)?;
        match tag {
            0x42 if model.is_none() => model = Some(u16::from_be_bytes(value.try_into().ok()?)),
            0x44 if battery.is_none() => battery = Some(value[0]),
            0x42 | 0x44 => return None,
            _ => {}
        }
        remaining = next;
    }
    if model != Some(0x0023) {
        return None;
    }
    let raw = battery?;
    let percent = raw & 0x7f;
    (percent <= 100).then_some(Reading {
        percent,
        charging: raw & 0x80 != 0,
    })
}
#[derive(Debug, PartialEq, Eq)]
enum Frame {
    Partial,
    Skip(usize),
    Level(Reading),
    Invalid,
}
fn inspect(buf: &[u8]) -> Frame {
    if buf.first().is_some_and(|b| *b != 0xaa) {
        return Frame::Invalid;
    }
    if buf.len() < 3 {
        return Frame::Partial;
    }
    let end = 3 + usize::from(buf[2]);
    let Some(body) = buf.get(3..end) else {
        return Frame::Partial;
    };
    if buf[1] != 0x12 {
        return Frame::Skip(end);
    }
    payload(body).map_or(Frame::Invalid, Frame::Level)
}
struct Socket(StreamSocket);
impl Drop for Socket {
    fn drop(&mut self) {
        let _ = self.0.Close();
    }
}
fn connect(
    until: Instant,
    start: impl FnOnce() -> windows::core::Result<IAsyncAction>,
) -> Option<()> {
    if Instant::now() >= until {
        return None;
    }
    let op = start().ok()?;
    let (send, recv) = mpsc::sync_channel(1);
    if op
        .SetCompleted(&AsyncActionCompletedHandler::new(move |_, status| {
            let _ = send.try_send(status);
            Ok(())
        }))
        .is_err()
        || recv
            .recv_timeout(until.saturating_duration_since(Instant::now()))
            .ok()
            != Some(AsyncStatus::Completed)
    {
        let _ = op.Cancel();
        return None;
    }
    op.GetResults().ok()
}
/// The caller checks pairing, hardware identity, connection, pin and Windows
/// battery properties. Re-check the connection before opening the channel, and
/// again after opening and before transmitting, to avoid waking a departed device.
pub(crate) fn read(endpoint: &HSTRING, until: Instant) -> Option<Reading> {
    let dev = timed(until, || BluetoothDevice::FromIdAsync(endpoint))?;
    if dev.Name().ok()? != "JBL Flip 3"
        || dev.ConnectionStatus().ok()? != BluetoothConnectionStatus::Connected
    {
        return None;
    }
    let spp = RfcommServiceId::SerialPort().ok()?;
    let discovery = timed(until, || {
        dev.GetRfcommServicesForIdWithCacheModeAsync(&spp, BluetoothCacheMode::Uncached)
    })?;
    if discovery.Error().ok()? != BluetoothError::Success {
        return None;
    }
    let services = discovery.Services().ok()?;
    if services.Size().ok()? != 1 {
        return None;
    }
    let svc = services.GetAt(0).ok()?;
    if svc.ServiceId().ok()?.Uuid().ok()? != spp.Uuid().ok()?
        || dev.ConnectionStatus().ok()? != BluetoothConnectionStatus::Connected
    {
        return None;
    }
    let host = svc.ConnectionHostName().ok()?;
    let port = svc.ConnectionServiceName().ok()?;
    let socket = Socket(StreamSocket::new().ok()?);
    connect(until, || socket.0.ConnectAsync(&host, &port))?;
    if dev.ConnectionStatus().ok()? != BluetoothConnectionStatus::Connected {
        return None;
    }
    let reader = DataReader::CreateDataReader(&socket.0.InputStream().ok()?).ok()?;
    reader
        .SetInputStreamOptions(InputStreamOptions::Partial)
        .ok()?;
    let writer = DataWriter::CreateDataWriter(&socket.0.OutputStream().ok()?).ok()?;
    writer.WriteBytes(&[0xaa, 0x11, 0]).ok()?;
    if timed(until, || {
        writer
            .StoreAsync()?
            .cast::<windows::Foundation::IAsyncOperation<u32>>()
    })? != 3
    {
        return None;
    }
    let mut pending = Vec::with_capacity(768);
    let mut frames = 0;
    for _ in 0..32 {
        let n = timed(until, || {
            reader
                .LoadAsync(512)?
                .cast::<windows::Foundation::IAsyncOperation<u32>>()
        })?;
        if !(1..=512).contains(&n) {
            return None;
        }
        let mut chunk = [0u8; 512];
        let chunk = &mut chunk[..n as usize];
        reader.ReadBytes(chunk).ok()?;
        pending.extend_from_slice(chunk);
        loop {
            match inspect(&pending) {
                Frame::Partial => break,
                Frame::Invalid => return None,
                Frame::Level(reading) => return Some(reading),
                Frame::Skip(n) => {
                    frames += 1;
                    if frames > 16 {
                        return None;
                    }
                    pending.drain(..n);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    fn message(raw: u8) -> Vec<u8> {
        let mut p = vec![0, 0xc1, 10];
        p.extend_from_slice(b"JBL Flip 3");
        p.extend_from_slice(&[0x42, 0, 0x23, 0x43, 1, 0x44, raw, 0x45, 0, 0x46, 0, 0x47, 1]);
        let mut m = vec![0xaa, 0x12, p.len() as u8];
        m.extend(p);
        m
    }
    #[test]
    fn hardware_vendor_must_come_from_bluetooth_sig_and_match_exact_product() {
        assert!(flip3_hardware_id(
            "BTHENUM\\{GUID}_VID&00010057_PID&0023\\LOCAL"
        ));
        for s in [
            "USB\\VID_0057&PID_0023",
            "BTHENUM\\{GUID}_VID&00020057_PID&0023",
            "BTHENUM\\{GUID}_VID&00010057_PID&00230",
            "BTHENUM\\{GUID}_VID&00010058_PID&0023",
        ] {
            assert!(!flip3_hardware_id(s))
        }
    }
    #[test]
    fn confirmed_layout_and_separate_charging_flag() {
        for (byte, percent, charging) in [
            (0x3c, 60, false),
            (0x80, 0, true),
            (0xe4, 100, true),
            (0, 0, false),
        ] {
            let m = message(byte);
            assert_eq!(m[2], 26);
            assert_eq!(inspect(&m), Frame::Level(Reading { percent, charging }));
            for cut in 0..m.len() {
                assert_eq!(inspect(&m[..cut]), Frame::Partial)
            }
        }
    }
    #[test]
    fn untrusted_or_ambiguous_frames_never_supply_a_level() {
        let mut wrong = message(55);
        wrong[18] = 0x24;
        assert_eq!(inspect(&wrong), Frame::Invalid);
        let mut wrong = message(55);
        wrong[3] = 1;
        assert_eq!(inspect(&wrong), Frame::Invalid);
        for r in [101, 127, 229, 255] {
            assert_eq!(inspect(&message(r)), Frame::Invalid)
        }
        let mut unk = message(55);
        unk.push(0xfe);
        unk[2] += 1;
        assert_eq!(inspect(&unk), Frame::Invalid);
        let mut dup = message(55);
        dup.extend([0x44, 60]);
        dup[2] += 2;
        assert_eq!(inspect(&dup), Frame::Invalid);
        assert_eq!(
            inspect(&[0xaa, 0x12, 6, 0, 0xc1, 3, 0x44, 89, 12]),
            Frame::Invalid
        );
        assert_eq!(inspect(&[0xaa, 0x12, 3, 0, 0x44, 60]), Frame::Invalid);
        assert_eq!(inspect(&[0xaa, 0x12, 4, 0, 0xc1, 3, 0x44]), Frame::Invalid);
        assert_eq!(inspect(&[0xaa, 0x11, 1, 0x44]), Frame::Skip(4));
        assert_eq!(inspect(&[0, 0x12, 0]), Frame::Invalid);
    }
}
