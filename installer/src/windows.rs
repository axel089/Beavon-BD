//! Lo que hay que preguntarle directamente a Windows.
use std::{ffi::OsStr, fs, io, os::windows::ffi::OsStrExt, path::Path, ptr};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HWND, LPARAM},
    Storage::FileSystem::GetDiskFreeSpaceExW,
    System::{
        Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ},
        Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION},
    },
    UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsIconic, IsWindowVisible, MessageBoxW, PostMessageW, SetForegroundWindow, ShowWindow, MB_ICONERROR, SW_RESTORE, WM_CLOSE,
    },
};

fn w(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

/// Texto de HKEY_CURRENT_USER; con `valor` vacío, el predeterminado de la clave.
pub fn registro(clave: &str, valor: &str) -> Option<String> {
    let mut b = [0u16; 1024];
    let mut n = size_of_val(&b) as u32;
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, w(clave).as_ptr(), w(valor).as_ptr(), RRF_RT_REG_SZ, ptr::null_mut(), b.as_mut_ptr().cast(), &mut n) };
    let s = String::from_utf16_lossy(&b[..(n as usize / 2).min(b.len())]);
    (r == 0).then(|| s.trim_end_matches('\0').to_string()).filter(|s| !s.is_empty())
}

/// Bytes libres para este usuario en el disco de `dir`, que debe existir.
pub fn libre(dir: &Path) -> io::Result<u64> {
    #[cfg(debug_assertions)]
    if let Some(n) = std::env::var("BEAVON_PRUEBA_LIBRE").ok().and_then(|n| n.parse().ok()) {
        return Ok(n);
    }
    let mut n = 0;
    match unsafe { GetDiskFreeSpaceExW(w(dir).as_ptr(), &mut n, ptr::null_mut(), ptr::null_mut()) } {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(n),
    }
}

/// Windows no deja escribir en un ejecutable abierto (ERROR_SHARING_VIOLATION).
pub fn en_uso(exe: &Path) -> bool {
    fs::OpenOptions::new().write(true).open(exe).is_err_and(|e| e.raw_os_error() == Some(32))
}

struct Busca {
    exe: std::path::PathBuf,
    hallada: bool,
}

/// Cierra con educación las ventanas del programa `exe`. Falso si no se encontró ninguna.
pub fn cerrar(exe: &Path) -> bool {
    let Ok(exe) = fs::canonicalize(exe) else { return false };
    let mut b = Busca { exe, hallada: false };
    unsafe { EnumWindows(Some(una), &mut b as *mut Busca as LPARAM) };
    b.hallada
}

unsafe extern "system" fn una(h: HWND, p: LPARAM) -> i32 {
    let b = &mut *(p as *mut Busca);
    let mut pid = 0;
    if IsWindowVisible(h) == 0 || GetWindowThreadProcessId(h, &mut pid) == 0 {
        return 1;
    }
    let proceso = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
    if proceso.is_null() {
        return 1;
    }
    let mut ruta = [0u16; 1024];
    let mut n = ruta.len() as u32;
    let ok = QueryFullProcessImageNameW(proceso, 0, ruta.as_mut_ptr(), &mut n);
    CloseHandle(proceso);
    if ok != 0 && fs::canonicalize(String::from_utf16_lossy(&ruta[..n as usize])).is_ok_and(|r| r == b.exe) {
        // Al frente, para que se vea si pregunta por cambios sin guardar
        if IsIconic(h) != 0 {
            ShowWindow(h, SW_RESTORE);
        }
        SetForegroundWindow(h);
        b.hallada |= PostMessageW(h, WM_CLOSE, 0, 0) != 0;
    }
    1
}

pub fn aviso(texto: &str) {
    unsafe { MessageBoxW(ptr::null_mut(), w(texto).as_ptr(), w("Beavon").as_ptr(), MB_ICONERROR) };
}
