//! Proyectos: archivos `.beavon` con bases de varias conexiones.
//! Un archivo puede venir de otra persona: aquí solo se lee y se compara con las conexiones guardadas, nunca se conecta ni se usan contraseñas.
use crate::{
    db::{Config, Engine, Res},
    store, App, S,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};
use tauri::Manager;

const VERSION: u64 = 1;
const MAX_BYTES: u64 = 1 << 20;
const MAX_ITEMS: usize = 1000;
const MAX_NAME: usize = 100;
const MAX_TEXT: usize = 1000;

/// Una base del proyecto y lo justo para reconocer su conexión en otro equipo.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Item {
    /// Conexión guardada de la que salió.
    id: String,
    /// Base de datos, o ruta del archivo en SQLite.
    db: String,
    /// Nombre de la conexión.
    name: String,
    engine: Engine,
    #[serde(default)]
    host: String,
    #[serde(default)]
    port: u16,
    #[serde(default)]
    user: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Project {
    version: u64,
    name: String,
    databases: Vec<Item>,
}

#[derive(Serialize)]
struct Found {
    #[serde(flatten)]
    item: Item,
    /// Conexión guardada que le corresponde; sin ella la base queda pendiente.
    conn: Option<String>,
}

#[derive(Serialize)]
pub struct Opened {
    path: PathBuf,
    name: String,
    databases: Vec<Found>,
}

#[derive(Serialize)]
pub struct Known {
    path: PathBuf,
    name: String,
    pinned: bool,
    error: Option<String>,
}

impl Item {
    fn of(c: &Config, db: &str) -> Item {
        let lite = c.engine == Engine::Sqlite;
        let net = |s: &str| if lite { String::new() } else { s.to_string() };
        Item {
            id: c.id.clone(),
            db: if lite { c.database.clone() } else { db.into() },
            name: c.name.clone(),
            engine: c.engine,
            host: net(&c.host),
            port: if lite { 0 } else { c.port },
            user: net(&c.user),
        }
    }

    fn same_server(&self, c: &Config) -> bool {
        self.engine == c.engine
            && if c.engine == Engine::Sqlite { self.db == c.database } else { self.host.eq_ignore_ascii_case(&c.host) && self.port == c.port && self.user == c.user }
    }

    /// El `id` solo desempata: nunca basta por sí mismo, o un archivo ajeno llevaría a otro servidor.
    fn find<'a>(&self, conns: &'a [Config]) -> Option<&'a Config> {
        let mut same = conns.iter().filter(|c| self.same_server(c));
        let first = same.clone().find(|c| c.id == self.id);
        first.or_else(|| same.next().filter(|_| same.next().is_none()))
    }
}

pub fn is_file(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("beavon"))
}

fn parse(data: &[u8]) -> Res<Project> {
    let bad = |e: String| format!("El archivo del proyecto no es válido: {e}");
    let v: serde_json::Value = serde_json::from_slice(data).map_err(|e| bad(e.to_string()))?;
    match v["version"].as_u64() {
        Some(VERSION) => {}
        Some(n) if n > VERSION => return Err("El proyecto se guardó con una versión más nueva de Beavon. Actualiza la aplicación para abrirlo.".into()),
        _ => return Err(bad("no indica una versión conocida.".into())),
    }
    let p: Project = serde_json::from_value(v).map_err(|e| bad(e.to_string()))?;
    p.check().map_err(bad)?;
    Ok(p)
}

impl Project {
    fn check(&self) -> Res<()> {
        let odd = |s: &str, max: usize| s.chars().count() > max || s.chars().any(char::is_control);
        if self.name.trim().is_empty() || odd(&self.name, MAX_NAME) {
            return Err(format!("el nombre del proyecto debe tener entre 1 y {MAX_NAME} letras."));
        }
        if self.databases.len() > MAX_ITEMS {
            return Err(format!("tiene más de {MAX_ITEMS} bases de datos."));
        }
        match self.databases.iter().position(|i| i.db.is_empty() || [&i.id, &i.db, &i.name, &i.host, &i.user].iter().any(|s| odd(s, MAX_TEXT))) {
            Some(n) => Err(format!("la base de datos número {} tiene datos incorrectos.", n + 1)),
            None => Ok(()),
        }
    }

    fn edit(&mut self, conns: &[Config], name: Option<String>, add: &[(String, String)], remove: &[Item]) -> Res<()> {
        if let Some(n) = name {
            self.name = n.trim().into();
        }
        self.databases.retain(|i| !remove.contains(i));
        for (id, db) in add {
            let c = conns.iter().find(|c| c.id == *id).ok_or("Esa conexión ya no existe.")?;
            let new = Item::of(c, db);
            if !self.databases.iter().any(|i| i.db == new.db && i.find(conns).is_some_and(|x| x.id == c.id)) {
                self.databases.push(new);
            }
        }
        self.check().map_err(|e| format!("No se puede guardar el proyecto: {e}"))
    }

    fn resolve(self, path: PathBuf, conns: &[Config]) -> Opened {
        let databases = self.databases.into_iter().map(|item| Found { conn: item.find(conns).map(|c| c.id.clone()), item }).collect();
        Opened { path, name: self.name, databases }
    }
}

fn read(path: &Path) -> Res<Project> {
    if !is_file(path) {
        return Err("Los proyectos son archivos .beavon.".into());
    }
    let fail = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::NotFound => format!("No se encuentra el proyecto {}.", path.display()),
        _ => format!("No se pudo leer el proyecto {}: {e}", path.display()),
    };
    let mut data = vec![];
    File::open(path).map_err(fail)?.take(MAX_BYTES + 1).read_to_end(&mut data).map_err(fail)?;
    if data.len() as u64 > MAX_BYTES {
        return Err("El archivo es demasiado grande para ser un proyecto de Beavon.".into());
    }
    parse(&data)
}

fn write(path: &Path, p: &Project) -> Res<()> {
    if !is_file(path) {
        return Err("El proyecto debe guardarse como archivo .beavon.".into());
    }
    store::write(path, serde_json::to_string_pretty(p).unwrap().as_bytes()).map_err(|e| format!("No se pudo guardar el proyecto en {}: {e}", path.display()))
}

fn known_file(app: &App) -> PathBuf {
    app.file.with_file_name("projects.json")
}

fn known(app: &App) -> Res<Vec<PathBuf>> {
    match std::fs::read(known_file(app)) {
        Ok(b) => serde_json::from_slice(&b).map_err(|e| format!("La lista de proyectos está dañada ({}): {e}", known_file(app).display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(format!("No se pudo leer la lista de proyectos: {e}")),
    }
}

/// Los proyectos en el clic derecho de la barra de tareas. No salen los que no se pueden leer.
pub fn taskbar(app: &App) {
    #[cfg(windows)]
    if let Some(id) = &app.bar {
        let (l, pins) = (sorted(app).unwrap_or_default(), pinned(app));
        crate::window::taskbar(id.clone(), move || l.into_iter().filter_map(|p| read(&p).ok().map(|x| { let pin = has(&pins, &p); (p, x.name, pin) })).collect());
    }
}

fn pinned_file(app: &App) -> PathBuf {
    app.file.with_file_name("pinned.json")
}

fn pinned(app: &App) -> Vec<PathBuf> {
    std::fs::read(pinned_file(app)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn has(l: &[PathBuf], path: &Path) -> bool {
    l.iter().any(|p| same(p, path))
}

/// Los conocidos, con los fijados primero y, dentro de cada grupo, el último abierto primero.
fn sorted(app: &App) -> Res<Vec<PathBuf>> {
    let (mut l, pins) = (known(app)?, pinned(app));
    l.sort_by_key(|p| !has(&pins, p));
    Ok(l)
}

fn pin(app: &App, path: &Path, on: bool) -> Res<()> {
    let mut l = pinned(app);
    l.retain(|p| !same(p, path));
    if on {
        l.push(path.into());
    }
    store::write(&pinned_file(app), serde_json::to_string_pretty(&l).unwrap().as_bytes()).map_err(|e| format!("No se pudo guardar qué proyectos están fijados: {e}"))
}

#[tauri::command]
pub async fn project_pin(app: S<'_>, path: PathBuf, on: bool) -> Res<()> {
    let _g = app.saving.lock().await;
    pin(&app, &path, on)?;
    taskbar(&app);
    Ok(())
}

fn save_known(app: &App, l: &[PathBuf]) -> Res<()> {
    store::write(&known_file(app), serde_json::to_string_pretty(l).unwrap().as_bytes()).map_err(|e| format!("No se pudo guardar la lista de proyectos: {e}"))
}

/// Windows no distingue mayúsculas en las rutas.
fn same(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

/// Lo pone el primero de la lista.
fn remember(app: &App, path: &Path) -> Res<()> {
    let mut l = known(app)?;
    if l.first().is_some_and(|p| same(p, path)) {
        return Ok(());
    }
    l.retain(|p| !same(p, path));
    l.insert(0, path.into());
    save_known(app, &l)
}

#[tauri::command(async)]
pub fn projects(app: S) -> Res<Vec<Known>> {
    let stem = |p: &Path| p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let pins = pinned(&app);
    Ok(sorted(&app)?
        .into_iter()
        .map(|p| (has(&pins, &p), p))
        .map(|(pinned, path)| match read(&path) {
            Ok(p) => Known { path, name: p.name, pinned, error: None },
            Err(e) => Known { name: stem(&path), path, pinned, error: Some(e) },
        })
        .collect())
}

#[tauri::command]
pub async fn project_open(app: S<'_>, path: PathBuf) -> Res<Opened> {
    let _g = app.saving.lock().await;
    let p = read(&path)?;
    let conns = store::load(&app.file)?;
    remember(&app, &path)?;
    taskbar(&app);
    Ok(p.resolve(path, &conns))
}

/// `add`: conexión y base.
#[tauri::command]
pub async fn project_create(app: S<'_>, path: PathBuf, name: String, add: Vec<(String, String)>) -> Res<Opened> {
    let _g = app.saving.lock().await;
    let conns = store::load(&app.file)?;
    let mut p = Project { version: VERSION, name: String::new(), databases: vec![] };
    p.edit(&conns, Some(name), &add, &[])?;
    write(&path, &p)?;
    remember(&app, &path)?;
    taskbar(&app);
    Ok(p.resolve(path, &conns))
}

/// Cambia lo que haya ahora en el archivo, que otra persona o programa pudo tocar desde que se abrió.
#[tauri::command]
pub async fn project_edit(app: S<'_>, path: PathBuf, name: Option<String>, add: Vec<(String, String)>, remove: Vec<Item>) -> Res<Opened> {
    let _g = app.saving.lock().await;
    let conns = store::load(&app.file)?;
    let mut p = read(&path)?;
    p.edit(&conns, name, &add, &remove)?;
    write(&path, &p)?;
    taskbar(&app);
    Ok(p.resolve(path, &conns))
}

/// Lo quita de la lista; el archivo se queda donde está.
#[tauri::command]
pub async fn project_forget(app: S<'_>, path: PathBuf) -> Res<()> {
    let _g = app.saving.lock().await;
    let mut l = known(&app)?;
    l.retain(|p| !same(p, &path));
    save_known(&app, &l)?;
    if has(&pinned(&app), &path) {
        pin(&app, &path, false)?;
    }
    taskbar(&app);
    Ok(())
}

#[tauri::command(async)]
pub fn project_shortcut(app: tauri::AppHandle, path: PathBuf) -> Res<PathBuf> {
    let name = read(&path)?.name;
    let desktop = app.path().desktop_dir().map_err(|e| format!("No se encuentra el escritorio: {e}"))?;
    let exe = std::env::current_exe().map_err(|e| format!("No se encuentra la aplicación: {e}"))?;
    shortcut(&desktop, &name, &exe, &path)
}

/// Crea en `dir` un acceso directo que abre `file` con `exe`, o devuelve el que ya hubiera.
#[cfg(windows)]
fn shortcut(dir: &Path, name: &str, exe: &Path, file: &Path) -> Res<PathBuf> {
    use windows::{
        core::{Interface, Result, HSTRING},
        Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED},
        Win32::UI::Shell::{IShellLinkW, ShellLink},
    };
    let base: String = name.chars().map(|c| if r#"\/:*?"<>|"#.contains(c) { '_' } else { c }).collect();
    let base = base.trim_end_matches(['.', ' ']);
    let args = format!("\"{}\"", file.display());
    let make = || -> Result<PathBuf> {
        for n in 1.. {
            let lnk = dir.join(if n == 1 { format!("{base}.lnk") } else { format!("{base} ({n}).lnk") });
            if lnk.exists() {
                // Uno que no se puede leer cuenta como ajeno
                if read_shortcut(&lnk).is_ok_and(|(e, a)| same(&e, exe) && a == args) {
                    return Ok(lnk);
                }
                continue;
            }
            // Sin icono propio, Windows usa el del programa de destino
            unsafe {
                let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
                link.SetPath(&HSTRING::from(exe))?;
                link.SetArguments(&HSTRING::from(&args))?;
                link.cast::<IPersistFile>()?.Save(&HSTRING::from(lnk.as_path()), true)?;
            }
            return Ok(lnk);
        }
        unreachable!()
    };
    // Hilo propio: COM se inicia por hilo y los de tokio son compartidos
    let r = std::thread::scope(|s| {
        s.spawn(|| unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
            let r = make();
            CoUninitialize();
            r
        })
        .join()
        .unwrap()
    });
    r.map_err(|e| format!("No se pudo crear el acceso directo: {e}"))
}

#[cfg(not(windows))]
fn shortcut(_: &Path, _: &str, _: &Path, _: &Path) -> Res<PathBuf> {
    Err("Los accesos directos solo se crean en Windows.".into())
}

/// Programa y argumentos de un acceso directo. Necesita COM iniciado en el hilo.
#[cfg(windows)]
fn read_shortcut(lnk: &Path) -> windows::core::Result<(PathBuf, String)> {
    use windows::{
        core::{Interface, HSTRING},
        Win32::System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ},
        Win32::UI::Shell::{IShellLinkW, ShellLink, SLGP_RAWPATH},
    };
    let text = |b: &[u16]| String::from_utf16_lossy(&b[..b.iter().position(|c| *c == 0).unwrap_or(b.len())]);
    let (mut exe, mut args) = ([0u16; 1024], [0u16; 2048]);
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.cast::<IPersistFile>()?.Load(&HSTRING::from(lnk), STGM_READ)?;
        link.GetPath(&mut exe, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)?;
        link.GetArguments(&mut args)?;
    }
    Ok((text(&exe).into(), text(&args)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn(id: &str, host: &str) -> Config {
        Config { id: id.into(), name: "Tienda".into(), engine: Engine::Postgres, host: host.into(), port: 5432, user: "ana".into(), database: "inicial".into(), save_password: true, ..Default::default() }
    }

    fn temp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("beavon proyecto {}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn ida_y_vuelta_sin_secretos() {
        let d = temp();
        let mut a = conn("a", "db.local");
        a.ssl_key = "C:\\claves\\cliente.key".into();
        a.ssh = Some(serde_json::from_value(serde_json::json!({ "host": "salto", "port": 22, "user": "root", "key": "C:\\claves\\id_rsa" })).unwrap());
        let lite = Config { id: "b".into(), name: "Notas".into(), engine: Engine::Sqlite, host: "localhost".into(), port: 3306, user: "root".into(), database: "C:\\datos\\notas.db".into(), ..Default::default() };
        let conns = [a, lite];
        let mut p = Project { version: VERSION, name: String::new(), databases: vec![] };
        let add = [("a".to_string(), "ventas".to_string()), ("b".into(), "main".into()), ("a".into(), "ventas".into())];
        p.edit(&conns, Some(" Año nuevo ".into()), &add, &[]).unwrap();
        let f = d.join("x.beavon");
        write(&f, &p).unwrap();
        assert_eq!(read(&f).unwrap(), p);
        assert_eq!((p.name.as_str(), p.databases.len()), ("Año nuevo", 2));
        // Solo estos campos salen de la conexión
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap();
        assert_eq!(v["databases"][0], serde_json::json!({ "id": "a", "db": "ventas", "name": "Tienda", "engine": "postgres", "host": "db.local", "port": 5432, "user": "ana" }));
        assert_eq!(v["databases"][1], serde_json::json!({ "id": "b", "db": "C:\\datos\\notas.db", "name": "Notas", "engine": "sqlite", "host": "", "port": 0, "user": "" }));
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1); // sin temporales

        let gone = p.databases[0].clone();
        p.edit(&conns, None, &[], &[gone]).unwrap();
        assert_eq!(p.databases.len(), 1);
        assert!(p.edit(&conns, Some("  ".into()), &[], &[]).is_err());
        assert!(write(&d.join("x.json"), &p).is_err());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn rechaza_archivos_malos() {
        let item = r#"{"id":"a","db":"x","name":"n","engine":"mysql","host":"h","port":1,"user":"u"}"#;
        let file = |v: &str, name: &str, dbs: &str| format!(r#"{{"version":{v},"name":"{name}","databases":[{dbs}]}}"#);
        assert!(parse(file("1", "ok", item).as_bytes()).is_ok());
        assert!(parse(file("2", "ok", item).as_bytes()).unwrap_err().contains("más nueva"));
        for bad in [
            "", "[]", "null", "{", r#"{"version":1}"#,
            &file("0", "ok", ""), &file("\"1\"", "ok", ""), &file("-1", "ok", ""), &file("1", "", ""), &file("1", "a\\nb", ""), &file("1", &"a".repeat(MAX_NAME + 1), ""),
            &file("1", "ok", &item.replace("mysql", "oracle")), &file("1", "ok", &item.replace(":1,", ":70000,")), &file("1", "ok", &item.replace("\"x\"", "\"\"")),
            &file("1", "ok", &item.replace("\"h\"", "\"h\\u0000\"")), &file("1", "ok", &item.replace("\"u\"", "7")), &file("1", "ok", &vec![item; MAX_ITEMS + 1].join(",")),
        ] {
            assert!(parse(bad.as_bytes()).unwrap_err().contains("no es válido"), "{bad:.80}");
        }
        let d = temp();
        let f = d.join("grande.beavon");
        std::fs::write(&f, file("1", "ok", "") + &" ".repeat(MAX_BYTES as usize)).unwrap();
        assert!(read(&f).unwrap_err().contains("demasiado grande"));
        assert!(read(&d.join("no.beavon")).unwrap_err().contains("No se encuentra"));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn solo_vale_una_conexion_al_mismo_servidor() {
        let i = Item::of(&conn("a", "db.local"), "ventas");
        let id = |l: &[Config]| i.find(l).map(|c| c.id.clone());
        assert_eq!(id(&[conn("b", "db.local"), conn("a", "DB.local")]).as_deref(), Some("a"));
        // Mismo id, pero otro host, puerto, usuario o motor
        assert_eq!(id(&[conn("a", "malo.example")]), None);
        assert_eq!(id(&[Config { port: 5433, ..conn("a", "db.local") }]), None);
        assert_eq!(id(&[Config { user: "eva".into(), ..conn("a", "db.local") }]), None);
        assert_eq!(id(&[Config { engine: Engine::Mysql, ..conn("a", "db.local") }]), None);
        // En otro equipo el id cambia; con dos iguales no se adivina
        assert_eq!(id(&[conn("a", "malo.example"), conn("z", "db.local")]).as_deref(), Some("z"));
        assert_eq!(id(&[conn("y", "db.local"), conn("z", "db.local")]), None);
    }

    #[test]
    fn windows_abre_proyectos_y_sql() {
        let d = temp();
        for f in ["mi tienda.BEAVON", "a.sql", "otro.exe"] {
            std::fs::write(d.join(f), "").unwrap();
        }
        let args = ["beavon.exe", "mi tienda.BEAVON", "a.sql", "otro.exe", "no existe.beavon"].map(String::from);
        assert_eq!(crate::sql_args(args.into_iter(), &d), [d.join("mi tienda.BEAVON"), d.join("a.sql")]);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn acceso_directo() {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        let d = temp();
        let exe = std::env::current_exe().unwrap();
        let (one, two) = (d.join("Año d'Axel & 100% $x.beavon"), d.join("otro.beavon"));
        let name = "Año d'Axel: ventas/compras";
        let a = shortcut(&d, name, &exe, &one).unwrap();
        assert_eq!(a, d.join("Año d'Axel_ ventas_compras.lnk"));
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
        assert_eq!(read_shortcut(&a).unwrap(), (exe.clone(), format!("\"{}\"", one.display())));
        // El propio se reutiliza y el ajeno no se toca
        assert_eq!(shortcut(&d, name, &exe, &one).unwrap(), a);
        let b = shortcut(&d, name, &exe, &two).unwrap();
        assert_eq!(b, d.join("Año d'Axel_ ventas_compras (2).lnk"));
        assert!(read_shortcut(&a).unwrap().1.contains("d'Axel"));
        std::fs::write(d.join("roto.lnk"), "ajeno").unwrap();
        assert_eq!(shortcut(&d, "roto", &exe, &one).unwrap(), d.join("roto (2).lnk"));
        assert_eq!(std::fs::read(d.join("roto.lnk")).unwrap(), b"ajeno");
        // Con nombre raro no sale de la carpeta
        assert_eq!(shortcut(&d, "..\\..\\x", &exe, &one).unwrap().parent().unwrap(), d);
        std::fs::remove_dir_all(d).unwrap();
    }
}
