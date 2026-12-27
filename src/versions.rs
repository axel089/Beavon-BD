//! Versiones de la estructura de una base, sin sus datos. Cada una es un archivo con el modelo que lee el comparador.
use crate::{
    compare::{self, arrange, between, Item, Model, Side, Tab},
    db::{Engine, Res},
    ddl::Change,
    store, App, S,
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Head {
    pub id: String,
    pub name: String,
    pub note: String,
    pub auto: bool,
    /// Milisegundos desde 1970.
    pub at: u64,
    pub engine: Engine,
}

#[derive(Deserialize)]
struct Version {
    head: Head,
    model: Model,
}

/// Tabla concreta (esquema, nombre), o la base entera.
type Only = Option<(String, String)>;

/// Cambio resumido: objeto, estado y, si es una tabla cambiada, sus partes.
#[derive(Debug, Serialize)]
pub struct Brief {
    kind: &'static str,
    name: String,
    status: &'static str,
    parts: Vec<(String, String, &'static str)>,
}

#[derive(Debug, Serialize)]
pub struct Entry {
    #[serde(flatten)]
    pub head: Head,
    pub tables: usize,
    /// La tabla del historial está en esta versión.
    pub exists: bool,
    /// Respecto a la versión anterior; `None` en la primera.
    pub changes: Option<Vec<Brief>>,
}

#[derive(Debug, Serialize)]
pub struct Timeline {
    pub list: Vec<Entry>,
    /// Archivos que no se pueden leer.
    pub damaged: Vec<String>,
}

/// Paso de una estructura a otra: diferencias, SQL en su orden y lo que se pierde.
#[derive(Debug, Serialize)]
pub struct Plan {
    pub items: Vec<Item>,
    pub sql: Vec<String>,
    pub lost_tables: Vec<String>,
    pub lost_columns: Vec<String>,
    /// Procedimientos, funciones, eventos y secuencias que desaparecen.
    pub lost_routines: Vec<String>,
    /// Lo que no se compara ni se restaura, y por qué.
    pub notes: Vec<String>,
    #[serde(skip)]
    stmts: Vec<compare::Stmt>,
}

#[derive(Debug, Serialize)]
pub struct Restored {
    pub backup: Option<String>,
    pub statements: usize,
    pub warnings: Vec<String>,
    /// Objetos que siguen sin coincidir con la versión.
    pub left: Vec<String>,
}

/// Carpeta de una base. Las mayúsculas se codifican: Windows no las distingue y PostgreSQL sí.
pub fn folder(file: &Path, conn: &str, db: &str) -> PathBuf {
    let safe: String = db.bytes().map(|b| if b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' { (b as char).to_string() } else { format!("%{b:02x}") }).collect();
    file.with_file_name("versiones").join(conn).join(format!("db-{safe}"))
}

fn path(dir: &Path, id: &str) -> Res<PathBuf> {
    let ok = !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    ok.then(|| dir.join(format!("{id}.json"))).ok_or_else(|| "Versión no válida.".into())
}

#[cfg(test)]
pub fn file(dir: &Path, id: &str) -> PathBuf {
    path(dir, id).unwrap()
}

fn load(dir: &Path, id: &str) -> Res<Version> {
    let p = path(dir, id)?;
    let s = fs::read(&p).map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { "Esa versión ya no existe.".into() } else { format!("No se pudo leer la versión: {e}") })?;
    serde_json::from_slice(&s).map_err(|e| format!("La versión está dañada ({}): {e}", p.display()))
}

fn store(dir: &Path, head: &Head, model: &Model) -> Res<()> {
    #[derive(Serialize)]
    struct Out<'a> {
        head: &'a Head,
        model: &'a Model,
    }
    store::write(&path(dir, &head.id)?, &serde_json::to_vec(&Out { head, model }).unwrap()).map_err(|e| format!("No se pudo guardar la versión: {e}"))
}

/// Identificadores de la más antigua a la más reciente: empiezan por su fecha.
fn ids(dir: &Path) -> Res<Vec<String>> {
    let io = |e: std::io::Error| format!("No se pudieron leer las versiones: {e}");
    let mut out = vec![];
    match fs::read_dir(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        r => {
            for f in r.map_err(io)? {
                let p = f.map_err(io)?.path();
                if p.extension().is_some_and(|x| x == "json") {
                    out.extend(p.file_stem().map(|s| s.to_string_lossy().into_owned()));
                }
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Guarda la estructura. Una automática igual a la última versión no se repite.
/// shortcut: las automáticas no caducan; si alguien acumula miles, añadir un límite.
fn save(dir: &Path, engine: Engine, model: &Model, name: &str, note: &str, auto: bool) -> Res<Option<Head>> {
    let ids = ids(dir)?;
    // Una versión antigua sin rutinas no vale como copia de una base que las tiene
    let covers = |v: &Version| v.model.routines.is_some() || model.routines.as_ref().map_or(true, |f| f.list.is_empty());
    if auto && ids.last().and_then(|id| load(dir, id).ok()).is_some_and(|v| v.head.engine == engine && covers(&v) && between(engine, &v.model, model).items.is_empty()) {
        return Ok(None);
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
    // Aunque el reloj retroceda o haya dos en el mismo milisegundo, la nueva queda la última
    let at = ids.last().and_then(|i| i.split('-').next()?.parse::<u64>().ok()).map_or(now, |l| now.max(l + 1));
    let id = format!("{at:013}-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let head = Head { id, name: name.trim().into(), note: note.trim().into(), auto, at, engine };
    store(dir, &head, model)?;
    Ok(Some(head))
}

/// Lo que falta en una versión recién guardada: rutinas cuyo código no se pudo leer.
fn gaps(m: &Model) -> Vec<String> {
    let Some(f) = &m.routines else { return vec![] };
    let unread = f.list.iter().filter(|r| !r.blocked.is_empty()).map(|r| format!("«{}» no se guardó: {}.", r.title(), r.blocked));
    f.notes.iter().cloned().chain(unread).collect()
}

pub async fn snapshot(dir: &Path, s: &mut Side<'_>, name: &str, note: &str, auto: bool) -> Res<Option<Head>> {
    if name.trim().is_empty() {
        return Err("Falta el nombre de la versión.".into());
    }
    let m = compare::model(s).await?;
    save(dir, s.c.engine(), &m, name, note, auto)
}

/// Diferencias de toda la base o de una tabla, y lo que no se pudo comparar.
fn changes(e: Engine, a: &Model, b: &Model, only: &Only) -> (Vec<Item>, Vec<String>) {
    let s = between(e, a, b);
    (scope(e, a, s.items, only), if only.is_none() { s.notes } else { vec![] })
}

fn find<'a>(e: Engine, m: &'a Model, t: &(String, String)) -> Option<&'a Tab> {
    m.tables.iter().find(|x| x.schema == t.0 && (x.name == t.1 || e == Engine::Sqlite && x.name.eq_ignore_ascii_case(&t.1)))
}

/// Diferencias que dejan `b` como `a`.
fn items(e: Engine, a: &Model, b: &Model, only: &Only) -> Vec<Item> {
    changes(e, a, b, only).0
}

/// Deja solo lo de una tabla: ella, sus triggers con sus funciones y los tipos que necesita.
fn scope(e: Engine, a: &Model, mut all: Vec<Item>, only: &Only) -> Vec<Item> {
    if let Some(t) = only {
        let is = |n: &str| n == t.1 || e == Engine::Sqlite && n.eq_ignore_ascii_case(&t.1);
        let types: Vec<&str> = find(e, a, t).map(|x| x.cols.iter().map(|c| c.base_ty.trim_end_matches("[]")).collect()).unwrap_or_default();
        all.retain(|i| match i.kind {
            "table" => i.schema == t.0 && is(&i.name),
            "trigger" => i.schema == t.0 && is(&i.diffs[0].name),
            "type" => i.status != "drop" && types.contains(&i.name.as_str()),
            // En PostgreSQL cada trigger guarda la función que ejecuta
            "function" => i.status != "drop" && a.triggers.iter().any(|x| x.schema == t.0 && is(&x.table) && x.create.len() > 1 && Some(&x.create[0]) == i.diffs[0].a.as_ref()),
            _ => false,
        });
    }
    all
}

fn brief(i: Item) -> Brief {
    let parts = if i.kind == "table" && i.status == "change" { i.diffs.into_iter().map(|d| (d.kind, d.name, if d.b.is_none() { "add" } else if d.a.is_none() { "drop" } else { "change" })).collect() } else { vec![] };
    Brief { kind: i.kind, name: i.name, status: i.status, parts }
}

/// De la más reciente a la más antigua.
pub fn timeline(dir: &Path, e: Engine, only: &Only) -> Res<Timeline> {
    let mut out = Timeline { list: vec![], damaged: vec![] };
    let mut last: Option<Model> = None;
    for id in ids(dir)? {
        let v = match load(dir, &id) {
            Ok(v) if v.head.engine == e => v,
            Ok(_) => continue, // la conexión cambió de motor
            Err(m) => {
                out.damaged.push(m);
                continue;
            }
        };
        out.list.push(Entry {
            tables: v.model.tables.len(),
            exists: only.as_ref().map_or(true, |t| find(e, &v.model, t).is_some()),
            changes: last.as_ref().map(|l| items(e, &v.model, l, only).into_iter().map(brief).collect()),
            head: v.head,
        });
        last = Some(v.model);
    }
    out.list.reverse();
    Ok(out)
}

/// Restaurar una sola tabla no puede dejar relaciones rotas con las que no se tocan.
fn guard(e: Engine, target: &Model, now: &Model, t: &(String, String)) -> Res<()> {
    let want = find(e, target, t);
    let eq = |a: &str, b: &str| a == b || e != Engine::Postgres && a.eq_ignore_ascii_case(b);
    let points = |x: &Tab, f: &crate::schema::ForeignKey| (if f.ref_schema.is_empty() { x.schema.clone() } else { f.ref_schema.clone() }, f.ref_table.clone());
    let all = "Restaura la base de datos entera para recuperar las dos a la vez.";
    for o in now.tables.iter().filter(|o| !(o.schema == t.0 && eq(&o.name, &t.1))) {
        for f in o.fks.iter().filter(|f| { let p = points(o, f); p.0 == t.0 && eq(&p.1, &t.1) }) {
            let Some(w) = want else {
                return Err(format!("«{}» no existía en esa versión y ahora «{}» apunta a ella. Quita antes esa relación o restaura la base de datos entera.", t.1, o.name));
            };
            for (mine, theirs) in f.columns.iter().zip(&f.ref_columns) {
                let Some(c) = w.cols.iter().find(|c| eq(&c.name, theirs)) else {
                    return Err(format!("«{}» apunta al campo «{theirs}» de «{}», que no existe en esa versión. {all}", o.name, t.1));
                };
                // MySQL confirma cada cambio y aceptaría dejar los dos lados con tipos distintos
                let kind = |ty: &str| (ty.split('(').next().unwrap_or("").to_string(), ty.contains("unsigned"));
                if e == Engine::Mysql && o.cols.iter().find(|x| eq(&x.name, mine)).is_some_and(|x| kind(&x.ty) != kind(&c.ty)) {
                    return Err(format!("El campo «{theirs}» era de tipo {} en esa versión y «{}» apunta a él con otro tipo. {all}", c.ty, o.name));
                }
            }
        }
    }
    let Some(w) = want else { return Ok(()) };
    for f in &w.fks {
        let p = points(w, f);
        // En MySQL el esquema de una relación es otra base, que aquí no se conoce
        if p.0 == t.0 && eq(&p.1, &t.1) || e == Engine::Mysql && !f.ref_schema.is_empty() {
            continue;
        }
        if !find(e, now, &p).is_some_and(|x| f.ref_columns.iter().all(|c| x.cols.iter().any(|y| eq(&y.name, c)))) {
            return Err(format!("En esa versión «{}» apunta a «{}», que ahora no existe o no tiene ese campo. {all}", t.1, p.1));
        }
    }
    Ok(())
}

fn plan(e: Engine, target: &Model, now: &Model, only: &Only) -> Plan {
    let (items, notes) = changes(e, target, now, only);
    let full = |i: &Item| if i.schema.is_empty() || i.schema == "public" { i.name.clone() } else { format!("{}.{}", i.schema, i.name) };
    let tables = items.iter().filter(|i| i.kind == "table");
    let lost_tables = tables.clone().filter(|i| i.status == "drop").map(full).collect();
    // Un tipo más corto puede recortar valores, pero el campo sigue ahí
    let gone = |d: &&compare::Diff| d.loses && d.a.as_ref().is_none_or(|a| a.to_lowercase().contains(" as ("));
    let lost_columns = tables.filter(|i| i.status == "change").flat_map(|i| i.diffs.iter().filter(gone).map(move |d| format!("{}.{}", full(i), d.name))).collect();
    let lost_routines = items.iter().filter(|i| i.status == "drop" && !["table", "view", "trigger", "type"].contains(&i.kind)).map(full).collect();
    let stmts = arrange(items.iter().flat_map(|i| i.stmts.clone()).collect());
    Plan { sql: stmts.iter().map(|s| s.sql.clone()).collect(), items, lost_tables, lost_columns, lost_routines, notes, stmts }
}

/// Estructura guardada, o la actual si no se indica versión.
async fn read(dir: &Path, s: &mut Side<'_>, id: &Option<String>) -> Res<Model> {
    let Some(id) = id else { return compare::model(s).await };
    let v = load(dir, id)?;
    if v.head.engine != s.c.engine() {
        return Err("Esa versión es de otro motor de base de datos.".into());
    }
    Ok(v.model)
}

/// Lo que cambia al pasar de `from` a `to`.
pub async fn between_versions(dir: &Path, s: &mut Side<'_>, from: &Option<String>, to: &Option<String>, only: &Only) -> Res<Plan> {
    let (a, b) = (read(dir, s, to).await?, read(dir, s, from).await?);
    Ok(plan(s.c.engine(), &a, &b, only))
}

/// Plan para dejar la base como en la versión, sin tocar nada.
pub async fn preview(dir: &Path, s: &mut Side<'_>, id: &str, only: &Only) -> Res<Plan> {
    let (want, now) = (read(dir, s, &Some(id.into())).await?, compare::model(s).await?);
    if let Some(t) = only {
        guard(s.c.engine(), &want, &now, t)?;
    }
    Ok(plan(s.c.engine(), &want, &now, only))
}

/// Restaura lo ya revisado: `sql` es el plan que se enseñó y, si la base ha cambiado desde entonces, no se hace nada.
pub async fn restore(dir: &Path, s: &mut Side<'_>, id: &str, only: &Only, sql: &[String], backup: Option<(&Path, &str)>) -> Res<Restored> {
    let e = s.c.engine();
    let v = load(dir, id)?;
    let p = preview(dir, s, id, only).await?;
    if p.sql != sql {
        return Err("La estructura ha cambiado desde que revisaste los cambios. No se ha tocado nada: vuelve a abrir la restauración.".into());
    }
    snapshot(dir, s, &format!("Antes de restaurar «{}»", v.head.name), "", true).await.map_err(|m| format!("No se cambió nada porque no se pudo guardar el estado actual. {m}"))?;
    let backup = match backup {
        Some((d, n)) => Some(compare::copy(s, d, n).await?),
        None => None,
    };
    let touched: Vec<_> = p.items.iter().filter(|i| i.kind == "table").map(|i| (i.schema.clone(), i.name.clone())).collect();
    let (statements, warnings) = compare::apply(s, p.stmts, &touched).await?;
    let now = compare::model(s).await?;
    let left = items(e, &v.model, &now, only).into_iter().map(|i| i.name).collect();
    Ok(Restored { backup, statements, warnings, left })
}

/// Nombre de la versión automática previa a un cambio; `None` si no toca la estructura.
fn reason(ch: &Change) -> Option<String> {
    Some(match ch {
        Change::CreateDb { .. } | Change::Truncate { .. } | Change::ResetAuto { .. } => return None,
        Change::DropDb { name } => format!("Antes de eliminar la base de datos «{name}»"),
        Change::CreateTable { table, .. } => format!("Antes de crear «{}»", table.name),
        Change::RenameTable { table, to } => format!("Antes de renombrar «{}» a «{to}»", table.name),
        Change::DropTable { table, .. } => format!("Antes de eliminar «{}»", table.name),
        Change::AddColumn { table, column } => format!("Antes de añadir el campo «{}» a «{}»", column.name, table.name),
        Change::ChangeColumn { table, old, .. } => format!("Antes de cambiar el campo «{}» de «{}»", old.name, table.name),
        Change::DropColumn { table, name } => format!("Antes de eliminar el campo «{name}» de «{}»", table.name),
        Change::AddIndex { table, name, .. } => format!("Antes de crear el índice «{name}» en «{}»", table.name),
        Change::DropIndex { table, name, .. } => format!("Antes de eliminar el índice «{name}» de «{}»", table.name),
        Change::SetPk { table, .. } => format!("Antes de cambiar la clave primaria de «{}»", table.name),
        Change::AddFk { table, ref_table, .. } => format!("Antes de relacionar «{}» con «{ref_table}»", table.name),
        Change::DropFk { table, name, .. } => format!("Antes de quitar la relación «{name}» de «{}»", table.name),
        Change::DropProgram { program, .. } => format!("Antes de eliminar «{}»", program.name),
        Change::CopyTable { table, .. } => format!("Antes de duplicar «{}»", table.name),
        Change::EditIndex { table, old, .. } => format!("Antes de cambiar el índice «{old}» de «{}»", table.name),
        Change::EditFk { table, old, .. } => format!("Antes de cambiar la relación «{}» de «{}»", old.name, table.name),
    })
}

/// Versión automática. Si falla, el cambio sigue adelante pero la ventana lo avisa.
pub async fn auto(app: &App, win: &tauri::Window, id: &str, db: &str, name: &str) {
    let dir = folder(&app.file, id, db);
    let r: Res<Option<Head>> = async { with!(app, id, db, format!("ver:{db}"), |c| snapshot(&dir, &mut Side { db, c }, name, "", true).await) }.await;
    if let Err(m) = r {
        let _ = tauri::Emitter::emit(win, "version-failed", format!("No se guardó la versión automática «{name}». {m}"));
    }
}

pub async fn before(app: &App, win: &tauri::Window, id: &str, db: &str, ch: &Change) {
    if let Some(name) = reason(ch) {
        auto(app, win, id, if let Change::DropDb { name } = ch { name } else { db }, &name).await;
    }
}

#[tauri::command]
pub async fn versions(app: S<'_>, id: String, db: String, only: Only) -> Res<Timeline> {
    timeline(&folder(&app.file, &id, &db), app.session(&id).await?.cfg.engine, &only)
}

#[tauri::command]
pub async fn version_save(app: S<'_>, id: String, tab: String, db: String, name: String, note: String) -> Res<Vec<String>> {
    let dir = folder(&app.file, &id, &db);
    with!(app, id, db, format!("{tab}:ver"), |c| {
        let h = snapshot(&dir, &mut Side { db: &db, c }, &name, &note, false).await?;
        h.map_or(Ok(vec![]), |h| load(&dir, &h.id).map(|v| gaps(&v.model)))
    })
}

#[tauri::command]
pub async fn version_edit(app: S<'_>, id: String, db: String, version: String, name: String, note: String) -> Res<()> {
    app.session(&id).await?;
    if name.trim().is_empty() {
        return Err("Falta el nombre de la versión.".into());
    }
    let dir = folder(&app.file, &id, &db);
    let v = load(&dir, &version)?;
    store(&dir, &Head { name: name.trim().into(), note: note.trim().into(), ..v.head }, &v.model)
}

#[tauri::command]
pub async fn version_delete(app: S<'_>, id: String, db: String, version: String) -> Res<()> {
    app.session(&id).await?;
    fs::remove_file(path(&folder(&app.file, &id, &db), &version)?).map_err(|e| format!("No se pudo eliminar la versión: {e}"))
}

#[tauri::command]
pub async fn version_compare(app: S<'_>, id: String, tab: String, db: String, from: Option<String>, to: Option<String>, only: Only) -> Res<Plan> {
    let dir = folder(&app.file, &id, &db);
    with!(app, id, db, format!("{tab}:ver"), |c| between_versions(&dir, &mut Side { db: &db, c }, &from, &to, &only).await)
}

#[tauri::command]
pub async fn version_plan(app: S<'_>, id: String, tab: String, db: String, version: String, only: Only) -> Res<Plan> {
    let dir = folder(&app.file, &id, &db);
    with!(app, id, db, format!("{tab}:ver"), |c| preview(&dir, &mut Side { db: &db, c }, &version, &only).await)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn version_restore(app: S<'_>, id: String, tab: String, db: String, version: String, only: Only, sql: Vec<String>, backup: Option<String>) -> Res<Restored> {
    app.writable(&id).await?;
    let dir = folder(&app.file, &id, &db);
    let copies = app.file.with_file_name("copias");
    with!(app, id, db, format!("{tab}:ver"), |c| restore(&dir, &mut Side { db: &db, c }, &version, &only, &sql, backup.as_deref().map(|n| (copies.as_path(), n))).await)
}

/// Bases propias (v_*) en los tres motores; MySQL y PostgreSQL con CASTORSIN_TEST_MYSQL / CASTORSIN_TEST_PG.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{Config, Conn, Ssl};

    async fn open(engine: Engine, port: u16, db: &str) -> Conn {
        let user = if engine == Engine::Mysql { "root" } else { "postgres" };
        let cfg = Config { id: String::new(), name: "t".into(), engine, host: "127.0.0.1".into(), port, user: user.into(), database: db.into(), ssl: Ssl::Prefer, save_password: false, ..Default::default() };
        Conn::open(&cfg, "", "").await.unwrap()
    }
    async fn all(c: &mut Conn, l: &[&str]) {
        for s in l {
            c.exec(s).await.unwrap_or_else(|m| panic!("{s}: {m}"));
        }
    }
    fn port(k: &str) -> Option<u16> {
        std::env::var(k).ok().map(|p| p.parse().unwrap())
    }
    fn tmp(n: &str) -> PathBuf {
        std::env::temp_dir().join(format!("castorsin-v-{n}-{}", uuid::Uuid::new_v4()))
    }
    async fn count(c: &mut Conn, t: &str) -> String {
        c.texts(&format!("select count(*) from {t}")).await.unwrap()[0][0].clone().unwrap()
    }

    /// Guarda, destroza la estructura con `break_all`, compara y restaura una tabla y luego toda la base.
    async fn tour(c: &mut Conn, db: &str, schema: &str, create: &[&str], break_one: &[&str], break_all: &[&str]) {
        let (dir, e) = (tmp(db), c.engine());
        let copies = dir.join("copias");
        let none: Only = None;
        macro_rules! s { () => { &mut Side { db, c: &mut *c } }; }
        all(c, create).await;
        let v1 = snapshot(&dir, s!(), " Inicial ", "nota", false).await.unwrap().unwrap();
        assert_eq!(v1.name, "Inicial");
        assert!(snapshot(&dir, s!(), "auto", "", true).await.unwrap().is_none(), "una automática igual no se repite");
        assert!(snapshot(&dir, s!(), " ", "", false).await.is_err());
        let p = preview(&dir, s!(), &v1.id, &none).await.unwrap();
        assert!(p.items.is_empty() && p.sql.is_empty(), "{:#?}", p.items);

        // Una sola tabla, con «pedido» apuntando a ella y con datos
        all(c, break_one).await;
        let only: Only = Some((schema.into(), "cliente".into()));
        let p = preview(&dir, s!(), &v1.id, &only).await.unwrap();
        assert_eq!((p.lost_tables.len(), p.lost_columns.clone()), (0, vec!["cliente.sobra".to_string()]));
        assert!(p.items.iter().all(|i| i.kind == "type" || i.name == "cliente" || i.name == "tr_c"), "{:#?}", p.items);
        assert!(restore(&dir, s!(), &v1.id, &only, &["otro".into()], None).await.is_err());
        let r = restore(&dir, s!(), &v1.id, &only, &p.sql, Some((&copies, "una"))).await.unwrap_or_else(|m| panic!("{m}\n{:#?}", p.sql));
        assert!(r.left.is_empty() && r.warnings.is_empty(), "{r:?}\n{:#?}", preview(&dir, s!(), &v1.id, &only).await.unwrap().items);
        assert!(fs::metadata(r.backup.unwrap()).unwrap().len() > 100);
        assert_eq!((count(c, "cliente").await, count(c, "pedido").await), ("2".into(), "1".into()));
        assert!(c.exec("insert into pedido(id, cliente_id) values (50, 777)").await.is_err(), "la clave foránea hacia la tabla ya no protege");
        let p = preview(&dir, s!(), &v1.id, &none).await.unwrap();
        assert!(!p.items.is_empty() && p.items.iter().all(|i| i.name == "nota" || i.kind == "type"), "solo debía cambiar cliente: {:#?}", p.items);

        // Toda la base
        all(c, break_all).await;
        let p = preview(&dir, s!(), &v1.id, &none).await.unwrap();
        assert!(p.lost_tables.contains(&"nueva".to_string()), "{:?}", p.lost_tables);
        for k in ["table", "view", "trigger"] {
            assert!(p.items.iter().any(|i| i.kind == k), "{k}");
        }
        // Las relaciones que quedarían rotas al restaurar una sola tabla se rechazan
        let nueva: Only = Some((schema.into(), "nueva".into()));
        let m = preview(&dir, s!(), &v1.id, &nueva).await.unwrap_err();
        assert!(m.contains("nota"), "{m}");
        let v2 = snapshot(&dir, s!(), "Rota", "", false).await.unwrap().unwrap();
        let r = restore(&dir, s!(), &v1.id, &none, &p.sql, None).await.unwrap_or_else(|m| panic!("{m}\n{:#?}", p.sql));
        assert!(r.left.is_empty(), "{r:?}\n{:#?}", preview(&dir, s!(), &v1.id, &none).await.unwrap().items);
        assert_eq!(count(c, "cliente").await, "2");
        // Y vuelta a la rota: el viaje inverso también es exacto
        let p = preview(&dir, s!(), &v2.id, &none).await.unwrap();
        let r = restore(&dir, s!(), &v2.id, &none, &p.sql, None).await.unwrap_or_else(|m| panic!("{m}\n{:#?}", p.sql));
        assert!(r.left.is_empty(), "{r:?}\n{:#?}", preview(&dir, s!(), &v2.id, &none).await.unwrap().items);

        // Entre versiones, sin leer la base: ida y vuelta son simétricas
        let (a, b) = (Some(v1.id.clone()), Some(v2.id.clone()));
        let go = between_versions(&dir, s!(), &a, &b, &none).await.unwrap();
        let back = between_versions(&dir, s!(), &b, &a, &none).await.unwrap();
        assert_eq!(go.items.iter().filter(|i| i.status == "add").count(), back.items.iter().filter(|i| i.status == "drop").count());

        let t = timeline(&dir, e, &none).unwrap();
        // Restaurar «Inicial» partía de «Rota», ya guardada, así que no se repite
        assert_eq!(t.list.iter().map(|x| x.head.auto).collect::<Vec<_>>(), [true, false, true, false], "{:?}", t.list);
        assert!(t.list[3].changes.is_none() && !t.list[2].changes.as_ref().unwrap().is_empty());
        assert!(timeline(&dir, e, &nueva).unwrap().list.last().is_some_and(|x| !x.exists));
        fs::write(dir.join("0-x.json"), "{").unwrap();
        assert_eq!(timeline(&dir, e, &none).unwrap().damaged.len(), 1);
        assert!(load(&dir, "../x").is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn versions_sqlite() {
        let f = tmp("db");
        fs::File::create(&f).unwrap();
        let mut c = open(Engine::Sqlite, 0, f.to_str().unwrap()).await;
        tour(&mut c, "main", "", &[
            "create table cliente(id integer primary key autoincrement, nombre text not null default 'x' check(nombre <> ''), correo text unique, zona text collate nocase)",
            "create index ix_z on cliente(zona, nombre)",
            "create table pedido(id integer primary key, cliente_id int not null references cliente(id) on delete cascade)",
            "create table nota(a int, b int, primary key(a, b)) without rowid",
            "create view v as select id, correo from cliente", "create view v2 as select id from v",
            "create trigger tr_c after insert on cliente begin update cliente set zona = 'n' where id = new.id; end",
            "create trigger tr_p after insert on pedido begin select 1; end",
            "insert into cliente(id, nombre, correo) values (1,'Ana','a'),(2,'Luis','b')", "insert into pedido values (1,1)",
        ], &[
            "drop index ix_z", "drop trigger tr_c", "alter table cliente add column sobra text default 's'", "alter table cliente drop column zona", "alter table nota add column extra int",
        ], &[
            "drop view v2", "drop view v", "create view v as select id from cliente", "drop trigger tr_p", "create trigger otro after delete on pedido begin select 1; end",
            "create table nueva(id integer primary key)", "drop table nota", "create table nota(a int primary key, n int references nueva(id))", "drop index ix_z", "alter table cliente add column mas int",
        ]).await;
        drop(c);
        let _ = fs::remove_file(f); // Windows tarda en soltar el archivo
    }

    #[tokio::test]
    async fn versions_mysql() {
        let Some(p) = port("CASTORSIN_TEST_MYSQL") else { return };
        all(&mut open(Engine::Mysql, p, "").await, &["drop database if exists v_vers", "create database v_vers"]).await;
        let mut c = open(Engine::Mysql, p, "v_vers").await;
        tour(&mut c, "v_vers", "", &[
            "create table cliente(id int primary key auto_increment, nombre varchar(60) not null comment 'el \\'n\\'', correo varchar(80) unique, zona varchar(9) default 'n', constraint ck check (zona <> 'z')) comment='c'",
            "create index ix_z on cliente(zona, nombre)",
            "create table pedido(id int primary key, cliente_id int not null, constraint fk_p foreign key (cliente_id) references cliente(id) on delete cascade)",
            "create table nota(a int, b int, primary key(a, b))",
            "create view v as select id, correo from cliente", "create view a_v2 as select id from v",
            "create trigger tr_c before insert on cliente for each row set new.zona = 'n'",
            "create trigger tr_p after insert on pedido for each row update cliente set zona = 'p' where id = new.cliente_id",
            "insert into cliente(id, nombre, correo) values (1,'Ana','a'),(2,'Luis','b')", "insert into pedido values (1,1)",
        ], &[
            "drop index ix_z on cliente", "drop trigger tr_c", "alter table cliente drop check ck, drop column zona, add column sobra text, modify nombre varchar(90) null, drop primary key, add primary key(id, correo), add unique uq (id)", "alter table nota add column extra int",
        ], &[
            "drop view a_v2", "create or replace view v as select id from cliente", "drop trigger tr_p", "create trigger otro after delete on pedido for each row set @x = 1",
            "create table nueva(id int primary key)", "drop table nota", "create table nota(a int primary key, n int, constraint fk_n foreign key (n) references nueva(id))",
            "alter table pedido drop foreign key fk_p", "alter table cliente modify id bigint auto_increment", "alter table pedido modify cliente_id bigint, add constraint fk_p foreign key (cliente_id) references cliente(id)",
        ]).await;
    }

    #[tokio::test]
    async fn versions_postgres() {
        let Some(p) = port("CASTORSIN_TEST_PG") else { return };
        all(&mut open(Engine::Postgres, p, "").await, &["drop database if exists v_vers with (force)", "create database v_vers"]).await;
        let mut c = open(Engine::Postgres, p, "v_vers").await;
        tour(&mut c, "v_vers", "public", &[
            "create type animo as enum ('feliz','triste')", "create schema otro",
            "create table cliente(id serial primary key, nombre varchar(60) not null, correo text constraint uq unique, zona varchar(9) default 'n' check (zona <> 'z'), e animo default 'feliz', doble int generated always as (id * 2) stored)",
            "comment on column cliente.nombre is 'it''s'", "create index ix_z on cliente(lower(zona))",
            "create table pedido(id int primary key, cliente_id int not null constraint fk_p references cliente(id) on delete cascade)",
            "create table otro.ficha(id int generated always as identity primary key, c int constraint fk_f references cliente(id))",
            "create table nota(a int, b int, primary key(a, b))",
            "create view v as select id, correo from cliente", "create view a_v2 as select id from v",
            "create materialized view m as select id, nombre from cliente", "create unique index ix_m on m(id)",
            "create function f() returns trigger language plpgsql as $$ begin return new; end $$",
            "create trigger tr_c before insert on cliente for each row execute function f()", "create trigger tr_p after insert on pedido for each row execute function f()",
            "insert into cliente(nombre, correo) values ('Ana','a'),('Luis','b')", "insert into pedido values (1,1)",
        ], &[
            // El cambio de clave primaria obliga a rehacer las relaciones de «pedido» y «otro.ficha»
            "drop index ix_z", "drop trigger tr_c on cliente", "alter table cliente drop column e, drop column zona, add column sobra text, alter nombre drop not null", "drop type animo",
            "alter table cliente add constraint temp unique (id)", "alter table pedido drop constraint fk_p", "alter table otro.ficha drop constraint fk_f", "alter table cliente drop constraint cliente_pkey, add primary key (id, correo)",
            "alter table pedido add constraint fk_p foreign key (cliente_id) references cliente(id) on delete cascade", "alter table otro.ficha add constraint fk_f foreign key (c) references cliente(id)", "alter table nota add column extra int",
        ], &[
            "drop view a_v2", "drop view v", "drop materialized view m", "alter table cliente drop column doble, alter id type bigint", "create view v as select id from cliente", "drop trigger tr_p on pedido", "create trigger otro after delete on pedido for each row execute function f()",
            "alter type animo rename to humor", "create table nueva(id int primary key)", "drop table nota", "create table nota(a int primary key, n int references nueva(id))",
            "drop table otro.ficha",
        ]).await;
    }
}
