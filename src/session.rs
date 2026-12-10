use std::{
    env,
    ffi::{OsStr, OsString},
    fs, io,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    process::Command,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS,
        HANDLE, WAIT_OBJECT_0,
    },
    System::{Registry::*, Threading::*},
    UI::WindowsAndMessaging::{FindWindowW, GetWindowThreadProcessId, PostMessageW, WM_CLOSE},
};

const EXE: &str = "BatteriesLogitech.exe";
const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE: &str = "BatteriesLogitech";
pub const STATE_FILE: &str = "etat.txt";

pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(Some(0)).collect()
}
pub fn directory() -> io::Result<PathBuf> {
    Ok(PathBuf::from(
        env::var_os("LOCALAPPDATA").ok_or_else(|| io::Error::other("LOCALAPPDATA est absent"))?,
    )
    .join("BatteriesLogitech"))
}
fn program() -> io::Result<PathBuf> {
    Ok(directory()?.join(EXE))
}
fn rc(n: u32) -> io::Result<()> {
    if n == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(n as i32))
    }
}
fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => {
            a == b
                || a.as_os_str()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy())
        }
        _ => false,
    }
}
fn quoted(path: &Path) -> OsString {
    let mut s = OsString::from("\"");
    s.push(path);
    s.push("\"");
    s
}
pub fn auto() -> bool {
    let Ok(path) = program() else {
        return false;
    };
    unsafe {
        let mut bytes = 0;
        if RegGetValueW(
            HKEY_CURRENT_USER,
            wide(RUN).as_ptr(),
            wide(VALUE).as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            null_mut(),
            &mut bytes,
        ) != 0
            || bytes > 131072
        {
            return false;
        }
        let mut buf = vec![0u16; bytes as usize / 2 + 1];
        if RegGetValueW(
            HKEY_CURRENT_USER,
            wide(RUN).as_ptr(),
            wide(VALUE).as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            buf.as_mut_ptr().cast(),
            &mut bytes,
        ) != 0
        {
            return false;
        }
        let len = buf.iter().position(|v| *v == 0).unwrap_or(buf.len());
        OsString::from_wide(&buf[..len]) == quoted(&path)
    }
}
fn set_auto_io(enable: bool) -> io::Result<()> {
    unsafe {
        if enable {
            let data = wide(quoted(&program()?));
            rc(RegSetKeyValueW(
                HKEY_CURRENT_USER,
                wide(RUN).as_ptr(),
                wide(VALUE).as_ptr(),
                REG_SZ,
                data.as_ptr().cast(),
                (data.len() * 2) as u32,
            ))
        } else {
            let mut key = null_mut();
            let open = RegOpenKeyExW(
                HKEY_CURRENT_USER,
                wide(RUN).as_ptr(),
                0,
                KEY_SET_VALUE,
                &mut key,
            );
            if open == ERROR_FILE_NOT_FOUND {
                return Ok(());
            }
            rc(open)?;
            let n = RegDeleteValueW(key, wide(VALUE).as_ptr());
            RegCloseKey(key);
            if n == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                rc(n)
            }
        }
    }
}
pub fn set_auto(value: bool) -> Result<(), String> {
    set_auto_io(value).map_err(|e| format!("Impossible de modifier le démarrage automatique. {e}"))
}

pub struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
pub fn lock(name: &str) -> io::Result<Option<Handle>> {
    let h = unsafe {
        CreateMutexW(
            null(),
            0,
            wide(format!(r"Local\BatteriesLogitech.{name}.v1")).as_ptr(),
        )
    };
    if h.is_null() {
        return Err(io::Error::last_os_error());
    }
    let exists = unsafe { GetLastError() == ERROR_ALREADY_EXISTS };
    let h = Handle(h);
    Ok(if exists { None } else { Some(h) })
}

/// Le Shell associe les GUID au chemin non signé. Seule la copie installée crée les icônes.
pub fn dispatch_install() -> io::Result<bool> {
    let src = env::current_exe()?;
    let dest = program()?;
    if same_file(&src, &dest) {
        return Ok(false);
    }
    let Some(_guard) = lock("Installation")? else {
        return Ok(true);
    };
    fs::create_dir_all(directory()?)?;
    if !dest.exists() {
        let temp = directory()?.join("installation.part");
        fs::copy(src, &temp)?;
        fs::rename(&temp, &dest)?;
        if let Err(e) = set_auto_io(true) {
            let _ = fs::remove_file(&dest);
            return Err(e);
        }
    }
    Command::new(dest).spawn()?;
    Ok(true)
}

fn stop_installed(dest: &Path) -> io::Result<()> {
    let window = unsafe { FindWindowW(wide("BatteriesLogitech.Tray.v1").as_ptr(), null()) };
    if !window.is_null() {
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(window, &mut pid);
        }
        let raw = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            )
        };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let process = Handle(raw);
        let mut buf = vec![0u16; 32768];
        let mut n = buf.len() as u32;
        if unsafe { QueryFullProcessImageNameW(process.0, 0, buf.as_mut_ptr(), &mut n) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if !same_file(
            &PathBuf::from(OsString::from_wide(&buf[..n as usize])),
            dest,
        ) {
            return Err(io::Error::other(
                "Le chemin du processus actif ne correspond pas à cette installation.",
            ));
        }
        if unsafe { PostMessageW(window, WM_CLOSE, 0, 0) } == 0
            || unsafe { WaitForSingleObject(process.0, 5000) } != WAIT_OBJECT_0
        {
            return Err(io::Error::other(
                "L’utilitaire ne s’est pas fermé. Quitte-le depuis son menu, puis réessaie.",
            ));
        }
    }
    Ok(())
}

/// Remplace le binaire au même chemin. Ni le choix de démarrage, ni les mesures
/// mémorisées, ni les préférences d'icônes de l'Explorateur ne sont effacés.
pub fn update() -> io::Result<()> {
    let dest = program()?;
    let src = env::current_exe()?;
    if same_file(&src, &dest) {
        return Err(io::Error::other(
            "Pour mettre à jour, lance la nouvelle copie depuis le dossier extrait.",
        ));
    }
    let Some(_guard) = lock("Installation")? else {
        return Err(io::Error::other("Une installation est en cours."));
    };
    let dir = directory()?;
    fs::create_dir_all(&dir)?;
    let existed = dest.exists();
    let tmp = dir.join("installation.part");
    fs::copy(&src, &tmp)?;
    if existed {
        stop_installed(&dest)?;
    }
    if let Err(e) = fs::rename(&tmp, &dest) {
        let _ = fs::remove_file(&tmp);
        if existed {
            let _ = Command::new(&dest).spawn();
        }
        return Err(e);
    }
    if !existed {
        set_auto_io(true)?;
    }
    Command::new(dest).spawn()?;
    Ok(())
}

pub fn uninstall() -> io::Result<()> {
    let dest = program()?;
    if same_file(&env::current_exe()?, &dest) {
        return Err(io::Error::other(
            "Pour désinstaller, utilise la copie livrée en dehors du dossier d’installation.",
        ));
    }
    let Some(_guard) = lock("Installation")? else {
        return Err(io::Error::other("Une installation est en cours."));
    };
    stop_installed(&dest)?;
    set_auto_io(false)?;
    let dir = directory()?;
    for path in [
        dest,
        dir.join(STATE_FILE),
        dir.join("etat.part"),
        dir.join("installation.part"),
        dir.join(crate::history::FILE),
        dir.join(crate::history::TEMP),
        dir.join(crate::estimate::FILE),
        dir.join(crate::estimate::TEMP),
        dir.join(crate::extras::FILE),
        dir.join(crate::extras::TEMP),
    ] {
        if let Err(e) = fs::remove_file(path) {
            if e.kind() != io::ErrorKind::NotFound {
                return Err(e);
            }
        }
    }
    if let Err(e) = fs::remove_dir(dir) {
        // Ne pas effacer d'éventuels documents personnels dans ce répertoire.
        if !matches!(
            e.kind(),
            io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::NotFound
        ) {
            return Err(e);
        }
    }
    Ok(())
}
