//! Conexiones guardadas. Las contraseñas van al almacén de credenciales del sistema.
use crate::db::{Config, Res};
use std::{fs, path::Path};

const SERVICE: &str = "Beavon";

pub fn load(file: &Path) -> Res<Vec<Config>> {
    match fs::read_to_string(file) {
        Ok(s) => serde_json::from_str(&s).map_err(|e| format!("El archivo de conexiones está dañado ({}): {e}", file.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(format!("No se pudieron leer las conexiones: {e}")),
    }
}

pub fn save(file: &Path, list: &[Config]) -> Res<()> {
    write(file, serde_json::to_string_pretty(list).unwrap().as_bytes()).map_err(|e| format!("No se pudieron guardar las conexiones: {e}"))
}

/// Escritura atómica: el archivo queda entero o como estaba.
pub fn write(file: &Path, data: &[u8]) -> std::io::Result<()> {
    fs::create_dir_all(file.parent().unwrap())?;
    // Con el nombre entero delante no pisa un .tmp ajeno: los proyectos viven en carpetas del usuario
    let mut tmp = file.as_os_str().to_owned();
    tmp.push(".tmp");
    let r = fs::write(&tmp, data).and_then(|_| fs::rename(&tmp, file));
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r
}

fn entry(id: &str) -> Res<keyring::Entry> {
    keyring::Entry::new(SERVICE, id).map_err(|e| format!("Almacén de credenciales: {e}"))
}

pub fn password(id: &str) -> Res<Option<String>> {
    match entry(id)?.get_password() {
        Ok(p) => Ok(Some(p)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(format!("No se pudo leer la contraseña guardada: {e}")),
    }
}

pub fn set_password(id: &str, p: Option<&str>) -> Res<()> {
    let r = match p {
        Some(p) => entry(id)?.set_password(p),
        None => match entry(id)?.delete_credential() {
            Err(keyring::Error::NoEntry) => Ok(()),
            r => r,
        },
    };
    r.map_err(|e| format!("No se pudo guardar la contraseña: {e}"))
}
