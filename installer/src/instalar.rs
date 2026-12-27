//! Ejecuta el NSIS en silencio, mide lo que va escribiendo y, si algo falla o se cancela, deja la carpeta como estaba.
use crate::windows;
use serde::{Deserialize, Serialize};
use std::{
    env, fs, io,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{self, Child, Command, ExitStatus},
    sync::atomic::{AtomicBool, Ordering::SeqCst},
    thread::sleep,
    time::Duration,
};

const SETUP: &[u8] = include_bytes!(env!("SETUP"));
pub const APP_EXE: &str = env!("APP_EXE");
pub const VERSION: &str = env!("VERSION");
pub const APP_SIZE: u64 = const_u64(env!("APP_SIZE"));
/// Holgura de disco para el desinstalador y los accesos directos.
const MARGEN: u64 = 8 << 20;

const fn const_u64(s: &str) -> u64 {
    match u64::from_str_radix(s, 10) {
        Ok(n) => n,
        Err(_) => panic!("APP_SIZE no es un número"),
    }
}

#[derive(Deserialize)]
pub struct Pedido {
    pub carpeta: PathBuf,
    pub escritorio: bool,
    pub sql: bool,
}

/// Bytes medidos en disco. NSIS descomprime todo a un temporal y después lo copia a su sitio.
#[derive(Clone, Serialize, PartialEq, Debug)]
pub struct Avance {
    descomprimido: u64,
    copiado: u64,
    total: u64,
}

#[derive(Serialize, Debug, PartialEq)]
#[serde(tag = "tipo", content = "texto", rename_all = "lowercase")]
pub enum Fallo {
    Abierta,
    Cancelada,
    /// Se arregla eligiendo otra carpeta.
    Carpeta(String),
    Otro(String),
}

impl Fallo {
    pub fn otro(t: impl Into<String>) -> Self {
        Fallo::Otro(t.into())
    }
    fn carpeta(dir: &Path, e: io::Error) -> Self {
        Fallo::Carpeta(match e.kind() {
            io::ErrorKind::PermissionDenied => format!("No tienes permiso para escribir en {}. Elige otra carpeta.", dir.display()),
            _ => format!("No se puede usar {}: {e}", dir.display()),
        })
    }
}

fn mb(n: u64) -> String {
    format!("{} MB", n.div_ceil(1_000_000))
}

/// Dentro de la carpeta elegida, una propia para la app.
pub fn subcarpeta(dir: PathBuf) -> PathBuf {
    if dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case("beavon")) { dir } else { dir.join("Beavon") }
}

/// Dónde espera la versión anterior mientras se copia la nueva.
pub fn apartada(dir: &Path) -> PathBuf {
    dir.join(format!("{APP_EXE}.anterior"))
}

/// Carpeta temporal que se borra sola.
struct Temporal(PathBuf);
impl Temporal {
    fn nueva() -> io::Result<Self> {
        let dir = env::temp_dir().join(format!("beavon-instalador-{}", process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("nsis"))?;
        let t = Temporal(dir);
        fs::write(t.setup(), SETUP)?;
        Ok(t)
    }
    fn setup(&self) -> PathBuf {
        self.0.join("beavon-setup.exe")
    }
}
impl Drop for Temporal {
    fn drop(&mut self) {
        // El antivirus suele retener unos instantes el ejecutable recién cerrado
        for _ in 0..20 {
            if fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                break;
            }
            sleep(Duration::from_millis(100));
        }
    }
}

/// El NSIS con sus propias ventanas, para equipos sin WebView2.
pub fn normal() -> io::Result<()> {
    let t = Temporal::nueva()?;
    Command::new(t.setup()).status().map(drop)
}

/// Crea la carpeta y comprueba que se puede escribir y que cabe. Devuelve las que ha tenido que crear, de dentro afuera.
fn preparar(dir: &Path) -> Result<Vec<PathBuf>, Fallo> {
    if !dir.is_absolute() {
        return Err(Fallo::Carpeta("Elige una carpeta con su ruta completa.".into()));
    }
    let creadas: Vec<PathBuf> = dir.ancestors().take_while(|p| !p.exists()).map(Path::to_path_buf).collect();
    let comprobar = || {
        fs::create_dir_all(dir).map_err(|e| Fallo::carpeta(dir, e))?;
        let prueba = dir.join("beavon.prueba");
        fs::write(&prueba, b"").and_then(|_| fs::remove_file(&prueba)).map_err(|e| Fallo::carpeta(dir, e))?;
        let tmp = env::temp_dir();
        // NSIS descomprime en el temporal antes de copiar
        let (en_dir, en_tmp) = (APP_SIZE + MARGEN, APP_SIZE + SETUP.len() as u64 + MARGEN);
        let mismo = dir.components().next() == tmp.components().next();
        for (donde, hace_falta) in [(dir, if mismo { en_dir + en_tmp } else { en_dir }), (&*tmp, en_tmp)] {
            let libre = windows::libre(donde).map_err(|e| Fallo::carpeta(donde, e))?;
            if libre < hace_falta {
                let t = format!("No cabe en el disco {}. Hacen falta {} y quedan {}.", donde.components().next().map_or(String::new(), |c| c.as_os_str().to_string_lossy().replace(':', "")), mb(hace_falta), mb(libre));
                return Err(if donde == dir { Fallo::Carpeta(t) } else { Fallo::Otro(t) });
            }
        }
        Ok(())
    };
    match comprobar() {
        Ok(()) => Ok(creadas),
        Err(e) => {
            quitar_vacias(&creadas);
            Err(e)
        }
    }
}

fn quitar_vacias(creadas: &[PathBuf]) {
    for d in creadas {
        let _ = fs::remove_dir(d); // solo borra si está vacía
    }
}

pub fn instalar(p: &Pedido, cancelar: &AtomicBool, avisar: impl Fn(Avance)) -> Result<(), Fallo> {
    let (dir, exe, aparte) = (&p.carpeta, p.carpeta.join(APP_EXE), apartada(&p.carpeta));
    if !exe.exists() && aparte.exists() {
        fs::rename(&aparte, &exe).map_err(|e| Fallo::carpeta(dir, e))?;
    }
    if windows::en_uso(&exe) {
        return Err(Fallo::Abierta);
    }
    let creadas = preparar(dir)?;
    // Apartar la versión anterior permite volver a ella, y evita que el NSIS silencioso cierre a la fuerza la app si se abre ahora
    let habia = exe.exists();
    if habia {
        fs::rename(&exe, &aparte).map_err(|e| Fallo::carpeta(dir, e))?;
    }
    match ejecutar(p, &exe, cancelar, avisar) {
        Ok(()) => {
            let _ = fs::remove_file(&aparte);
            Ok(())
        }
        Err(fallo) => {
            let _ = fs::remove_file(&exe);
            if !habia {
                let _ = fs::remove_file(dir.join("uninstall.exe"));
            } else {
                fs::rename(&aparte, &exe).map_err(|e| Fallo::otro(format!("La instalación falló y no se pudo reponer la versión anterior ({e}). Vuelve a intentarlo: está guardada en {}.", aparte.display())))?;
            }
            quitar_vacias(&creadas);
            Err(fallo)
        }
    }
}

fn ejecutar(p: &Pedido, exe: &Path, cancelar: &AtomicBool, avisar: impl Fn(Avance)) -> Result<(), Fallo> {
    let t = Temporal::nueva().map_err(|e| Fallo::otro(format!("No se pudo preparar la instalación en la carpeta temporal: {e}")))?;
    let tmp = t.0.join("nsis");
    let mut nsis = Command::new(t.setup());
    nsis.env("TMP", &tmp).env("TEMP", &tmp).arg("/S");
    if !p.escritorio {
        nsis.arg("/ESCRITORIO=0");
    }
    if !p.sql {
        nsis.arg("/ABRIRSQL=0");
    }
    // NSIS exige /D= al final y sin comillas, aunque la ruta tenga espacios
    nsis.raw_arg(format!("/D={}", p.carpeta.display()));
    let mut nsis = nsis.spawn().map_err(|e| Fallo::otro(format!("Windows no dejó iniciar la instalación: {e}")))?;
    let fin = vigilar(&mut nsis, &tmp, exe, cancelar, avisar).map_err(|e| Fallo::otro(format!("Se perdió el control de la instalación: {e}")))?;
    let Some(fin) = fin else { return Err(Fallo::Cancelada) };
    // En silencio, NSIS se salta los archivos que no puede escribir y aun así termina con código 0
    let completa = largo(exe) >= APP_SIZE && p.carpeta.join("uninstall.exe").exists();
    match fin.code() {
        Some(0) if completa => Ok(()),
        Some(0) => Err(Fallo::otro("No se pudieron copiar todos los archivos. Puede que el antivirus los haya bloqueado.")),
        c => Err(Fallo::otro(format!("La instalación se detuvo antes de terminar (código {}).", c.unwrap_or(-1)))),
    }
}

/// Espera al NSIS contando lo escrito. `None` si se canceló.
fn vigilar(nsis: &mut Child, tmp: &Path, exe: &Path, cancelar: &AtomicBool, avisar: impl Fn(Avance)) -> io::Result<Option<ExitStatus>> {
    let mut ultimo = None;
    loop {
        let fin = nsis.try_wait()?;
        let copiado = largo(exe).min(APP_SIZE);
        // El temporal con todo descomprimido es, con diferencia, el archivo más grande; desaparece al acabar
        let temporal = fs::read_dir(tmp).into_iter().flatten().flatten().map(|f| largo(&f.path())).max().unwrap_or(0);
        let descomprimido = if copiado > 0 { APP_SIZE } else { temporal.min(APP_SIZE) };
        let ahora = Some(Avance { descomprimido, copiado, total: APP_SIZE });
        if ahora != ultimo {
            avisar(ahora.clone().unwrap());
            ultimo = ahora;
        }
        if fin.is_some() {
            return Ok(fin);
        }
        // Con el ejecutable ya copiado solo quedan milisegundos de registro y accesos: se deja acabar para no cortarlos a medias
        if cancelar.load(SeqCst) && copiado < APP_SIZE {
            nsis.kill()?;
            nsis.wait()?;
            return Ok(None);
        }
        sleep(Duration::from_millis(40));
    }
}

/// Tamaño real de un archivo aunque se esté escribiendo (el del listado de la carpeta va con retraso).
fn largo(f: &Path) -> u64 {
    fs::metadata(f).map_or(0, |m| m.len())
}
