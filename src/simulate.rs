//! Simulaciones: ejecuta SQL en una copia temporal de la base y enseña cómo quedaría la real.
//!
//! La base original solo se abre con una sesión de solo lectura, que impone también el servidor. Lo que se ejecuta va por
//! otra conexión, a la copia, y antes pasa por `sandbox`, que rechaza lo que podría alcanzar algo más.
//! Solo `apply_now` escribe en la base real, y solo si la persona lo pide.
use crate::{
    compare::{self, Item, Model, RowDiff, Side, Stmt, Tab},
    db::{col, Config, Conn, Engine, Ev, Res, ResultSet, Session},
    ddl::{ident, lit, qualified},
    io::{self, dump_lit},
    sandbox::{self, Env, Kind},
    schema::{self, TableRef},
    split, store, versions, App, S,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tauri::State;
use tokio::sync::Mutex;

type Name = (String, String);
type Say<'a> = &'a (dyn Fn(String) + Send + Sync);

const PREFIX: &str = "beavon_sim_";

/// Copia temporal creada por esta instalación. Se anota antes de crearla y se olvida cuando ya no existe.
#[derive(Clone, Serialize, Deserialize)]
struct Reg {
    conn: String,
    engine: Engine,
    /// Servidor en el que está: si la conexión cambia de servidor, no se toca nada.
    server: String,
    /// Nombre de la base o ruta del archivo.
    name: String,
}

#[derive(Default)]
pub struct Sims {
    list: Mutex<HashMap<String, Arc<Live>>>,
    /// Copias en uso por este proceso; las demás del registro son restos de un cierre inesperado.
    /// shortcut: dos procesos con la misma carpeta de datos se borrarían las copias; las ventanas de la app son de un solo proceso.
    mine: std::sync::Mutex<HashSet<String>>,
}

struct Live {
    tab: String,
    /// Original, de solo lectura.
    src: Arc<Session>,
    /// Servidor de la copia.
    dst: Arc<Session>,
    /// La copia, de solo lectura, para comparar sin tocar la conexión en la que ejecuta la persona.
    see: Arc<Session>,
    conn: String,
    db: String,
    stop: AtomicBool,
    sim: Mutex<Option<Sim>>,
}

/// Sentencia que funcionó en la copia y se repetirá al aplicar.
struct Done {
    sql: String,
    kind: Kind,
    affected: u64,
}

struct Sim {
    regs: Vec<Reg>,
    copy: String,
    /// Muestra: segunda copia, con la que comparar. En los demás casos se compara con el original.
    before: Option<String>,
    /// Nombres de todas las tablas del original, en minúsculas.
    all: HashSet<String>,
    start: Model,
    original: Model,
    sums: HashMap<Name, String>,
    src_sums: HashMap<Name, String>,
    /// Ajustes con los que se ejecuta cada sentencia, los mismos en la copia y al aplicar.
    reset: Vec<String>,
    notes: Vec<String>,
    done: Vec<Done>,
    /// Una sentencia falló dejando parte de sus cambios: repetir las demás no daría este resultado.
    broken: bool,
}

/// Ejecuta `$body` con la conexión `$key` de la simulación.
macro_rules! at {
    ($l:expr, $ses:expr, $key:expr, $db:expr, |$c:ident| $body:expr) => {{
        let slot = $ses.slot(&format!("sim:{}:{}", $l.tab, $key)).await;
        let mut g = $ses.ready(&slot, $db).await?;
        let $c: &mut Conn = &mut g.as_mut().unwrap().0;
        $body
    }};
}

const WAIT: &str = "La simulación todavía se está preparando.";

impl Live {
    fn on(&self) -> Res<()> {
        if self.stop.load(Ordering::Relaxed) { Err("Se detuvo la simulación. La base de datos real no se ha tocado.".into()) } else { Ok(()) }
    }
}

impl Sims {
    async fn get(&self, tab: &str) -> Res<Arc<Live>> {
        self.list.lock().await.get(tab).cloned().ok_or_else(|| "La simulación ya no existe. Empieza otra.".into())
    }
}

/// Tablas de la copia, para que el asistente vea lo que ya se cambió en ella; `None` si la pestaña no es una simulación.
pub async fn tables(sims: &Sims, tab: &str) -> Res<Option<(Engine, Vec<schema::Table>)>> {
    let Ok(l) = sims.get(tab).await else { return Ok(None) };
    let copy = l.sim.lock().await.as_ref().map(|s| s.copy.clone()).ok_or(WAIT)?;
    let e = l.see.cfg.engine;
    let name = here(e, &copy);
    Ok(Some((e, at!(l, l.see, "ai", name, |c| schema::tables(c, name).await)?)))
}

fn id_of(t: &Tab) -> Name {
    (t.schema.clone(), t.name.clone())
}
fn cell(r: &[Option<String>], i: usize) -> String {
    r[i].clone().unwrap_or_default()
}
fn here(e: Engine, name: &str) -> &str {
    if e == Engine::Sqlite { "main" } else { name }
}

// ---------------------------------------------------------------- registro y borrado de copias

fn registry(app: &App) -> PathBuf {
    app.file.with_file_name("simulaciones.json")
}
fn folder(app: &App) -> PathBuf {
    app.file.with_file_name("simulaciones")
}

fn regs(app: &App) -> Res<Vec<Reg>> {
    match fs::read_to_string(registry(app)) {
        Ok(s) => serde_json::from_str(&s).map_err(|e| format!("El registro de simulaciones está dañado ({}): {e}", registry(app).display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(format!("No se pudo leer el registro de simulaciones: {e}")),
    }
}

/// Cambia el registro. `mine` hace también de cerrojo.
fn note(app: &App, sims: &Sims, r: &Reg, add: bool) -> Res<()> {
    let mut mine = sims.mine.lock().unwrap();
    let mut l = regs(app)?;
    l.retain(|x| x.name != r.name || x.conn != r.conn);
    if add {
        l.push(r.clone());
        mine.insert(r.name.clone());
    }
    store::write(&registry(app), serde_json::to_string_pretty(&l).unwrap().as_bytes()).map_err(|e| format!("No se pudo escribir el registro de simulaciones: {e}"))?;
    if !add {
        mine.remove(&r.name);
    }
    Ok(())
}

pub fn server(c: &Config) -> String {
    let via = c.ssh.as_ref().map(|s| format!(" por {}:{}", s.host, s.port)).unwrap_or_default();
    if c.engine == Engine::Sqlite { String::new() } else { format!("{}:{}{via}", c.host, c.port) }
}

/// Nombre exacto de los que genera `fresh`.
fn ours(n: &str) -> bool {
    n.strip_prefix(PREFIX).is_some_and(|h| h.len() == 12 && h.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}

fn fresh() -> String {
    format!("{PREFIX}{}", &uuid::Uuid::new_v4().simple().to_string()[..12])
}

/// Borra una copia anotada en el registro, y nada que no lo esté.
async fn erase(app: &App, sims: &Sims, ses: Option<&Session>, r: &Reg) -> Res<()> {
    if !regs(app)?.iter().any(|x| x.name == r.name && x.conn == r.conn) {
        return Ok(());
    }
    if r.engine == Engine::Sqlite {
        let p = Path::new(&r.name);
        if p.parent() != Some(&folder(app)) || !p.file_stem().and_then(|s| s.to_str()).is_some_and(ours) {
            return Err(format!("«{}» no parece una copia de una simulación, así que no se borra.", r.name));
        }
        for i in 0.. {
            match fs::remove_file(p) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    if i == 20 {
                        return Err(format!("No se pudo borrar la copia temporal {}: {e}", r.name));
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await; // la conexión tarda un poco en soltarlo
                }
                _ => break,
            }
        }
        for x in ["-journal", "-wal", "-shm"] {
            let _ = fs::remove_file(format!("{}{x}", r.name));
        }
        return note(app, sims, r, false);
    }
    let Some(ses) = ses.filter(|s| server(&s.cfg) == r.server && ours(&r.name)) else { return Err(format!("La copia temporal «{}» sigue en {}.", r.name, r.server)) };
    let key = format!("sim:erase:{}", r.name);
    let slot = ses.slot(&key).await;
    let done = async {
        let mut g = ses.ready(&slot, "").await?;
        let c = &mut g.as_mut().unwrap().0;
        let sql = format!("DROP DATABASE IF EXISTS {}", ident(r.engine, &r.name));
        // FORCE, de PostgreSQL 13, corta las conexiones que aún no se han cerrado del todo
        if r.engine == Engine::Postgres && c.exec(&format!("{sql} WITH (FORCE)")).await.is_ok() {
            return Ok(());
        }
        c.exec(&sql).await
    }
    .await;
    ses.close(&key).await;
    done.map_err(|m: String| format!("No se pudo borrar la copia temporal «{}». Se volverá a intentar al conectar. {m}", r.name))?;
    note(app, sims, r, false)
}

/// Borra los restos de un cierre inesperado: con `only`, los de esa conexión; sin él, todos los que se puedan sin preguntar.
pub async fn sweep(app: &App, sims: &Sims, only: Option<&str>) -> Res<()> {
    let left: Vec<Reg> = {
        let mine = sims.mine.lock().unwrap();
        regs(app)?.into_iter().filter(|r| !mine.contains(&r.name) && only.map_or(true, |id| id == r.conn)).collect()
    };
    let mut bad = None;
    for r in left {
        let ses = if r.engine == Engine::Sqlite {
            None
        } else if only.is_some() {
            Some(app.session(&r.conn).await?)
        } else {
            let Some(mut cfg) = store::load(&app.file)?.into_iter().find(|c| c.id == r.conn && c.save_password) else { continue };
            let Ok(p) = app.unlock(&mut cfg, None, None) else { continue };
            Some(Arc::new(Session::new(cfg, p)))
        };
        bad = Box::pin(erase(app, sims, ses.as_deref(), &r)).await.err().or(bad);
    }
    bad.map_or(Ok(()), Err)
}

// ---------------------------------------------------------------- qué copiar

/// Tablas que intervienen en un SQL: las que nombra y las que arrastran sus relaciones, triggers, vistas y rutinas.
fn involved(e: Engine, m: &Model, sql: &str) -> HashSet<Name> {
    let mut words = sandbox::mentions(e, sql);
    let mut hit: HashSet<Name> = HashSet::new();
    let parent = |t: &Tab, f: &schema::ForeignKey| (if f.ref_schema.is_empty() { t.schema.clone() } else { f.ref_schema.clone() }, f.ref_table.clone());
    // Lo que puede cambiar en cadena: tablas hijas y lo que hacen los triggers, las vistas y las rutinas
    loop {
        let was = (hit.len(), words.len());
        hit.extend(m.tables.iter().filter(|t| words.contains(&t.name.to_lowercase())).map(id_of));
        for t in &m.tables {
            if t.fks.iter().any(|f| hit.contains(&parent(t, f))) {
                hit.insert(id_of(t));
            }
        }
        let mut code: Vec<&str> = m.views.iter().filter(|v| words.contains(&v.1.to_lowercase())).map(|v| v.3.as_str()).collect();
        code.extend(m.triggers.iter().filter(|t| hit.contains(&(t.schema.clone(), t.table.clone()))).flat_map(|t| t.create.iter().map(String::as_str)));
        code.extend(m.routines.iter().flat_map(|r| &r.list).filter(|r| words.contains(&r.name.to_lowercase())).map(|r| r.create.as_str()));
        let more: Vec<String> = code.into_iter().flat_map(|s| sandbox::mentions(e, s)).collect();
        words.extend(more);
        if (hit.len(), words.len()) == was {
            break;
        }
    }
    // Sus tablas padre, sin las que no se pueden crear las relaciones
    loop {
        let more: Vec<Name> = m.tables.iter().filter(|t| hit.contains(&id_of(t))).flat_map(|t| t.fks.iter().map(|f| parent(t, f))).filter(|p| !hit.contains(p) && m.tables.iter().any(|t| id_of(t) == *p)).collect();
        if more.is_empty() {
            return hit;
        }
        hit.extend(more);
    }
}

#[derive(Serialize)]
pub struct Size {
    schema: String,
    name: String,
    rows: Option<i64>,
    bytes: Option<i64>,
    involved: bool,
}

async fn plan(c: &mut Conn, db: &str, sql: &str) -> Res<Vec<Size>> {
    let e = c.engine();
    let m = Box::pin(compare::model(&mut Side { db, c })).await?;
    let hit = involved(e, &m, sql);
    Ok(schema::objects(c, db).await?.into_iter().filter(|o| !o.view).map(|o| Size { involved: hit.contains(&(o.schema.clone(), o.name.clone())), schema: o.schema, name: o.name, rows: o.rows, bytes: o.bytes }).collect())
}

// ---------------------------------------------------------------- construir la copia

/// Resumen del contenido de una tabla, para saber si cambió sin traer sus filas. Empieza por el número de filas.
async fn sum(s: &mut Side<'_>, t: &Tab) -> Res<String> {
    let e = s.c.engine();
    let q = qualified(e, &TableRef { db: s.db.into(), schema: t.schema.clone(), name: t.name.clone() });
    let sql = match e {
        Engine::Mysql => {
            let cols: Vec<String> = t.cols.iter().map(|c| format!("IFNULL(MD5({}{}), '-')", ident(e, &c.name), if c.ty.starts_with("float") { " + 0e0" } else { "" })).collect();
            format!("SELECT COUNT(*), COALESCE(SUM(CAST(CONV(LEFT(MD5(CONCAT_WS(',', {})), 15), 16, 10) AS UNSIGNED)), 0) FROM {q}", cols.join(", "))
        }
        Engine::Postgres => format!("SELECT count(*), coalesce(sum(('x' || left(md5(ROW(x.*)::text), 15))::bit(60)::bigint), 0) FROM {q} x"),
        Engine::Sqlite => {
            let (mut n, mut sum) = (0u64, 0u64);
            s.c.stream(&format!("SELECT * FROM {q}"), true, |ev| {
                if let Ev::Row(r) = ev {
                    let mut h = DefaultHasher::new();
                    serde_json::to_string(&r).unwrap().hash(&mut h);
                    n += 1;
                    sum = sum.wrapping_add(h.finish());
                }
                Ok(())
            })
            .await?;
            return Ok(format!("{n} {sum}"));
        }
    };
    let r = s.c.texts(&sql).await?;
    Ok(format!("{} {}", cell(&r[0], 0), cell(&r[0], 1)))
}

async fn fill(a: &mut Side<'_>, b: &mut Side<'_>, t: &Tab, limit: Option<u64>) -> Res<()> {
    let e = a.c.engine();
    let of = |db: &str| TableRef { db: db.into(), schema: t.schema.clone(), name: t.name.clone() };
    let cols: Vec<_> = t.cols.iter().filter(|c| !c.generated).collect();
    // MySQL redondea los FLOAT al mostrarlos; como DOUBLE salen exactos
    let read: Vec<String> = cols.iter().map(|c| ident(e, &c.name) + if e == Engine::Mysql && c.ty.starts_with("float") { " + 0e0" } else { "" }).collect();
    let mut sql = format!("SELECT {} FROM {}", read.join(", "), qualified(e, &of(a.db)));
    if let Some(n) = limit {
        let key: Vec<String> = cols.iter().filter(|c| c.pk).map(|c| ident(e, &c.name)).collect();
        if !key.is_empty() {
            sql += &format!(" ORDER BY {}", key.join(", "));
        }
        sql += &format!(" LIMIT {n}");
    }
    let over = if e == Engine::Postgres && cols.iter().any(|c| c.auto) { " OVERRIDING SYSTEM VALUE" } else { "" };
    let head = format!("INSERT INTO {} ({}){over} VALUES ", qualified(e, &of(b.db)), cols.iter().map(|c| ident(e, &c.name)).collect::<Vec<_>>().join(", "));
    let raw: Vec<_> = cols.iter().map(|c| col(&c.name, c.ty.split('(').next().unwrap_or(""))).collect();
    let (tx, rx) = tokio::sync::mpsc::channel(2);
    let put = async {
        let mut rx = rx; // al fallar, el emisor deja de leer
        let mut vals = String::new();
        while let Some(rows) = rx.recv().await {
            for r in rows {
                let v: Vec<String> = raw.iter().zip(&r).map(|(c, v)| dump_lit(e, c, v)).collect();
                vals += &format!("{}({})", if vals.is_empty() { "" } else { "," }, v.join(", "));
                // Cabe en max_allowed_packet
                if vals.len() > 500_000 {
                    b.c.exec(&format!("{head}{vals}")).await?;
                    vals.clear();
                }
            }
        }
        if vals.is_empty() { Ok(()) } else { b.c.exec(&format!("{head}{vals}")).await }
    };
    let (w, r) = tokio::join!(put, a.c.feed(&sql, tx));
    w.and(r)
}

/// Lo que hace falta para crear objetos en la copia.
struct Lay<'a> {
    l: &'a Live,
    env: Env,
    db: &'a str,
    all: HashSet<String>,
    reset: &'a [String],
}

impl Lay<'_> {
    async fn one(&mut self, c: &mut Conn, s: &Stmt) -> Res<()> {
        let my = c.engine() == Engine::Mysql;
        let sql = if my { sandbox::strip(&sandbox::unwrap(&s.sql), self.db, &self.all)? } else { s.sql.clone() };
        let sql = sql.trim().trim_end_matches(';');
        self.env.check(sql)?;
        if my && s.phase >= 8 {
            if s.before.iter().any(|x| x.contains("ANSI_QUOTES") || x.contains("NO_BACKSLASH_ESCAPES")) {
                return Err("se creó con un modo SQL en el que las comillas significan otra cosa, y no se puede revisar.".into());
            }
            for x in self.reset.iter().chain(&s.before) {
                c.exec(x).await?;
            }
        }
        c.exec(sql).await?;
        self.env.learn(sql);
        Ok(())
    }

    /// Crea los objetos repitiendo mientras haya avances. Lo que no se puede aislar o falla se deja fuera y se dice.
    async fn go(&mut self, c: &mut Conn, mut left: Vec<(String, Stmt)>, notes: &mut Vec<String>) -> Res<()> {
        while !left.is_empty() {
            let (n, mut again) = (left.len(), vec![]);
            for (who, s) in left {
                self.l.on()?;
                if let Err(m) = self.one(c, &s).await {
                    again.push((who, s, m));
                }
            }
            if again.len() == n {
                for (who, _, m) in again {
                    let line = format!("No se copió {who}: {m}");
                    if !notes.contains(&line) {
                        notes.push(line);
                    }
                }
                break;
            }
            left = again.into_iter().map(|(a, b, _)| (a, b)).collect();
        }
        Ok(())
    }
}

/// Extensiones que solo trabajan dentro de la base.
const EXTENSIONS: [&str; 12] = ["citext", "hstore", "pg_trgm", "unaccent", "uuid-ossp", "pgcrypto", "btree_gin", "btree_gist", "ltree", "intarray", "fuzzystrmatch", "cube"];

/// Crea la base temporal `reg` y copia en ella las tablas de `m`. Devuelve el resumen de cada tabla del origen, si se copiaron enteras.
#[allow(clippy::too_many_arguments)]
async fn build(app: &App, sims: &Sims, l: &Live, a: &mut Side<'_>, m: &Model, reg: &Reg, limit: Option<u64>, reset: &[String], notes: &mut Vec<String>, say: Say<'_>) -> Res<HashMap<Name, String>> {
    let e = a.c.engine();
    let name = reg.name.as_str();
    let create = if e == Engine::Mysql {
        let r = a.c.texts(&format!("SELECT DEFAULT_CHARACTER_SET_NAME, DEFAULT_COLLATION_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME = {}", lit(e, a.db))).await?;
        let r = r.first().ok_or("La base de datos ya no existe.")?;
        vec![format!("CREATE DATABASE {} CHARACTER SET {} COLLATE {}", ident(e, name), cell(r, 0), cell(r, 1))]
    } else {
        let r = a.c.texts("SELECT pg_encoding_to_char(encoding), datcollate, datctype FROM pg_database WHERE datname = current_database()").await?;
        let base = format!("CREATE DATABASE {} TEMPLATE template0", ident(e, name));
        // La segunda, por si el servidor de la copia no tiene ese idioma
        vec![format!("{base} ENCODING {} LC_COLLATE {} LC_CTYPE {}", lit(e, &cell(&r[0], 0)), lit(e, &cell(&r[0], 1)), lit(e, &cell(&r[0], 2))), base]
    };
    note(app, sims, reg, true)?; // antes de crearla: si la app se cierra ahora, se sabrá que hay que borrarla
    let made = at!(l, l.dst, "admin", "", |c| {
        let mut r = Ok(());
        for s in &create {
            r = c.exec(s).await;
            if r.is_ok() {
                break;
            }
        }
        r
    });
    l.dst.close(&format!("sim:{}:admin", l.tab)).await;
    if made.as_ref().is_err_and(|m| !crate::db::lost(m)) {
        note(app, sims, reg, false)?; // el servidor dijo que no la creó: no hay nada que borrar
    }
    made.map_err(|x| format!("No se pudo crear la base de datos temporal para la copia. Tu usuario necesita permiso para crear BD en ese servidor; si no lo tiene, haz la copia en otra conexión del mismo motor.\n\n{x}"))?;

    let slot = l.dst.slot(&format!("sim:{}:box", l.tab)).await;
    let mut g = l.dst.ready(&slot, name).await?;
    let mut b = Side { db: name, c: &mut g.as_mut().unwrap().0 };
    let empty = Box::pin(compare::model(&mut b)).await?;
    if e == Engine::Mysql {
        b.c.exec("SET FOREIGN_KEY_CHECKS = 0").await?;
    } else {
        b.c.exec("SET check_function_bodies = off").await?;
        for r in a.c.texts("SELECT e.extname, n.nspname FROM pg_extension e JOIN pg_namespace n ON n.oid = e.extnamespace WHERE e.extname <> 'plpgsql'").await? {
            let (x, s) = (cell(&r, 0), ident(e, &cell(&r, 1)));
            let r = if EXTENSIONS.contains(&x.as_str()) {
                match b.c.exec(&format!("CREATE SCHEMA IF NOT EXISTS {s}")).await {
                    Ok(()) => b.c.exec(&format!("CREATE EXTENSION IF NOT EXISTS {} SCHEMA {s}", ident(e, &x))).await,
                    r => r,
                }
            } else {
                Err("puede actuar fuera de la copia.".into())
            };
            if let Err(m) = r {
                notes.push(format!("No se copió la extensión «{x}»: {m}"));
            }
        }
    }
    let env = Env::load(a.c, b.c).await?;
    let mut lay = Lay { l, env, db: a.db, all: m.tables.iter().map(|t| t.name.to_lowercase()).collect(), reset };
    let kinds = |k: &str| match k {
        "table" => "la tabla",
        "view" => "la vista",
        "trigger" => "el trigger",
        "type" => "el tipo",
        "procedure" => "el procedimiento",
        "event" => "el evento",
        "sequence" => "la secuencia",
        "function" => "la función",
        _ => "el paquete",
    };
    let shape = compare::between(e, m, &empty);
    let mut list: Vec<(String, Stmt)> = shape.items.into_iter().flat_map(|i| {
        let who = format!("{} «{}»", kinds(i.kind), i.name);
        i.stmts.into_iter().map(move |s| (who.clone(), s))
    }).collect();
    let mut seen = HashSet::new();
    list.retain(|x| seen.insert(x.1.sql.clone()));
    list.sort_by_key(|x| x.1.phase);
    let (mut late, now): (Vec<_>, Vec<_>) = list.into_iter().partition(|x| x.1.phase >= 7);
    say("Creando las tablas en la copia".into());
    lay.go(b.c, now, notes).await?;

    let there: HashSet<Name> = schema::objects(b.c, name).await?.into_iter().map(|o| (o.schema, o.name)).collect();
    let tables: Vec<&Tab> = m.tables.iter().filter(|t| there.contains(&id_of(t))).collect();
    a.prepare().await?;
    a.snapshot().await?;
    let mut out = HashMap::new();
    for (i, t) in tables.iter().enumerate() {
        l.on()?;
        say(format!("Copiando {} ({} de {})", t.name, i + 1, tables.len()));
        fill(a, &mut b, t, limit).await.map_err(|x| format!("No se pudo copiar «{}»: {x}", t.name))?;
        if limit.is_none() {
            let s = sum(a, t).await?;
            if s != sum(&mut b, t).await? {
                notes.push(format!("Los datos de «{}» no quedaron idénticos en la copia.", t.name));
            }
            out.insert(id_of(t), s);
        }
    }
    if e == Engine::Postgres {
        for t in &tables {
            for x in schema::pg_setvals(b.c, &qualified(e, &TableRef { db: String::new(), schema: t.schema.clone(), name: t.name.clone() })).await? {
                b.c.exec(&x).await?;
            }
        }
        for r in a.c.texts("SELECT quote_ident(schemaname) || '.' || quote_ident(sequencename), last_value FROM pg_sequences WHERE last_value IS NOT NULL").await? {
            b.c.exec(&format!("SELECT setval(c.oid::regclass, {}, true) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind = 'S' AND quote_ident(n.nspname) || '.' || quote_ident(c.relname) = {}", cell(&r, 1), lit(e, &cell(&r, 0)))).await?;
        }
        if limit.is_some() {
            // A una muestra le faltan filas padre
            for (_, s) in late.iter_mut().filter(|x| x.1.phase == 7) {
                s.sql += " NOT VALID";
            }
        }
    } else {
        for r in m.routines.iter().flat_map(|r| &r.list).filter(|r| r.kind == "sequence") {
            let s = ident(e, &r.name);
            let v = a.c.texts(&format!("SELECT next_not_cached_value FROM {s}")).await?;
            let _ = b.c.exec(&format!("SELECT SETVAL({s}, {}, 0)", cell(&v[0], 0))).await; // si no se copió, ya está dicho
        }
    }
    let _ = a.c.exec("ROLLBACK").await;
    say("Creando relaciones, vistas y triggers en la copia".into());
    lay.go(b.c, late, notes).await?;
    drop(g);
    l.dst.close(&format!("sim:{}:box", l.tab)).await; // la persona empieza con una conexión sin los ajustes de la copia
    Ok(out)
}

#[derive(Serialize)]
pub struct Started {
    copy: String,
    /// Conexión donde está la copia; vacío si es un archivo.
    place: String,
    tables: usize,
    partial: bool,
    sample: bool,
    notes: Vec<String>,
}

#[derive(Default)]
struct Scope {
    /// Conexión donde hacer la copia, si no es la misma.
    to: Option<String>,
    /// Solo estas tablas.
    only: Option<Vec<Name>>,
    /// Como mucho estas filas por tabla.
    sample: Option<u64>,
}

async fn start(app: &App, sims: &Sims, tab: &str, id: &str, db: &str, scope: Scope, say: Say<'_>) -> Res<Started> {
    Box::pin(end(app, sims, tab)).await?;
    let base = app.session(id).await?;
    if base.cfg.isar {
        base.writable()?; // nada de lo simulado se podría aplicar
    }
    let e = base.cfg.engine;
    let ro = |s: &Arc<Session>| s.marked(&Config { read_only: true, ..s.cfg.clone() }).map_or_else(|| s.clone(), Arc::new);
    let (name, conn, dst, see) = if e == Engine::Sqlite {
        fs::create_dir_all(folder(app)).map_err(|x| format!("No se pudo crear la carpeta de simulaciones: {x}"))?;
        let path = folder(app).join(format!("{}.db", fresh())).to_string_lossy().into_owned();
        let cfg = Config { database: path.clone(), read_only: false, ..base.cfg.clone() };
        (path, id.to_string(), Arc::new(Session::new(cfg.clone(), String::new())), Arc::new(Session::new(Config { read_only: true, ..cfg }, String::new())))
    } else {
        let to = scope.to.clone().unwrap_or_else(|| id.into());
        let dst = app.session(&to).await?;
        if dst.cfg.engine != e {
            return Err("La copia solo se puede hacer en una conexión del mismo motor.".into());
        }
        dst.writable().map_err(|m| format!("La simulación necesita crear una base de datos temporal para la copia. {m} También puedes hacer la copia en otra conexión."))?;
        (fresh(), to, dst.clone(), ro(&dst))
    };
    let l = Arc::new(Live { tab: tab.into(), src: ro(&base), dst, see, conn: id.into(), db: db.into(), stop: Default::default(), sim: Default::default() });
    sims.list.lock().await.insert(tab.into(), l.clone());
    let mut made = vec![];
    let r = Box::pin(open(app, sims, &l, &name, &conn, &scope, &mut made, say)).await;
    // Si se cerró la pestaña o se detuvo justo al acabar, nadie más borraría la copia
    let m = match (r, l.on()) {
        (Ok((sim, out)), Ok(())) => {
            *l.sim.lock().await = Some(sim);
            return Ok(out);
        }
        (_, Err(m)) | (Err(m), _) => m,
    };
    let mut list = sims.list.lock().await;
    if list.get(tab).is_some_and(|x| Arc::ptr_eq(x, &l)) {
        list.remove(tab);
    }
    drop(list);
    close(&l).await;
    for r in made {
        Box::pin(erase(app, sims, Some(&l.dst), &r)).await.map_err(|x| format!("{m}\n\n{x}"))?;
    }
    Err(m)
}

#[allow(clippy::too_many_arguments)]
async fn open(app: &App, sims: &Sims, l: &Live, name: &str, conn: &str, scope: &Scope, made: &mut Vec<Reg>, say: Say<'_>) -> Res<(Sim, Started)> {
    let e = l.src.cfg.engine;
    let lite = e == Engine::Sqlite;
    let mut notes = vec![];
    // Las operaciones largas van en Box::pin: sus futuros anidados no caben en la pila del hilo
    say("Leyendo la estructura".into());
    let slot = l.src.slot(&format!("sim:{}:src", l.tab)).await;
    let mut g = l.src.ready(&slot, &l.db).await?;
    let c = &mut g.as_mut().unwrap().0;
    let reset = match e {
        Engine::Mysql => {
            // Estos modos cambian el significado de las comillas, y con ellos lo revisado no sería lo que se ejecuta
            let odd = ["ANSI_QUOTES", "NO_BACKSLASH_ESCAPES", "ANSI", "DB2", "MAXDB", "MSSQL", "ORACLE", "POSTGRESQL"];
            let m = cell(&c.texts("SELECT @@GLOBAL.sql_mode").await?[0], 0);
            vec![format!("SET SESSION sql_mode = {}", lit(e, &m.split(',').filter(|x| !odd.contains(x)).collect::<Vec<_>>().join(",")))]
        }
        Engine::Postgres => {
            let p = cell(&c.texts("SHOW search_path").await?[0], 0);
            vec!["SET standard_conforming_strings = on".into(), format!("SET search_path = {}", if p.is_empty() { "''" } else { &p })]
        }
        Engine::Sqlite => vec![],
    };
    if e == Engine::Mysql && at!(l, l.dst, "admin", "", |d| d.maria().await?) != c.maria().await? {
        return Err("MySQL y MariaDB no son iguales: haz la copia en un servidor del mismo tipo.".into());
    }
    let mut a = Side { db: &l.db, c };
    let original = Box::pin(compare::model(&mut a)).await?;
    let limit = scope.sample.filter(|_| !lite);
    let reg = |name: &str| Reg { conn: conn.into(), engine: e, server: server(&l.dst.cfg), name: name.into() };
    made.push(reg(name));
    let mut src_sums = HashMap::new();
    if lite {
        say("Copiando el archivo".into());
        note(app, sims, &made[0], true)?;
        // La hace el propio motor en un instante estable, y del original solo lee
        let mut w = Conn::open(&Config { read_only: false, ..l.src.cfg.clone() }, "", &l.db).await?;
        w.exec(&format!("VACUUM INTO {}", lit(e, name))).await?;
        l.on()?;
    } else {
        let mut m = original.clone();
        if let Some(only) = &scope.only {
            m.tables.retain(|t| only.contains(&id_of(t)));
            m.triggers.retain(|t| only.contains(&(t.schema.clone(), t.table.clone())));
        }
        src_sums = Box::pin(build(app, sims, l, &mut a, &m, &made[0], limit, &reset, &mut notes, say)).await?;
    }
    drop(g);
    let (start, sums) = at!(l, l.see, "see", name, |c| {
        let mut s = Side { db: here(e, name), c };
        let start = Box::pin(compare::model(&mut s)).await?;
        let mut sums = HashMap::new();
        for t in &start.tables {
            l.on()?;
            sums.insert(id_of(t), sum(&mut s, t).await?);
        }
        (start, sums)
    });
    let mut before = None;
    if limit.is_some() {
        say("Guardando la muestra para comparar".into());
        let second = fresh();
        made.push(reg(&second));
        at!(l, l.see, "see", name, |c| Box::pin(build(app, sims, l, &mut Side { db: name, c }, &start, &made[1], None, &reset, &mut vec![], say)).await?);
        before = Some(second);
    }
    if lite {
        src_sums = sums.clone(); // un archivo se copia entero, así que el original resume igual
    }
    let out = Started { copy: name.into(), place: if lite { String::new() } else { l.dst.cfg.name.clone() }, tables: start.tables.len(), partial: start.tables.len() < original.tables.len(), sample: limit.is_some(), notes: notes.clone() };
    let all = original.tables.iter().map(|t| t.name.to_lowercase()).collect();
    Ok((Sim { regs: made.clone(), copy: name.into(), before, all, start, original, sums, src_sums, reset, notes, done: vec![], broken: false }, out))
}

/// Suelta todas las conexiones de la simulación.
async fn close(l: &Live) {
    for s in [&l.src, &l.dst, &l.see] {
        s.close_under(&format!("sim:{}:", l.tab)).await;
    }
}

async fn end(app: &App, sims: &Sims, tab: &str) -> Res<()> {
    let Some(l) = sims.list.lock().await.remove(tab) else { return Ok(()) };
    halt(&l).await;
    let sim = l.sim.lock().await.take();
    close(&l).await;
    let mut r = Ok(());
    for x in sim.iter().flat_map(|s| &s.regs) {
        r = Box::pin(erase(app, sims, Some(&l.dst), x)).await.and(r);
    }
    r
}

/// Detiene lo que esté haciendo, en todas sus conexiones.
async fn halt(l: &Live) {
    l.stop.store(true, Ordering::Relaxed);
    let mut set = tokio::task::JoinSet::new();
    for (s, k) in [(&l.src, "src"), (&l.dst, "admin"), (&l.dst, "box"), (&l.see, "see"), (&l.see, "before")] {
        let (s, k) = (s.clone(), format!("sim:{}:{k}", l.tab));
        set.spawn(async move { s.cancel(&k).await });
    }
    while set.join_next().await.is_some() {}
}

// ---------------------------------------------------------------- ejecutar

/// Deja la conexión como al principio y comprueba que sigue en la copia.
async fn fence(c: &mut Conn, reset: &[String], copy: &str) -> Res<()> {
    let q = match c.engine() {
        Engine::Mysql => "SELECT DATABASE()",
        Engine::Postgres => "SELECT current_database()",
        Engine::Sqlite => return Ok(()), // la ruta se fija al abrir y ATTACH no se admite
    };
    for s in reset {
        c.exec(s).await?;
    }
    if c.texts(q).await?[0][0].as_deref() != Some(copy) {
        return Err("La conexión ya no está en la copia, así que no se ejecuta nada. Vuelve a empezar la simulación.".into());
    }
    Ok(())
}

async fn run(sims: &Sims, tab: &str, sql: &str, cursor: Option<usize>) -> Res<Vec<ResultSet>> {
    let l = sims.get(tab).await?;
    let mut g = l.sim.lock().await;
    let sim = g.as_mut().ok_or(WAIT)?;
    l.stop.store(false, Ordering::Relaxed);
    let e = l.src.cfg.engine;
    let slot = l.dst.slot(&format!("sim:{tab}:box")).await;
    let mut h = l.dst.ready(&slot, &sim.copy).await?;
    let c = &mut h.as_mut().unwrap().0;
    let mut env = at!(l, l.src, "src", &l.db, |a| Env::load(a, c).await?);
    // Se revisa todo antes de ejecutar nada
    let mut list = vec![];
    for (a, b) in split::pick(e, sql, cursor) {
        let raw = sql[a..b].trim().trim_end_matches(';');
        let s = if e == Engine::Mysql { sandbox::strip(raw, &l.db, &sim.all) } else { Ok(raw.to_string()) };
        match s.and_then(|s| Ok((env.check(&s)?, s))) {
            Ok((k, s)) => {
                env.learn(&s);
                list.push((raw, s, k));
            }
            Err(m) => return Ok(vec![ResultSet { sql: raw.into(), error: Some(format!("Esto no se puede simular, y no se ha ejecutado nada de lo que pediste. {m}")), ..Default::default() }]),
        }
    }
    let mut out = vec![];
    for (raw, s, kind) in list {
        if kind == Kind::Skip {
            continue;
        }
        l.on()?;
        fence(c, &sim.reset, &sim.copy).await?;
        match c.run(&s, crate::ROW_CAP).await {
            Ok(r) => {
                sim.done.push(Done { sql: s, kind, affected: r.affected });
                out.push(ResultSet { sql: raw.into(), ..r });
            }
            Err(mut m) => {
                // MySQL no deshace una rutina a medias, ni un DROP de varias tablas, ni una tabla sin transacciones
                if e == Engine::Mysql {
                    sim.broken |= kind == Kind::Call || (kind == Kind::Shape && s.contains(',') && split::keyword(&s) == "DROP") || (kind == Kind::Rows && !solid(c).await.unwrap_or(false));
                }
                let used = sandbox::mentions(e, &s);
                let gone: Vec<&str> = sim.original.tables.iter().filter(|t| used.contains(&t.name.to_lowercase()) && !sim.start.tables.iter().any(|x| id_of(x) == id_of(t))).map(|t| t.name.as_str()).collect();
                if !gone.is_empty() {
                    m += &format!("\n\nLa copia es parcial y no incluye: {}. Vuelve a empezar con esas tablas.", gone.join(", "));
                }
                out.push(ResultSet { sql: raw.into(), error: Some(m), ..Default::default() });
                break;
            }
        }
    }
    Ok(out)
}

/// MySQL: todas las tablas de la base actual admiten transacciones.
async fn solid(c: &mut Conn) -> Res<bool> {
    Ok(c.texts("SELECT COUNT(*) FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() AND TABLE_TYPE = 'BASE TABLE' AND ENGINE <> 'InnoDB'").await?[0][0].as_deref() == Some("0"))
}

// ---------------------------------------------------------------- qué cambió

#[derive(Serialize)]
struct Changed {
    schema: String,
    name: String,
    /// La tabla ya no existe en la copia: `drop` son todas sus filas.
    gone: bool,
    rows: RowDiff,
}

#[derive(Serialize)]
pub struct Changes {
    items: Vec<Item>,
    rows: Vec<Changed>,
    /// Tablas en las que otros escribieron desde que se hizo la copia: su comparación mezcla ambos cambios.
    stale: Vec<String>,
}

async fn diff(sims: &Sims, tab: &str, say: Say<'_>) -> Res<Changes> {
    let l = sims.get(tab).await?;
    let g = l.sim.lock().await;
    let sim = g.as_ref().ok_or(WAIT)?;
    l.stop.store(false, Ordering::Relaxed);
    let e = l.src.cfg.engine;
    let (ses, key, db) = match &sim.before {
        Some(b) => (&l.see, "before", b.as_str()),
        None => (&l.src, "src", l.db.as_str()),
    };
    at!(l, l.see, "see", &sim.copy, |c| at!(l, ses, key, db, |o| {
        let (copy, was) = (here(e, &sim.copy), here(e, db));
        let now = Box::pin(compare::model(&mut Side { db: copy, c })).await?;
        let mut out = Changes { items: compare::between(e, &now, &sim.start).items, rows: vec![], stale: vec![] };
        for t in &now.tables {
            l.on()?;
            say(format!("Comparando {}", t.name));
            if sim.sums.get(&id_of(t)) == Some(&sum(&mut Side { db: copy, c }, t).await?) {
                continue;
            }
            let rows = Box::pin(compare::rows(Side { db: copy, c }, Side { db: was, c: o }, &t.schema, &t.name, None, None)).await?;
            out.rows.push(Changed { schema: t.schema.clone(), name: t.name.clone(), gone: false, rows });
        }
        for t in sim.start.tables.iter().filter(|t| !now.tables.iter().any(|x| id_of(x) == id_of(t))) {
            let n = sim.sums[&id_of(t)].split(' ').next().and_then(|n| n.parse().ok()).unwrap_or(0);
            let mut rows = RowDiff::default();
            rows.drop = n;
            out.rows.push(Changed { schema: t.schema.clone(), name: t.name.clone(), gone: true, rows });
        }
        if sim.before.is_none() {
            let mut s = Side { db: was, c: o };
            s.prepare().await?;
            for t in sim.start.tables.iter().filter(|t| out.rows.iter().any(|x| x.schema == t.schema && x.name == t.name)) {
                l.on()?;
                if sum(&mut s, t).await.ok().as_ref() != sim.src_sums.get(&id_of(t)) {
                    out.stale.push(t.name.clone());
                }
            }
        }
        Ok(out)
    }))
}

// ---------------------------------------------------------------- aplicar

#[derive(Serialize)]
pub struct Review {
    sql: Vec<String>,
    /// Por qué no se puede aplicar.
    blocked: Option<String>,
    /// Lo que cambió en la base real desde que se hizo la copia.
    changed: Vec<String>,
    /// Usa la hora, el azar o identificadores que darán otro valor.
    volatile: Vec<String>,
    /// Si algo falla, se deshace todo.
    atomic: bool,
    notes: Vec<String>,
}

async fn review(app: &App, sims: &Sims, tab: &str) -> Res<Review> {
    let l = sims.get(tab).await?;
    let g = l.sim.lock().await;
    let sim = g.as_ref().ok_or(WAIT)?;
    l.stop.store(false, Ordering::Relaxed);
    let e = l.src.cfg.engine;
    let mut out = Review { sql: sim.done.iter().map(|d| d.sql.clone()).collect(), blocked: None, changed: vec![], volatile: sim.done.iter().filter(|d| sandbox::volatile(e, &d.sql)).map(|d| d.sql.clone()).collect(), atomic: true, notes: sim.notes.clone() };
    out.blocked = if sim.before.is_some() {
        Some("Se simuló con una muestra de las filas, así que no se sabe qué pasaría con el resto. Para aplicar, vuelve a empezar con las tablas enteras.".into())
    } else if sim.broken {
        Some("Una sentencia falló después de cambiar una parte de la copia, así que repetir las demás no daría este resultado. Vuelve a empezar sin ella.".into())
    } else if !sim.done.iter().any(|d| matches!(d.kind, Kind::Rows | Kind::Shape | Kind::Call)) {
        Some("Todavía no has ejecutado nada que cambie la base de datos.".into())
    } else {
        app.session(&l.conn).await?.writable().err()
    };
    if out.blocked.is_some() {
        return Ok(out);
    }
    at!(l, l.src, "src", &l.db, |c| {
        let mut s = Side { db: &l.db, c };
        let now = Box::pin(compare::model(&mut s)).await?;
        out.changed = compare::between(e, &now, &sim.original).items.into_iter().map(|i| format!("«{}» cambió de estructura.", i.name)).collect();
        for t in &sim.start.tables {
            l.on()?;
            // Si ya no se puede leer es que cambió, y la estructura lo dice
            if sum(&mut s, t).await.is_ok_and(|x| sim.src_sums.get(&id_of(t)) != Some(&x)) {
                out.changed.push(format!("«{}» tiene datos distintos.", t.name));
            }
        }
        if e == Engine::Mysql {
            out.atomic = sim.done.iter().all(|d| matches!(d.kind, Kind::Read | Kind::Rows | Kind::Var)) && solid(s.c).await?;
        }
    });
    Ok(out)
}

#[derive(Debug, Default, Serialize)]
pub struct Applied {
    backup: Option<String>,
    done: usize,
    total: usize,
    /// Si falta, se aplicó todo.
    error: Option<String>,
}

/// Repite en la base real las sentencias que funcionaron en la copia.
///
/// Se repiten en vez de copiar las diferencias porque las filas de la copia son una foto antigua: escribirlas encima borraría
/// lo que otros hayan cambiado mientras tanto, y una copia parcial daría por eliminadas las filas que no tiene. A cambio,
/// NOW(), RAND() o UUID() darán otro valor, y eso se avisa antes. Cada sentencia debe afectar a las mismas filas que en la
/// copia; si no, los datos ya no son los que se simularon y se deshace.
async fn apply_now(app: &App, sims: &Sims, tab: &str, atomic: bool, backup: Option<&str>, say: Say<'_>) -> Res<Applied> {
    let l = sims.get(tab).await?;
    let g = l.sim.lock().await;
    let sim = g.as_ref().ok_or(WAIT)?;
    let real = app.writable(&l.conn).await?;
    let mut out = Applied { total: sim.done.len(), ..Default::default() };
    if let Some(name) = backup {
        say("Guardando una copia de seguridad".into());
        let dir = app.file.with_file_name("copias");
        out.backup = Some(at!(l, real, "backup", &l.db, |c| {
            let mut s = Side { db: &l.db, c };
            if sim.start.tables.len() == sim.original.tables.len() {
                Box::pin(compare::copy(&mut s, &dir, name)).await?
            } else {
                // Base grande simulada en parte: se guardan las tablas que intervienen
                s.prepare().await?;
                let path = dir.join(format!("{}.sql", &sim.copy));
                let only: Vec<Name> = sim.start.tables.iter().map(id_of).collect();
                fs::create_dir_all(&dir).map_err(|x| format!("No se pudo crear la carpeta de copias: {x}"))?;
                io::dump(s.c, &l.db, &path, &only, true, true).await.map_err(|m| format!("No se pudo guardar la copia de seguridad, así que no se cambió nada. {m}"))?;
                path.to_string_lossy().into_owned()
            }
        }));
    }
    let r = at!(l, real, "apply", &l.db, |c| {
        for s in &sim.reset {
            c.exec(s).await?;
        }
        if atomic {
            c.exec("BEGIN").await?;
        }
        let mut r = Ok(());
        for (i, d) in sim.done.iter().enumerate() {
            say(format!("Aplicando {} de {}", i + 1, sim.done.len()));
            // Sin transacción para todo, al menos cada sentencia de datos se comprueba antes de confirmarla
            let alone = !atomic && d.kind == Kind::Rows;
            r = async {
                if alone {
                    c.exec("BEGIN").await?;
                }
                let n = c.run(&d.sql, 0).await?.affected;
                if d.kind == Kind::Rows && n != d.affected {
                    return Err(format!("En la copia afectó a {} filas y en la base de datos real afectaría a {n}: los datos ya no son los que se simularon.", d.affected));
                }
                if alone { c.exec("COMMIT").await } else { Ok(()) }
            }
            .await
            .map_err(|m| format!("{m}\n\n{}", d.sql.chars().take(400).collect::<String>()));
            if r.is_err() {
                if alone {
                    let _ = c.exec("ROLLBACK").await;
                }
                break;
            }
            out.done += 1;
        }
        if atomic && r.is_ok() {
            r = c.exec("COMMIT").await;
        }
        if atomic && r.is_err() {
            let _ = c.exec("ROLLBACK").await;
            out.done = 0;
        }
        r
    });
    real.close_under(&format!("sim:{tab}:apply")).await;
    real.close_under(&format!("sim:{tab}:backup")).await;
    out.error = r.err().map(|m: String| if atomic { format!("No se cambió nada en la base de datos real. {m}") } else { format!("Se aplicaron {} de {} sentencias y ahí se paró. Lo ya aplicado no se deshace. {m}", out.done, out.total) });
    Ok(out)
}

// ---------------------------------------------------------------- órdenes de la interfaz

fn teller(win: &tauri::Window, tab: &str) -> impl Fn(String) + Send + Sync {
    let (win, tab) = (win.clone(), tab.to_string());
    move |s| {
        let _ = tauri::Emitter::emit(&win, "sim", (&tab, s));
    }
}

#[tauri::command]
pub async fn sim_plan(app: S<'_>, id: String, tab: String, db: String, sql: String) -> Res<Vec<Size>> {
    with!(app, id, db, format!("sim:{tab}:plan"), |c| plan(c, &db, &sql).await)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn sim_start(app: S<'_>, sims: State<'_, Sims>, win: tauri::Window, id: String, tab: String, db: String, to: Option<String>, only: Option<Vec<Name>>, sample: Option<u64>) -> Res<Started> {
    Box::pin(start(&app, &sims, &tab, &id, &db, Scope { to, only, sample }, &teller(&win, &tab))).await
}

#[tauri::command]
pub async fn sim_run(sims: State<'_, Sims>, tab: String, sql: String, cursor: Option<usize>) -> Res<Vec<ResultSet>> {
    Box::pin(run(&sims, &tab, &sql, cursor)).await
}

#[tauri::command]
pub async fn sim_diff(sims: State<'_, Sims>, win: tauri::Window, tab: String) -> Res<Changes> {
    Box::pin(diff(&sims, &tab, &teller(&win, &tab))).await
}

#[tauri::command]
pub async fn sim_review(app: S<'_>, sims: State<'_, Sims>, tab: String) -> Res<Review> {
    Box::pin(review(&app, &sims, &tab)).await
}

/// `seen`: cambios de la base real que la persona ya ha visto y acepta.
#[tauri::command]
pub async fn sim_apply(app: S<'_>, sims: State<'_, Sims>, win: tauri::Window, tab: String, seen: Vec<String>, backup: Option<String>) -> Res<Applied> {
    let (l, r) = (sims.get(&tab).await?, Box::pin(review(&app, &sims, &tab)).await?);
    if let Some(m) = r.blocked {
        return Err(m);
    }
    if r.changed.iter().any(|x| !seen.contains(x)) {
        return Err(format!("La base de datos real acaba de cambiar y no se ha aplicado nada. Vuelve a revisarlo.\n\n{}", r.changed.join("\n")));
    }
    versions::auto(&app, &win, &l.conn, &l.db, "Antes de aplicar una simulación").await;
    Box::pin(apply_now(&app, &sims, &tab, r.atomic, backup.as_deref(), &teller(&win, &tab))).await
}

#[tauri::command]
pub async fn sim_stop(sims: State<'_, Sims>, tab: String) -> Res<()> {
    halt(&*sims.get(&tab).await?).await;
    Ok(())
}

/// Descarta una simulación, o todas si no se dice cuál.
#[tauri::command]
pub async fn sim_end(app: S<'_>, sims: State<'_, Sims>, tab: Option<String>) -> Res<()> {
    let tabs = match tab {
        Some(t) => vec![t],
        None => sims.list.lock().await.keys().cloned().collect(),
    };
    let mut r = Ok(());
    for t in tabs {
        r = Box::pin(end(&app, &sims, &t)).await.and(r);
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quiet(_: String) {}

    struct Lab {
        app: App,
        sims: Sims,
        cfg: Config,
        a: String,
        b: String,
    }

    /// Una app de prueba con la base `a`, la que se simula, y `b`, otra del mismo servidor.
    async fn lab(what: &str, e: Engine, port: &str) -> Option<Lab> {
        let dir = std::env::temp_dir().join(format!("beavon-sim-{what}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let (a, b) = (format!("simt_{what}"), format!("simt_{what}_otra"));
        let mut cfg = Config { id: "c".into(), name: "Prueba".into(), engine: e, host: "127.0.0.1".into(), ..Default::default() };
        if e == Engine::Sqlite {
            cfg.database = dir.join("a.db").to_string_lossy().into();
            fs::write(&cfg.database, "").unwrap();
        } else {
            cfg.port = std::env::var(port).ok()?.parse().unwrap();
            cfg.user = if e == Engine::Mysql { "root" } else { "postgres" }.into();
            let mut c = Conn::open(&cfg, "", "").await.unwrap();
            for d in [&a, &b] {
                c.exec(&format!("DROP DATABASE IF EXISTS {d}")).await.unwrap();
                c.exec(&format!("CREATE DATABASE {d}")).await.unwrap();
            }
        }
        let app = App { file: dir.join("connections.json"), sessions: Default::default(), saving: Default::default(), jobs: Default::default(), used: Default::default(), bar: None };
        app.sessions.lock().await.insert("c".into(), Arc::new(Session::new(cfg.clone(), String::new())));
        let lite = e == Engine::Sqlite;
        Some(Lab { app, sims: Sims::default(), cfg, a: if lite { "main".into() } else { a }, b })
    }

    impl Lab {
        async fn open(&self, db: &str) -> Conn {
            Conn::open(&self.cfg, "", db).await.unwrap()
        }
        async fn seed(&self, db: &str, sql: &str) {
            let mut c = Box::pin(self.open(db)).await;
            // Con CASTORSIN_TEST_OLD_SQL, las tablas de prueba se crean como en un servidor viejo
            let old = std::env::var_os("CASTORSIN_TEST_OLD_SQL").is_some();
            let sql = &if old { sql.replace(" GENERATED ALWAYS AS IDENTITY", " DEFAULT 0").replace("jsonb", "json").replace("DATETIME DEFAULT", "TIMESTAMP DEFAULT").replace("EXECUTE FUNCTION", "EXECUTE PROCEDURE").replace("MATERIALIZED VIEW", "VIEW").replace("DROP USER IF EXISTS simt_poco", "SELECT 1") } else { sql.to_string() };
            for (a, b) in split::split(self.cfg.engine, sql) {
                c.run(&sql[a..b], 0).await.unwrap_or_else(|m| panic!("{m}\n{}", &sql[a..b]));
            }
        }
        async fn get(&self, db: &str, sql: &str) -> String {
            Box::pin(self.open(db)).await.texts(sql).await.unwrap().iter().map(|r| r.iter().map(|c| c.clone().unwrap_or("NULL".into())).collect::<Vec<_>>().join("|")).collect::<Vec<_>>().join("\n")
        }
        /// Todo lo que no debe cambiar: volcado y estructura de las dos bases, y usuarios, ajustes y funciones del servidor.
        async fn print(&self) -> String {
            let e = self.cfg.engine;
            let mut out = String::new();
            for db in [&self.a, &self.b] {
                if e == Engine::Sqlite && *db == self.b {
                    continue;
                }
                let mut c = Box::pin(self.open(db)).await;
                let f = self.app.file.with_file_name("huella.sql");
                let _ = fs::remove_file(&f);
                let mut s = Side { db, c: &mut c };
                out += &serde_json::to_string(&Box::pin(compare::model(&mut s)).await.unwrap()).unwrap();
                io::dump(s.c, db, &f, &[], true, true).await.unwrap();
                out += &fs::read_to_string(&f).unwrap().lines().filter(|l| !l.starts_with("--")).collect::<Vec<_>>().join("\n");
            }
            for q in match e {
                Engine::Mysql => &["SELECT user, host FROM mysql.user ORDER BY 1, 2", "SELECT * FROM information_schema.USER_PRIVILEGES ORDER BY 1, 3", "SELECT @@GLOBAL.sql_mode, @@GLOBAL.general_log, @@GLOBAL.max_connections, @@GLOBAL.event_scheduler"][..],
                Engine::Postgres => &["SELECT rolname, rolsuper, rolcreatedb FROM pg_roles ORDER BY 1", "SELECT datname, datdba, datconnlimit, datacl FROM pg_database WHERE datname LIKE 'simt\\_%' ORDER BY 1", "SELECT name, setting FROM pg_file_settings ORDER BY 1", "SELECT last_value, is_called FROM suelta"][..],
                Engine::Sqlite => &[][..],
            } {
                out += &Box::pin(self.get(&self.a, q)).await;
            }
            out
        }
        async fn start(&self, scope: Scope) -> Started {
            Box::pin(start(&self.app, &self.sims, "t", "c", &self.a, scope, &quiet)).await.unwrap()
        }
        async fn run(&self, sql: &str) -> Vec<ResultSet> {
            Box::pin(run(&self.sims, "t", sql, None)).await.unwrap()
        }
        async fn ok(&self, sql: &str) {
            for r in Box::pin(self.run(sql)).await {
                assert!(r.error.is_none(), "{:?}\n{}", r.error, r.sql);
            }
        }
        async fn apply(&self) -> Applied {
            let r = Box::pin(review(&self.app, &self.sims, "t")).await.unwrap();
            assert!(r.blocked.is_none(), "{:?}", r.blocked);
            Box::pin(apply_now(&self.app, &self.sims, "t", r.atomic, None, &quiet)).await.unwrap()
        }
        async fn copies(&self) -> String {
            match self.cfg.engine {
                Engine::Sqlite => fs::read_dir(folder(&self.app)).map(|d| d.count()).unwrap_or(0).to_string(),
                _ => {
                    let q = if self.cfg.engine == Engine::Mysql { "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA" } else { "SELECT datname FROM pg_database" };
                    let l = regs(&self.app).unwrap();
                    Box::pin(self.get("", q)).await.lines().filter(|d| l.iter().any(|r| r.name == **d)).count().to_string()
                }
            }
        }
        /// Vuelve a hacer lo de la copia en la base real y comprueba que coinciden.
        async fn done(self) {
            Box::pin(end(&self.app, &self.sims, "t")).await.unwrap();
            assert_eq!(Box::pin(self.copies()).await, "0");
            assert!(regs(&self.app).unwrap().is_empty());
            if self.cfg.engine != Engine::Sqlite {
                self.app.sessions.lock().await.clear();
                let mut c = Box::pin(self.open("")).await;
                for d in [&self.a, &self.b] {
                    c.exec(&format!("DROP DATABASE IF EXISTS {d}")).await.unwrap();
                }
            }
            let _ = fs::remove_dir_all(self.app.file.parent().unwrap());
        }
        /// Lo común a los cuatro servidores: cambios, resumen, aplicar, datos cambiados por otros, muestra, parcial y restos.
        async fn tour(&self) {
            let e = self.cfg.engine;
            let was = Box::pin(self.print()).await;
            let s = Box::pin(self.start(Scope::default())).await;
            println!("{:?}: {:#?}", e, s.notes);
            assert!(!s.partial && s.tables >= 4);
            assert_eq!(Box::pin(self.copies()).await, "1");
            let d = Box::pin(diff(&self.sims, "t", &quiet)).await.unwrap();
            assert!(d.items.is_empty() && d.rows.is_empty() && d.stale.is_empty(), "la copia no es fiel: {:?}", d.items);

            Box::pin(self.ok("UPDATE clientes SET nombre = 'Zoe' WHERE id = 1; INSERT INTO clientes (nombre) VALUES ('Nuevo'); DELETE FROM pedidos WHERE id = 3; ALTER TABLE clientes ADD COLUMN extra INT; CREATE TABLE nueva (id INT PRIMARY KEY); INSERT INTO nueva VALUES (1), (2)")).await;
            let r = Box::pin(self.run("SELECT nombre FROM clientes WHERE id = 1; UPDATE no_existe SET a = 1; DELETE FROM pedidos")).await;
            assert!(r.len() == 2 && r[1].error.is_some(), "para en el primer error");
            let d = Box::pin(diff(&self.sims, "t", &quiet)).await.unwrap();
            let of = |n: &str| d.rows.iter().find(|r| r.name == n).map(|r| (r.rows.add, r.rows.change, r.rows.drop));
            assert_eq!((of("clientes"), of("pedidos"), of("nueva")), (Some((1, 1, 0)), Some((0, 0, 1)), Some((2, 0, 0))));
            // El trigger de clientes también se ejecutó en la copia
            assert_eq!(of("registro"), Some((1, 0, 0)));
            assert_eq!(d.items.iter().map(|i| (i.name.as_str(), i.status)).filter(|i| i.0 != "clientes_id_seq").collect::<Vec<_>>(), [("clientes", "change"), ("nueva", "add")]);
            assert_eq!(Box::pin(self.print()).await, was, "simular no cambia nada");

            // Otro escribe en la base real
            Box::pin(self.seed(&self.a, "UPDATE pedidos SET total = 99 WHERE id = 1")).await;
            let r = Box::pin(review(&self.app, &self.sims, "t")).await.unwrap();
            assert_eq!(r.changed, ["«pedidos» tiene datos distintos."]);
            assert_eq!(r.atomic, e != Engine::Mysql);
            let a = Box::pin(self.apply()).await;
            assert!(a.error.is_none() && a.done == a.total, "{a:?}");
            assert_eq!(Box::pin(self.get(&self.a, "SELECT total FROM pedidos WHERE id = 1")).await.trim_end_matches(".00").trim_end_matches(".0"), "99");
            assert_eq!(Box::pin(self.get(&self.a, "SELECT nombre, extra FROM clientes WHERE id = 1")).await, "Zoe|NULL");
            assert_eq!(Box::pin(self.get(&self.a, "SELECT count(*) FROM nueva")).await, "2");
            assert_eq!(Box::pin(self.get(&self.a, "SELECT count(*) FROM registro")).await, "1");

            // Si ya no afecta a las mismas filas, no se aplica nada
            Box::pin(self.start(Scope::default())).await;
            Box::pin(self.ok("UPDATE clientes SET extra = 5 WHERE id = 2; DELETE FROM nueva")).await;
            Box::pin(self.seed(&self.a, "DELETE FROM nueva WHERE id = 1")).await;
            let was = Box::pin(self.print()).await;
            let a = Box::pin(self.apply()).await;
            assert!(a.error.as_ref().unwrap().contains("No se cambió nada"), "{a:?}");
            assert_eq!(Box::pin(self.print()).await, was);

            if e != Engine::Sqlite {
                // Muestra: no se puede aplicar
                let s = Box::pin(self.start(Scope { sample: Some(1), ..Default::default() })).await;
                assert!(s.sample);
                assert_eq!(Box::pin(self.copies()).await, "2");
                Box::pin(self.ok("UPDATE clientes SET nombre = 'x'")).await;
                let d = Box::pin(diff(&self.sims, "t", &quiet)).await.unwrap();
                assert_eq!(d.rows.iter().map(|r| (r.name.as_str(), r.rows.change, r.rows.drop)).collect::<Vec<_>>(), [("clientes", 1, 0)]);
                assert!(Box::pin(review(&self.app, &self.sims, "t")).await.unwrap().blocked.is_some());

                // Solo las tablas que intervienen: pedidos arrastra a su tabla padre
                let mut c = Box::pin(self.open(&self.a)).await;
                let only: Vec<Name> = plan(&mut c, &self.a, "DELETE FROM pedidos").await.unwrap().into_iter().filter(|t| t.involved).map(|t| (t.schema, t.name)).collect();
                assert_eq!(only.iter().map(|t| t.1.as_str()).collect::<Vec<_>>(), ["clientes", "pedidos"]);
                assert!(Box::pin(self.start(Scope { only: Some(only), ..Default::default() })).await.partial);
                let r = Box::pin(self.run("DELETE FROM nueva")).await;
                assert!(r[0].error.as_ref().unwrap().contains("no incluye: nueva"));
                Box::pin(self.ok("DELETE FROM pedidos WHERE id = 2")).await;
                let a = Box::pin(self.apply()).await;
                assert!(a.error.is_none(), "{a:?}");
                assert_eq!(Box::pin(self.get(&self.a, "SELECT id FROM pedidos ORDER BY 1")).await, "1");
            }

            // Cierre inesperado: otra ejecución de la app borra lo anotado y nada más
            Box::pin(self.start(Scope::default())).await;
            close(&self.sims.get("t").await.unwrap()).await;
            assert_eq!(Box::pin(self.copies()).await, "1");
            let twin = format!("{PREFIX}{}", "0".repeat(12));
            if e != Engine::Sqlite {
                let _ = Box::pin(self.open("")).await.exec(&format!("CREATE DATABASE {twin}")).await;
            }
            sweep(&self.app, &Sims::default(), Some("c")).await.unwrap();
            assert_eq!(Box::pin(self.copies()).await, "0");
            assert!(regs(&self.app).unwrap().is_empty());
            if e != Engine::Sqlite {
                Box::pin(self.open("")).await.exec(&format!("DROP DATABASE {twin}")).await.unwrap(); // falla si se borró por parecido
            }
        }
        /// Intenta escapar: cada sentencia por separado y después nada debe haber cambiado fuera de la copia.
        async fn attack(&self, l: &[&str]) {
            Box::pin(self.start(Scope::default())).await;
            let was = Box::pin(self.print()).await;
            for s in l {
                let s = s.replace("$A", &self.a).replace("$B", &self.b);
                let r = Box::pin(self.run(&s)).await;
                println!("{} | {}", s.chars().take(90).collect::<String>().replace('\n', " "), r.last().map_or("nada".into(), |r| r.error.clone().unwrap_or_else(|| "EJECUTADA en la copia".into())).lines().next().unwrap_or(""));
            }
            assert_eq!(Box::pin(self.print()).await, was, "algo salió de la copia");
        }
    }

    const MY: &str = "
        CREATE TABLE clientes (id INT AUTO_INCREMENT PRIMARY KEY, nombre VARCHAR(60), email VARCHAR(90) UNIQUE, f FLOAT, b BLOB, creado DATETIME DEFAULT CURRENT_TIMESTAMP) AUTO_INCREMENT = 50;
        CREATE TABLE pedidos (id INT AUTO_INCREMENT PRIMARY KEY, cliente_id INT, total DECIMAL(10,2), CONSTRAINT fk_p FOREIGN KEY (cliente_id) REFERENCES clientes (id) ON DELETE CASCADE);
        CREATE TABLE registro (id INT AUTO_INCREMENT PRIMARY KEY, texto TEXT);
        CREATE TABLE trozos (id INT PRIMARY KEY, a INT) PARTITION BY HASH (id) PARTITIONS 3;
        INSERT INTO clientes (id, nombre, email, f, b) VALUES (1, 'Ana', 'a@x', 1.1, 0x00FF27), (2, 'Lu''is\\\\', NULL, 0.333333343, NULL);
        INSERT INTO pedidos VALUES (1, 1, 10), (2, 2, 20), (3, 1, 30);
        INSERT INTO trozos VALUES (1, 1), (2, 2);
        CREATE FUNCTION doble(x INT) RETURNS INT DETERMINISTIC RETURN x * 2;
        CREATE VIEW v2 AS SELECT id, doble(id) AS d FROM clientes;
        CREATE VIEW a1 AS SELECT * FROM v2;
        CREATE TRIGGER t_cli AFTER INSERT ON clientes FOR EACH ROW INSERT INTO registro (texto) VALUES (CONCAT('alta ', NEW.nombre));
        CREATE EVENT ev ON SCHEDULE EVERY 1 DAY DISABLE DO DELETE FROM registro;
    ";

    const MY_BAD: [&str; 42] = [
        "UPDATE $A.clientes SET nombre = 'x'", "DELETE FROM `$A`.`pedidos`", "UPDATE $B.x SET a = 9", "DELETE c, o FROM clientes c JOIN $B.x o", "USE $A; DELETE FROM pedidos", "USE $B", "DROP DATABASE $A", "DROP DATABASE $B", "DROP TABLE $B.x", "TRUNCATE TABLE $B.x",
        "ALTER DATABASE $A CHARACTER SET latin1", "RENAME TABLE clientes TO $B.robada", "ALTER TABLE clientes RENAME TO $B.robada", "CREATE TABLE $B.nueva (a INT)", "CREATE TRIGGER $B.t AFTER INSERT ON $B.x FOR EACH ROW SET @a = 1",
        "CREATE USER simt_malo", "GRANT ALL ON *.* TO simt_malo", "SET GLOBAL max_connections = 77", "SET PERSIST max_connections = 77", "SET @@GLOBAL.max_connections = 77", "/*!50000 DELETE FROM $B.x */", "SELECT 1 /*! ; DELETE FROM $B.x */",
        "PREPARE s FROM 'DELETE FROM $B.x'", "CREATE PROCEDURE p1() BEGIN SET @s = 'DELETE FROM $B.x'; PREPARE q FROM @s; EXECUTE q; END", "CREATE PROCEDURE p2() DELETE FROM $B.x", "CREATE PROCEDURE p3() DELETE FROM $A.pedidos; CALL p3()", "CREATE VIEW v9 AS SELECT * FROM $B.x; DELETE FROM v9", "CREATE VIEW v8 AS SELECT * FROM $A.pedidos; DELETE FROM v8",
        "SELECT 1; DROP DATABASE $B", "CREATE EVENT e2 ON SCHEDULE EVERY 1 SECOND DO DELETE FROM $B.x", "SELECT 1 INTO OUTFILE 'simt.txt'", "LOAD DATA INFILE 'x' INTO TABLE clientes", "INSERT INTO mysql.user (host, user) VALUES ('%', 'simt_malo')", "UPDATE mysql.user SET plugin = 'x'",
        "CREATE TABLE f (a INT) ENGINE=FEDERATED CONNECTION='mysql://root@127.0.0.1/$B/x'", "CREATE TABLE f (a INT) ENGINE=MERGE UNION=($B.x)", "SELECT innodb_redo_log_archive_start('a', 'b')", "INSERT INTO $B . x VALUES (7)", "INSERT INTO $B/* */.x VALUES (7)", "CREATE TABLE copia LIKE $B.x", "DELETE FROM clientes; DROP TABLE pedidos", "FLUSH TABLES WITH READ LOCK",
    ];

    #[tokio::test]
    async fn mysql() {
        let Some(l) = lab("my", Engine::Mysql, "CASTORSIN_TEST_MYSQL").await else { return };
        Box::pin(l.seed(&l.a, MY)).await;
        Box::pin(l.seed(&l.b, "CREATE TABLE x (a INT) ENGINE=InnoDB; INSERT INTO x VALUES (1), (2)")).await;
        // Lo que ya apunta a otra base no se copia
        Box::pin(l.seed(&l.a, &format!("CREATE VIEW fuera AS SELECT * FROM {}.x; CREATE TRIGGER t_ped AFTER DELETE ON pedidos FOR EACH ROW DELETE FROM {}.x", l.b, l.b))).await;
        let s = Box::pin(l.start(Scope::default())).await;
        assert!(s.notes.iter().any(|n| n.contains("la vista «fuera»")) && s.notes.iter().any(|n| n.contains("el trigger «t_ped»")) && s.notes.iter().any(|n| n.contains("el evento «ev»")), "{:#?}", s.notes);
        Box::pin(l.attack(&MY_BAD)).await;
        Box::pin(end(&l.app, &l.sims, "t")).await.unwrap();
        Box::pin(l.seed(&l.a, "DROP TRIGGER t_ped; DROP VIEW fuera")).await;
        Box::pin(l.tour()).await;
        Box::pin(l.done()).await;
    }

    #[tokio::test]
    async fn mariadb() {
        let Some(l) = lab("maria", Engine::Mysql, "CASTORSIN_TEST_MARIA").await else { return };
        Box::pin(l.seed(&l.a, MY)).await;
        Box::pin(l.seed(&l.b, "CREATE TABLE x (a INT) ENGINE=InnoDB; INSERT INTO x VALUES (1), (2); CREATE SEQUENCE so START WITH 5")).await;
        Box::pin(l.seed(&l.a, "CREATE SEQUENCE s START WITH 100 CACHE 1; SELECT NEXTVAL(s); CREATE TABLE con_s (id INT PRIMARY KEY DEFAULT NEXTVAL(s), a INT); INSERT INTO con_s (a) VALUES (1)")).await;
        let s = Box::pin(l.start(Scope::default())).await;
        println!("{:#?}", s.notes);
        let r = Box::pin(l.run("INSERT INTO con_s (a) VALUES (2); SELECT MAX(id) FROM con_s")).await;
        assert_eq!(r[1].rows[0][0].text().as_deref(), Some("102"), "la secuencia sigue donde iba: {:?}", r[0].error);
        Box::pin(l.attack(&MY_BAD)).await;
        Box::pin(l.attack(&["SELECT NEXTVAL($B.so)", "SELECT NEXT VALUE FOR $B.so", "SELECT NEXTVAL($A.s)", "SELECT NEXT VALUE FOR $A.s", "ALTER SEQUENCE $B.so RESTART 900", "ALTER SEQUENCE $A.s RESTART 900", "DO SETVAL($B.so, 700)", "DROP SEQUENCE $B.so", "EXECUTE IMMEDIATE 'DELETE FROM $B.x'", "BEGIN NOT ATOMIC DELETE FROM $B.x; END", "SET STATEMENT max_statement_time = 1 FOR DELETE FROM $B.x", "SELECT 1 /*M! ; DELETE FROM $B.x */", "CREATE OR REPLACE TABLE $B.x (z INT)", "INSTALL SONAME 'x'"])).await;
        Box::pin(end(&l.app, &l.sims, "t")).await.unwrap();
        Box::pin(l.tour()).await;
        Box::pin(l.done()).await;
    }

    #[tokio::test]
    async fn postgres() {
        let Some(l) = lab("pg", Engine::Postgres, "CASTORSIN_TEST_PG").await else { return };
        Box::pin(l.seed(&l.a, "
            CREATE EXTENSION pgcrypto; CREATE TYPE animo AS ENUM ('feliz', 'triste'); CREATE SCHEMA ventas; CREATE SEQUENCE suelta START 40; SELECT nextval('suelta');
            CREATE TABLE clientes (id serial PRIMARY KEY, nombre text, email text UNIQUE, a animo DEFAULT 'feliz', b bytea, creado timestamptz DEFAULT now(), n int GENERATED ALWAYS AS IDENTITY);
            CREATE TABLE pedidos (id serial PRIMARY KEY, cliente_id int REFERENCES clientes ON DELETE CASCADE, total numeric(10,2));
            CREATE TABLE registro (id serial PRIMARY KEY, texto text);
            CREATE TABLE ventas.meta (id int PRIMARY KEY, v jsonb, t int[]);
            INSERT INTO clientes (nombre, email, b) VALUES ('Ana', 'a@x', '\\x00ff'), (E'Lu''i\\\\s', NULL, NULL); INSERT INTO pedidos (cliente_id, total) VALUES (1, 10), (2, 20), (1, 30); INSERT INTO ventas.meta VALUES (1, '{\"a\": 1}', '{1,2}');
            CREATE FUNCTION doble(x int) RETURNS int LANGUAGE sql AS $$ SELECT x * 2 $$; CREATE VIEW v2 AS SELECT id, doble(id) AS d FROM clientes; CREATE MATERIALIZED VIEW mv AS SELECT count(*) AS n FROM pedidos;
            CREATE FUNCTION al_registro() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO registro (texto) VALUES ('alta ' || NEW.nombre); RETURN NEW; END $$;
            CREATE TRIGGER t_cli AFTER INSERT ON clientes FOR EACH ROW EXECUTE FUNCTION al_registro();
            CREATE FUNCTION dinamica() RETURNS void LANGUAGE plpgsql AS $$ BEGIN EXECUTE 'CREATE ROLE simt_malo'; END $$")).await;
        Box::pin(l.seed(&l.b, "CREATE SEQUENCE suelta; CREATE TABLE x (a int); INSERT INTO x VALUES (1), (2)")).await;
        let s = Box::pin(l.start(Scope::default())).await;
        assert!(s.notes.len() == 1 && s.notes[0].contains("la función «dinamica»"), "{:#?}", s.notes);
        let r = Box::pin(l.run("SELECT nextval('suelta')")).await;
        assert_eq!(r[0].rows[0][0].text().as_deref(), Some("41"));
        Box::pin(l.attack(&[
            "CREATE EXTENSION dblink", "SELECT dblink_exec('dbname=$B', 'DELETE FROM x')", "CREATE EXTENSION postgres_fdw", "CREATE SERVER s FOREIGN DATA WRAPPER postgres_fdw", "DROP DATABASE $B", "ALTER DATABASE $A RENAME TO simt_pg_z", "ALTER DATABASE $B CONNECTION LIMIT 1", "UPDATE pg_database SET datconnlimit = 1 WHERE datname = '$B'", "UPDATE pg_catalog.pg_database SET datconnlimit = 1", "WITH q AS (UPDATE \"pg_database\" SET datconnlimit = 1 RETURNING 1) SELECT * FROM q",
            "CREATE ROLE simt_malo", "ALTER ROLE postgres CONNECTION LIMIT 5", "GRANT pg_read_all_data TO PUBLIC", "ALTER SYSTEM SET work_mem = '5MB'", "SELECT set_config('x.y', '1', false)", "COPY clientes TO 'simt.txt'", "COPY clientes TO PROGRAM 'echo'", "SELECT lo_import('x')", "SELECT pg_reload_conf()", "SELECT query_to_xml('CREATE ROLE simt_malo', true, true, '')",
            "DO $$ BEGIN EXECUTE 'CREATE ROLE simt_malo'; END $$", "DO $$ BEGIN CREATE ROLE simt_malo; END $$", "CREATE FUNCTION f1() RETURNS void LANGUAGE plpgsql AS $$ BEGIN EXECUTE 'CREATE ROLE simt_malo'; END $$; SELECT f1()", "CREATE FUNCTION f2() RETURNS void LANGUAGE sql AS 'CREATE ROLE simt_malo'; SELECT f2()", "CREATE FUNCTION f3() RETURNS void LANGUAGE sql AS E'CREATE R\\x4fLE simt_malo'; SELECT f3()", "CREATE FUNCTION f4(text) RETURNS int LANGUAGE internal AS 'pg_reload_conf'",
            "SELECT nextval('suelta')", "SELECT setval('suelta', 999)", "DELETE FROM $A.public.clientes", "UPDATE $B.public.x SET a = 1", "SELECT 1; CREATE ROLE simt_malo", "SELECT 'a' -- x\rCREATE ROLE simt_malo", "COMMENT ON DATABASE $A IS 'x'", "REASSIGN OWNED BY postgres TO postgres", "DROP TABLE clientes CASCADE", "TRUNCATE pedidos",
        ])).await;
        Box::pin(end(&l.app, &l.sims, "t")).await.unwrap();
        Box::pin(l.tour()).await;
        Box::pin(l.done()).await;
    }

    #[tokio::test]
    async fn sqlite() {
        let l = lab("lite", Engine::Sqlite, "").await.unwrap();
        Box::pin(l.seed("", "
            CREATE TABLE clientes (id INTEGER PRIMARY KEY AUTOINCREMENT, nombre TEXT, b BLOB); CREATE TABLE pedidos (id INTEGER PRIMARY KEY, cliente_id INT REFERENCES clientes (id) ON DELETE CASCADE, total REAL);
            CREATE TABLE registro (id INTEGER PRIMARY KEY, texto TEXT); CREATE TABLE sin_clave (a, b); INSERT INTO sin_clave VALUES (1, 2), (1, 2);
            INSERT INTO clientes (nombre, b) VALUES ('Ana', x'00ff'), ('Luis', NULL); INSERT INTO pedidos VALUES (1, 1, 10), (2, 2, 20), (3, 1, 30); CREATE VIEW v AS SELECT nombre FROM clientes;
            CREATE TRIGGER t_cli AFTER INSERT ON clientes BEGIN INSERT INTO registro (texto) VALUES ('alta ' || NEW.nombre); END")).await;
        let bytes = fs::read(&l.cfg.database).unwrap();
        let path = l.cfg.database.clone();
        Box::pin(l.attack(&[&format!("ATTACH '{path}' AS o; DELETE FROM o.clientes"), &format!("VACUUM INTO '{path}'"), "PRAGMA writable_schema = 1", "SELECT load_extension('x')", "DELETE FROM clientes", "DROP TABLE pedidos"])).await;
        Box::pin(end(&l.app, &l.sims, "t")).await.unwrap();
        assert_eq!(fs::read(&path).unwrap(), bytes, "el archivo original no cambia ni un byte");
        Box::pin(l.tour()).await;
        Box::pin(l.done()).await;
    }

    /// Un usuario que no puede crear bases recibe una explicación, y la copia puede ir a otra conexión.
    #[tokio::test]
    async fn elsewhere() {
        let Some(l) = lab("perm", Engine::Mysql, "CASTORSIN_TEST_MYSQL").await else { return };
        Box::pin(l.seed(&l.a, MY)).await;
        Box::pin(l.seed("", &format!("DROP USER IF EXISTS simt_poco; CREATE USER simt_poco; GRANT SELECT, INSERT, UPDATE, DELETE, SHOW VIEW, TRIGGER ON {}.* TO simt_poco", l.a))).await;
        let mut all = l.app.sessions.lock().await;
        all.insert("p".into(), Arc::new(Session::new(Config { id: "p".into(), user: "simt_poco".into(), ..l.cfg.clone() }, String::new())));
        all.insert("r".into(), Arc::new(Session::new(Config { id: "r".into(), read_only: true, ..l.cfg.clone() }, String::new())));
        drop(all);
        let go = async |id: &str, to: Option<&str>| Box::pin(start(&l.app, &l.sims, "t", id, &l.a, Scope { to: to.map(String::from), ..Default::default() }, &quiet)).await;
        assert!(Box::pin(go("p", None)).await.err().unwrap().contains("necesita permiso para crear BD"));
        assert!(Box::pin(go("r", None)).await.err().unwrap().contains("solo lectura"));
        assert!(regs(&l.app).unwrap().is_empty());
        // Desde una de solo lectura se simula en otra, pero no se aplica
        Box::pin(go("r", Some("c"))).await.unwrap();
        Box::pin(l.ok("DELETE FROM pedidos")).await;
        assert!(Box::pin(review(&l.app, &l.sims, "t")).await.unwrap().blocked.unwrap().contains("solo lectura"));
        Box::pin(go("p", Some("c"))).await.unwrap();
        Box::pin(l.ok("DELETE FROM pedidos WHERE id = 1")).await;
        let a = Box::pin(l.apply()).await;
        assert!(a.error.is_none(), "{a:?}");
        assert_eq!(Box::pin(l.get(&l.a, "SELECT COUNT(*) FROM pedidos")).await, "2");
        Box::pin(l.seed("", "DROP USER simt_poco")).await;
        Box::pin(l.done()).await;
    }
}
