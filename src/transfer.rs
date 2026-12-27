//! Copia de tablas o bases enteras a otra base u otro servidor.
use crate::{
    compare::{by_dependency, orphans, Side},
    db::{col, Conn, Engine, Res, Session},
    ddl::{definition, ident, lit, pg_comment, qualified},
    io::{self, dump_lit, insert_shape, Rows},
    jobs::{self, Job, Meter, Use},
    schema::{self, Column, TableRef},
    split,
    translate::{self, Enums, Kind},
    App, Place,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};
use tauri::State;

#[derive(Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Exists {
    Skip,
    Replace,
    Append,
    /// Añadir solo las filas cuya clave no esté.
    Missing,
    /// Añadir, y sustituir las filas que repitan clave.
    Upsert,
    /// Vaciar la tabla antes de copiar, sin tocar su estructura.
    Refill,
}

#[derive(Deserialize)]
pub struct Options {
    /// (esquema, nombre); vacío = todo.
    only: Vec<(String, String)>,
    structure: bool,
    data: bool,
    exists: Exists,
    /// Crear la base de destino.
    create: bool,
    /// Con `create`: si la base ya existe, guardarla en una copia y borrarla antes.
    #[serde(default)]
    drop: bool,
    /// Solo comprobar: devuelve lo que se haría sin tocar nada.
    dry: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Create,
    Replace,
    /// Vaciar y volver a llenar, sin tocar la estructura.
    Refill,
    Append,
    Skip,
}

#[derive(Debug, Serialize)]
pub struct Item {
    #[serde(skip)]
    src: TableRef,
    #[serde(skip)]
    dst: TableRef,
    schema: String,
    name: String,
    view: bool,
    action: Action,
    rows: u64,
    /// Filas que tiene el origen, según su catálogo.
    #[serde(skip)]
    size: Option<u64>,
}

#[derive(Debug, Default, Serialize)]
pub struct Report {
    pub items: Vec<Item>,
    pub rows: u64,
    pub notes: Vec<String>,
    /// Copia de la base que se borró para crearla de nuevo.
    pub backup: Option<String>,
}

#[tauri::command]
pub async fn transfer(app: State<'_, App>, win: tauri::Window, tab: String, from: Place, to: Place, options: Options) -> Res<Report> {
    let (sa, sb) = (app.session(&from.id).await?, app.writable(&to.id).await?);
    let how = if options.create && options.drop { Use::Drop } else { Use::Write };
    let job = app.jobs.start(&tab, None, &[(&sa, &format!("{tab}:src"), &from.db, Use::Read), (&sb, &tab, &to.db, how)])?;
    jobs::apart(carry(&app, &win, &job, (&sa, &sb), tab, from, to, options))
}

async fn carry(app: &App, win: &tauri::Window, job: &Job, (sa, sb): (&Session, &Session), tab: String, from: Place, to: Place, options: Options) -> Res<Report> {
    let e = sb.cfg.engine;
    let dir = app.file.with_file_name("copias");
    let mut backup = None;
    if options.create {
        if e == Engine::Sqlite {
            return Err("En SQLite cada base de datos es un archivo: crea el archivo y elígelo como destino.".into());
        }
        if to.db.trim().is_empty() {
            return Err("Escribe el nombre de la base de datos nueva.".into());
        }
        if exists(sb, &tab, &to.db).await? {
            if !options.drop {
                return Err(format!("Ya existe una base de datos llamada «{}». Elígela como destino o usa otro nombre.", to.db));
            }
            if !options.dry {
                job.meter.say("Guardando una copia de seguridad");
                crate::versions::auto(app, win, &to.id, &to.db, "Antes de borrar la base de datos para copiarla de nuevo").await;
            }
            backup = clear_base((sa, &from.db), (sb, &to.db), &tab, &dir, options.dry, &job.meter).await?;
        }
        if !options.dry {
            admin(sb, &tab, &format!("CREATE DATABASE {}", ident(e, &to.db))).await.map_err(|m| format!("{m}{}", kept(&backup)))?;
        }
    }
    if !options.dry && !options.create {
        crate::versions::auto(app, win, &to.id, &to.db, "Antes de copiar tablas desde otra base de datos").await;
    }
    let src = format!("{tab}:src");
    let (la, lb) = (sa.slot(&src).await, sb.slot(&tab).await);
    let r = async {
        let mut ga = sa.ready(&la, &from.db).await?;
        // Al comprobar, la base nueva todavía no existe
        let mut gb = sb.ready(&lb, if options.create && options.dry { "" } else { &to.db }).await?;
        let mut a = Side { db: &from.db, c: &mut ga.as_mut().unwrap().0 };
        let mut b = Side { db: &to.db, c: &mut gb.as_mut().unwrap().0 };
        // Si se pidió antes de conectar, los huecos no se enteraron
        job.meter.check().map_err(|why| Failure { why, after: UNTOUCHED.into(), stopped: true })?;
        let stopped = std::sync::atomic::AtomicBool::new(false);
        let say = |text: &str| {
            job.meter.say(text);
            if la.stopped() || lb.stopped() {
                la.resume(); // lo que venga después es deshacer
                lb.resume();
                stopped.store(true, std::sync::atomic::Ordering::Relaxed);
                return Err("Cancelado.".to_string());
            }
            Ok(())
        };
        let r = copy(&mut a, &mut b, &options, &dir, &job.meter, &say).await;
        r.map_err(|f| Failure { stopped: stopped.into_inner() || la.stopped() || lb.stopped(), ..f })
    }
    .await;
    sa.close(&src).await;
    sb.close(&tab).await;
    let saved = kept(&backup);
    r.map(|rep| Report { backup, ..rep }).map_err(|m| match (m.stopped, options.create && !options.dry) {
        (true, false) => format!("Copia cancelada. {}", m.after),
        (true, true) => format!("Copia cancelada. La base de datos «{}» se creó y quedó vacía.{saved}", to.db),
        (false, true) => format!("{}. La base de datos «{}» se creó y quedó vacía.{saved}", m.why.trim_end_matches('.'), to.db),
        (false, false) if m.after.is_empty() => m.why,
        (false, false) => format!("{}. {}", m.why.trim_end_matches('.'), m.after),
    })
}

fn kept(backup: &Option<String>) -> String {
    backup.as_ref().map_or(String::new(), |p| format!(" Lo que tenía está guardado en {p}."))
}

/// Ejecuta una orden sobre el servidor, fuera de cualquier base que se vaya a crear o borrar.
async fn admin(s: &Session, tab: &str, sql: &str) -> Res<()> {
    let key = format!("{tab}:new");
    let slot = s.slot(&key).await;
    let r = async { s.ready(&slot, "").await?.as_mut().unwrap().0.exec(sql).await }.await;
    s.close(&key).await;
    r
}

async fn exists(s: &Session, tab: &str, db: &str) -> Res<bool> {
    let key = format!("{tab}:new");
    let slot = s.slot(&key).await;
    let r = async { schema::databases(&mut s.ready(&slot, "").await?.as_mut().unwrap().0).await }.await;
    s.close(&key).await;
    Ok(r?.iter().any(|d| same_name(s.cfg.engine, d, db)))
}

/// Borra una base que se va a crear de nuevo, después de guardarla entera en `dir`. Al comprobar, solo mira que se pueda.
async fn clear_base(from: (&Session, &str), to: (&Session, &str), tab: &str, dir: &Path, dry: bool, m: &Meter) -> Res<Option<String>> {
    let ((sa, da), (sb, db)) = (from, to);
    let e = sb.cfg.engine;
    if e == Engine::Mysql && ["information_schema", "mysql", "performance_schema", "sys"].contains(&db.to_ascii_lowercase().as_str()) {
        return Err(format!("«{db}» es una base de datos del propio servidor y no se puede borrar."));
    }
    let src = format!("{tab}:src");
    let r = async {
        let (la, lb) = (sa.slot(&src).await, sb.slot(tab).await);
        let (mut ga, mut gb) = (sa.ready(&la, da).await?, sb.ready(&lb, db).await?);
        let (mut a, mut b) = (Side { db: da, c: &mut ga.as_mut().unwrap().0 }, Side { db, c: &mut gb.as_mut().unwrap().0 });
        if same_place(&mut a, &mut b).await? {
            return Err("El origen y el destino son la misma base de datos. Elige otro destino.".to_string());
        }
        if dry {
            return Ok(None);
        }
        crate::compare::copy(&mut b, dir, &format!("{db} antes de reemplazar")).await.map(Some)
    }
    .await;
    sa.close(&src).await;
    sb.close(tab).await;
    let path = r?;
    if !dry {
        m.check().map_err(|_| format!("Copia cancelada. {UNTOUCHED}{}", kept(&path)))?;
        sb.close_all().await; // PostgreSQL no borra una base con conexiones abiertas
        admin(sb, tab, &format!("DROP DATABASE {}", ident(e, db))).await.map_err(|m| format!("No se pudo borrar «{db}», que sigue como estaba. {m}"))?;
    }
    Ok(path)
}

/// Fallo y estado en que quedó el destino.
#[derive(Debug)]
pub struct Failure {
    pub why: String,
    pub after: String,
    pub stopped: bool,
}
impl From<String> for Failure {
    fn from(why: String) -> Self {
        Failure { why, after: String::new(), stopped: false }
    }
}

/// Anuncia lo que se hace; falla si se pidió detenerlo.
type Say<'a> = &'a (dyn Fn(&str) -> Res<()> + Send + Sync);

const UNTOUCHED: &str = "No se copió nada: el destino quedó como estaba.";

fn same_name(e: Engine, a: &str, b: &str) -> bool {
    if e == Engine::Postgres { a == b } else { a.eq_ignore_ascii_case(b) }
}

fn pair(t: &TableRef) -> (String, String) {
    (t.schema.clone(), t.name.clone())
}

/// Dice si los dos lados son la misma base, aunque se abran con conexiones distintas.
async fn same_place(a: &mut Side<'_>, b: &mut Side<'_>) -> Res<bool> {
    let e = a.c.engine();
    if e != b.c.engine() {
        return Ok(false);
    }
    let q = match e {
        Engine::Mysql => "SELECT concat_ws('|', @@hostname, @@port, @@datadir)",
        Engine::Postgres => "SELECT concat_ws('|', current_database(), pg_postmaster_start_time(), current_setting('port'))",
        Engine::Sqlite => "SELECT file FROM pragma_database_list WHERE name = 'main'",
    };
    let (x, y) = (a.c.texts(q).await?, b.c.texts(q).await?);
    if e == Engine::Sqlite {
        let real = |r: &Vec<Vec<Option<String>>>| r.first().and_then(|r| r[0].as_ref()).and_then(|p| std::fs::canonicalize(p).ok());
        return Ok(real(&x).is_some() && real(&x) == real(&y));
    }
    Ok(x == y && (e == Engine::Postgres || same_name(e, a.db, b.db)))
}

pub async fn copy(a: &mut Side<'_>, b: &mut Side<'_>, o: &Options, dir: &Path, m: &Meter, say: Say<'_>) -> Result<Report, Failure> {
    a.prepare().await?;
    b.prepare().await?;
    b.c.maria().await?;
    b.c.adapted.clear();
    let fresh = o.create && o.dry;
    if !fresh && same_place(a, b).await? {
        return Err("El origen y el destino son la misma base de datos. Elige otro destino.".to_string().into());
    }
    say("Comprobando el destino")?;
    let mut rep = plan(a, b, o, fresh).await?;
    let builds = if a.c.engine() == b.c.engine() { vec![] } else { build(a, b, &mut rep, fresh).await? };
    if o.dry {
        return Ok(rep);
    }
    if rep.items.iter().all(|i| i.action == Action::Skip) {
        return Err("No hay nada que copiar con estas opciones.".to_string().into());
    }
    let eb = b.c.engine();
    let mut undo = Undo::default();
    let replaced: Vec<_> = rep.items.iter().filter(|i| i.action == Action::Replace).map(|i| pair(&i.dst)).collect();
    if eb == Engine::Mysql && !replaced.is_empty() {
        // MySQL no puede deshacer un DROP: si algo falla se recupera desde esta copia
        say("Guardando las tablas que se van a reemplazar")?;
        std::fs::create_dir_all(dir).map_err(|e| format!("No se pudo crear la carpeta de copias: {e}"))?;
        let path = dir.join(format!("antes-de-copiar-{}.sql", uuid::Uuid::new_v4()));
        io::dump(b.c, b.db, &path, &replaced, true, true).await?;
        undo.backup = Some(path);
        b.prepare().await?;
    }
    let r = run(a, b, o, &mut rep, &builds, &mut undo, m, say).await;
    if r.is_err() {
        let _ = say("Deshaciendo los cambios");
        m.seal();
    }
    let _ = a.c.exec("ROLLBACK").await;
    let after = match (&r, eb) {
        (Ok(()), _) => String::new(),
        (Err(_), Engine::Mysql) => {
            let _ = b.c.exec("ROLLBACK").await;
            
            undo.back(b, &replaced).await
        }
        (Err(_), _) => {
            let _ = b.c.exec("ROLLBACK").await;
            UNTOUCHED.into()
        }
    };
    if eb == Engine::Sqlite {
        b.c.exec("PRAGMA foreign_keys = ON").await?;
    }
    if after.is_empty() || after == UNTOUCHED {
        undo.backup.iter().for_each(|p| drop(std::fs::remove_file(p)));
    }
    r.map_err(|why| Failure { why, after, stopped: false })?;
    rep.notes.append(&mut b.c.adapted);
    Ok(rep)
}

/// Lo que hay que revertir a mano en MySQL.
#[derive(Default)]
struct Undo {
    made: Vec<(TableRef, bool)>,
    dropped: bool,
    backup: Option<std::path::PathBuf>,
}

impl Undo {
    async fn back(&self, b: &mut Side<'_>, replaced: &[(String, String)]) -> String {
        let r: Res<()> = async {
            b.c.exec("SET FOREIGN_KEY_CHECKS = 0").await?;
            for (t, view) in self.made.iter().rev() {
                b.c.exec(&format!("DROP {} IF EXISTS {}", if *view { "VIEW" } else { "TABLE" }, qualified(Engine::Mysql, t))).await?;
            }
            if let (true, Some(p)) = (self.dropped, &self.backup) {
                if let Some(m) = io::run_file(b.c, p).await?.error {
                    return Err(m);
                }
            }
            Ok(())
        }
        .await;
        match (r, &self.backup) {
            (Ok(()), _) => UNTOUCHED.into(),
            (Err(m), Some(p)) if self.dropped => {
                let names = replaced.iter().map(|t| format!("«{}»", t.1)).collect::<Vec<_>>().join(", ");
                format!("No se pudo devolver el destino a su estado anterior ({m}). Las tablas {names} están a salvo en {}: ejecuta ese archivo para recuperarlas.", p.display())
            }
            (Err(m), _) => format!("Quedaron tablas a medias en el destino y no se pudieron quitar ({m})."),
        }
    }
}

/// Decide qué hacer con cada objeto, sin tocar nada.
async fn plan(a: &mut Side<'_>, b: &mut Side<'_>, o: &Options, fresh: bool) -> Res<Report> {
    if !o.structure && !o.data {
        return Err("Elige copiar la estructura, los datos o ambos.".into());
    }
    let (ea, eb) = (a.c.engine(), b.c.engine());
    let mut rep = Report::default();
    let mut objs = schema::objects(a.c, a.db).await?;
    if !o.only.is_empty() {
        if let Some(x) = o.only.iter().find(|x| !objs.iter().any(|t| t.schema == x.0 && t.name == x.1)) {
            return Err(format!("«{}» ya no existe en el origen.", x.1));
        }
        objs.retain(|t| o.only.iter().any(|x| t.schema == x.0 && t.name == x.1));
    }
    if ea == Engine::Postgres {
        // Las filas de una partición ya salen por su tabla madre
        let r = a.c.texts("SELECT n.nspname, c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relispartition OR c.relkind = 'f'").await?;
        let odd: HashSet<_> = r.into_iter().map(|r| (r[0].clone().unwrap_or_default(), r[1].clone().unwrap_or_default())).collect();
        let n = objs.len();
        objs.retain(|t| !odd.contains(&(t.schema.clone(), t.name.clone())));
        if objs.len() < n {
            rep.notes.push("Las particiones se copian dentro de su tabla principal y las tablas externas se omiten.".into());
        }
    }
    if ea != eb {
        let views = objs.iter().filter(|t| t.view).map(|t| format!("«{}»", t.name)).collect::<Vec<_>>();
        if !views.is_empty() {
            rep.notes.push(format!("Las vistas no se traducen entre motores: {}.", views.join(", ")));
        }
        objs.retain(|t| !t.view);
    }
    let there = if fresh { vec![] } else { schema::objects(b.c, b.db).await? };
    for t in objs {
        let schema = if ea == eb { t.schema.clone() } else if eb == Engine::Postgres { "public".into() } else { String::new() };
        if let Some(x) = rep.items.iter().find(|i| i.dst.schema == schema && same_name(eb, &i.dst.name, &t.name)) {
            return Err(format!("«{}.{}» y «{}.{}» se llamarían igual en el destino. Cópialas por separado.", x.schema, x.name, t.schema, t.name));
        }
        let hit = there.iter().find(|d| d.schema == schema && same_name(eb, &d.name, &t.name));
        let action = match hit {
            Some(_) if o.exists == Exists::Skip => Action::Skip,
            Some(d) if d.view != t.view => return Err(format!("En el destino, «{}» es una {} y no se puede sustituir por una {}.", d.name, if d.view { "vista" } else { "tabla" }, if t.view { "vista" } else { "tabla" })),
            _ if !o.structure && (hit.is_none() || t.view) => {
                rep.notes.push(format!("«{}» se omite: {}.", t.name, if t.view { "una vista no tiene datos propios" } else { "no existe en el destino y no se copia la estructura" }));
                Action::Skip
            }
            None => Action::Create,
            Some(_) if t.view => if o.exists == Exists::Replace { Action::Replace } else { Action::Skip },
            Some(_) if matches!(o.exists, Exists::Append | Exists::Missing | Exists::Upsert) => if o.data { Action::Append } else { Action::Skip },
            Some(_) if o.exists == Exists::Refill => if o.data { Action::Refill } else { Action::Skip },
            Some(_) => if o.structure { Action::Replace } else { Action::Refill },
        };
        rep.items.push(Item {
            src: TableRef { db: a.db.into(), schema: t.schema.clone(), name: t.name.clone() },
            dst: TableRef { db: b.db.into(), schema, name: hit.map_or(t.name.clone(), |d| d.name.clone()) },
            schema: t.schema,
            name: t.name,
            view: t.view,
            action,
            rows: 0,
            size: t.rows.and_then(|n| n.try_into().ok()),
        });
    }
    if eb == Engine::Postgres && rep.items.iter().any(|i| i.action == Action::Refill) {
        // Vaciar una tabla borraría en cascada filas de otras que no se van a copiar
        for t in schema::tables(b.c, b.db).await? {
            let mine = rep.items.iter().any(|i| i.action == Action::Refill && i.dst.name == t.name && i.dst.schema == t.schema);
            for f in t.fks.iter().filter(|f| !mine && !["NO ACTION", "RESTRICT"].contains(&f.on_delete.as_str())) {
                if rep.items.iter().any(|i| i.action == Action::Refill && i.dst.name == f.ref_table && i.dst.schema == *(if f.ref_schema.is_empty() { &t.schema } else { &f.ref_schema })) {
                    return Err(format!("Vaciar «{}» también cambiaría filas de «{}», que no está en la copia. Inclúyela o elige otra opción.", f.ref_table, t.name));
                }
            }
        }
    }
    Ok(rep)
}

/// Sentencias que crean una tabla traducida: antes y después de sus filas.
pub struct Build {
    pub src: TableRef,
    pub dst: TableRef,
    pub before: Vec<String>,
    pub after: Vec<String>,
    /// Lo mismo por piezas, ya con los tipos y nombres del destino.
    pub cols: Vec<(Column, Kind)>,
    pub pk: Vec<String>,
    pub idx: Vec<schema::Index>,
    pub fks: Vec<schema::ForeignKey>,
}

/// Todas las tablas de A como serían en el motor de B, y lo que no se puede traducir. Las que B ya tiene conservan su nombre y su esquema.
pub async fn translated(a: &mut Side<'_>, b: &mut Side<'_>, from: &[(String, String)], there: &[(String, String)]) -> Res<(Vec<Build>, Vec<String>)> {
    let e = b.c.engine();
    let mut rep = Report::default();
    for (schema, name) in from {
        let dst = twin(e, there, name).unwrap_or_else(|| (if e == Engine::Postgres { "public".into() } else { String::new() }, name.clone()));
        if let Some(x) = rep.items.iter().find(|i| pair(&i.dst) == dst || i.dst.schema == dst.0 && same_name(e, &i.dst.name, &dst.1)) {
            rep.notes.push(format!("«{schema}.{name}» no se compara: en la otra base de datos se llamaría igual que «{}.{}».", x.schema, x.name));
            continue;
        }
        rep.items.push(Item {
            src: TableRef { db: a.db.into(), schema: schema.clone(), name: name.clone() },
            dst: TableRef { db: b.db.into(), schema: dst.0, name: dst.1 },
            schema: schema.clone(),
            name: name.clone(),
            view: false,
            action: Action::Create,
            rows: 0,
            size: None,
        });
    }
    let l = build(a, b, &mut rep, false).await?;
    Ok((l, rep.notes))
}

/// Tabla de otra base que corresponde a `name`: primero en el esquema habitual y, si no, la única que se llame así.
pub fn twin(e: Engine, there: &[(String, String)], name: &str) -> Option<(String, String)> {
    let mut hit = there.iter().filter(|t| t.1 == name || same_name(e, &t.1, name));
    let l: Vec<_> = hit.by_ref().collect();
    l.iter().find(|t| t.0 == "public" || t.0.is_empty()).copied().or(if l.len() == 1 { Some(l[0]) } else { None }).cloned()
}

struct Draft {
    item: usize,
    cols: Vec<(Column, Kind)>,
    pk: Vec<String>,
    idx: Vec<schema::Index>,
    fks: Vec<schema::ForeignKey>,
}

/// Índices que no se pueden repetir tal cual en otro motor: parciales, por prefijo o de otra clase.
async fn odd_indexes(c: &mut Conn, t: &TableRef) -> Res<HashSet<String>> {
    let e = c.engine();
    let q = match e {
        Engine::Mysql => format!("SELECT INDEX_NAME FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = {} AND TABLE_NAME = {} AND (SUB_PART IS NOT NULL OR INDEX_TYPE NOT IN ('BTREE', 'HASH'))", lit(e, &t.db), lit(e, &t.name)),
        Engine::Postgres => format!("SELECT c.relname FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid JOIN pg_am m ON m.oid = c.relam WHERE i.indrelid = {}::regclass AND (i.indpred IS NOT NULL OR m.amname <> 'btree')", lit(e, &qualified(e, t))),
        Engine::Sqlite => format!("SELECT name FROM pragma_index_list({}) WHERE partial", lit(e, &t.name)),
    };
    Ok(c.texts(&q).await?.into_iter().filter_map(|r| r[0].clone()).collect())
}

/// Nombres libres en el destino: los índices de PostgreSQL y SQLite y las claves foráneas de MySQL son únicos en toda la base.
struct Names(HashSet<String>);

impl Names {
    async fn load(b: &mut Side<'_>, rep: &Report, fresh: bool) -> Res<Names> {
        let mut used = HashSet::new();
        if !fresh {
            let q = match b.c.engine() {
                Engine::Mysql => format!("SELECT CONSTRAINT_NAME, TABLE_NAME FROM information_schema.TABLE_CONSTRAINTS WHERE CONSTRAINT_SCHEMA = {} AND CONSTRAINT_TYPE = 'FOREIGN KEY'", lit(Engine::Mysql, b.db)),
                Engine::Postgres => "SELECT c.relname, coalesce(t.relname, '') FROM pg_class c LEFT JOIN pg_index i ON i.indexrelid = c.oid LEFT JOIN pg_class t ON t.oid = i.indrelid WHERE c.relnamespace = 'public'::regnamespace".into(),
                Engine::Sqlite => "SELECT name, tbl_name FROM sqlite_master".into(),
            };
            let gone = |t: &str| rep.items.iter().any(|i| i.action == Action::Replace && i.dst.name == t);
            used.extend(b.c.texts(&q).await?.into_iter().filter(|r| !gone(r[1].as_deref().unwrap_or(""))).filter_map(|r| r[0].as_ref().map(|n| n.to_lowercase())));
        }
        Ok(Names(used))
    }

    fn take(&mut self, want: &str) -> String {
        for n in 1.. {
            let end = if n == 1 { String::new() } else { format!("_{n}") };
            // 63 bytes es el límite de PostgreSQL, que recortaría el nombre sin avisar
            let name = format!("{}{end}", crate::output::clip(want, 63 - end.len()));
            if self.0.insert(name.to_lowercase()) {
                return name;
            }
        }
        unreachable!()
    }
}

/// Traduce las tablas que se van a crear en un motor distinto.
async fn build(a: &mut Side<'_>, b: &mut Side<'_>, rep: &mut Report, fresh: bool) -> Res<Vec<Build>> {
    let (ea, eb) = (a.c.engine(), b.c.engine());
    let my = eb == Engine::Mysql;
    let enums = translate::enums(a.c).await?;
    let mut notes = vec![];
    let mut drafts: Vec<Draft> = vec![];
    for (item, i) in rep.items.iter().enumerate().filter(|(_, i)| matches!(i.action, Action::Create | Action::Replace)) {
        let t = &i.src;
        let odd = odd_indexes(a.c, t).await?;
        let (mut pk, mut idx) = (vec![], vec![]);
        for x in schema::indexes(a.c, t).await? {
            if x.primary {
                pk = x.columns;
            } else if odd.contains(&x.name) || x.columns.iter().any(|c| c == "(expresión)" || c.is_empty()) {
                notes.push(format!("El índice «{}» de «{}» no tiene equivalente y se omite.", x.name, t.name));
            } else {
                idx.push(x);
            }
        }
        let cols = schema::columns(a.c, t).await?;
        if pk.is_empty() {
            // INTEGER PRIMARY KEY de SQLite no aparece como índice
            pk = cols.iter().filter(|c| c.pk).map(|c| c.name.clone()).collect();
        }
        let mut out = vec![];
        for c in cols {
            let first = translate::parse(ea, &c.ty, &enums);
            if first == Kind::Other && !c.ty.is_empty() {
                notes.push(format!("«{}.{}» ({}) se guarda como texto.", t.name, c.name, c.ty));
            }
            let (kind, note) = translate::settle(a.c, eb, t, &c.name, first).await?;
            notes.extend(note);
            if c.generated {
                notes.push(format!("«{}.{}» es una columna calculada: se copian sus valores, no la fórmula.", t.name, c.name));
            }
            if !c.on_update.is_empty() {
                notes.push(format!("«{}.{}» deja de actualizarse sola al modificar la fila.", t.name, c.name));
            }
            let serial = c.default.as_deref().is_some_and(|d| d.starts_with("nextval("));
            let rowid = ea == Engine::Sqlite && c.ty.eq_ignore_ascii_case("integer") && pk.len() == 1 && pk[0] == c.name;
            let mut auto = c.auto || serial || rowid;
            // MySQL: una sola por tabla y con índice. SQLite: solo si es la clave primaria
            let first_of = |l: &Vec<String>| l.first() == Some(&c.name);
            let fits = match eb {
                Engine::Mysql => (first_of(&pk) || idx.iter().any(|x| first_of(&x.columns))) && !out.iter().any(|(c, _): &(Column, Kind)| c.auto),
                Engine::Postgres => true,
                Engine::Sqlite => pk.len() == 1 && first_of(&pk),
            };
            if auto && !(fits && matches!(kind, Kind::Int(_))) {
                auto = false;
                notes.push(format!("«{}.{}» deja de ser autoincremental.", t.name, c.name));
            }
            let default = match c.default.as_deref().filter(|_| !auto && !serial && !c.generated) {
                None => None,
                Some(d) => {
                    let r = translate::default(ea, eb, &kind, d);
                    if r.is_none() {
                        notes.push(format!("El valor por defecto de «{}.{}» ({d}) no se traduce.", t.name, c.name));
                    }
                    r.filter(|d| d != "NULL")
                }
            };
            out.push((Column { name: c.name, nullable: c.nullable && !c.pk, default, auto, comment: c.comment, ..Default::default() }, kind));
        }
        drafts.push(Draft { item, cols: out, pk, idx, fks: schema::fks(a.c, t).await? });
    }

    // Relaciones: solo hacia tablas que estarán en el destino
    let there: Vec<String> = if fresh { vec![] } else { schema::objects(b.c, b.db).await?.into_iter().filter(|o| !o.view && (eb != Engine::Postgres || o.schema == "public")).map(|o| o.name).collect() };
    let all: HashMap<(String, String), String> = rep.items.iter().map(|i| (pair(&i.src), i.dst.name.clone())).collect();
    for d in &mut drafts {
        let me = &rep.items[d.item].src;
        d.fks.retain_mut(|f| {
            let space = if f.ref_schema.is_empty() || ea == Engine::Mysql { me.schema.clone() } else { f.ref_schema.clone() };
            let other_db = ea == Engine::Mysql && !f.ref_schema.is_empty();
            let copied = all.get(&(space, f.ref_table.clone())).filter(|n| rep.items.iter().any(|i| &i.dst.name == *n && (i.action != Action::Skip || there.contains(n))));
            match copied.cloned().or_else(|| there.iter().find(|n| same_name(eb, n, &f.ref_table)).cloned()).filter(|_| !other_db) {
                Some(n) => {
                    f.ref_table = n;
                    true
                }
                None => {
                    notes.push(format!("La relación de «{}» con «{}» se omite: esa tabla no está en el destino.", me.name, f.ref_table));
                    false
                }
            }
        });
    }
    // MySQL exige el mismo tipo en los dos extremos de una relación
    for _ in 0..3 {
        let kinds: HashMap<(String, String), Kind> = drafts.iter().flat_map(|d| d.cols.iter().map(|(c, k)| ((rep.items[d.item].dst.name.clone(), c.name.clone()), k.clone()))).collect();
        for d in &mut drafts {
            for f in &d.fks {
                for (x, y) in f.columns.iter().zip(&f.ref_columns) {
                    if let (Some(k), Some((_, mine))) = (kinds.get(&(f.ref_table.clone(), y.clone())), d.cols.iter_mut().find(|(c, _)| c.name == *x)) {
                        if matches!((k, &*mine), (Kind::Int(_) | Kind::BigUnsigned, Kind::Int(_) | Kind::BigUnsigned)) {
                            *mine = k.clone();
                        }
                    }
                }
            }
        }
    }

    let mut names = Names::load(b, rep, fresh).await?;
    for d in &drafts {
        names.0.insert(rep.items[d.item].dst.name.to_lowercase());
    }
    let target: HashSet<(String, String)> = drafts.iter().flat_map(|d| d.fks.iter().flat_map(|f| f.ref_columns.iter().map(|c| (f.ref_table.clone(), c.clone())))).collect();
    let mut out = vec![];
    for d in &mut drafts {
        let (src, dst) = (rep.items[d.item].src.clone(), rep.items[d.item].dst.clone());
        let mut width: HashMap<String, u32> = HashMap::new(); // bytes que ocupa cada columna en un índice de MySQL
        for (c, k) in &mut d.cols {
            let used = d.pk.contains(&c.name) || d.idx.iter().any(|x| x.columns.contains(&c.name)) || d.fks.iter().any(|f| f.columns.contains(&c.name)) || target.contains(&(dst.name.clone(), c.name.clone()));
            let mut len = None;
            if my && used {
                let long = matches!(k, Kind::Text | Kind::Interval | Kind::Other | Kind::Bytes) || matches!(k, Kind::Var(n) | Kind::Char(n) if *n > 768);
                if long {
                    let i = ident(ea, &c.name);
                    let f = if *k == Kind::Bytes { format!("length({i})") } else if ea == Engine::Postgres { format!("char_length({i}::text)") } else { format!("length({i})") };
                    let r = a.c.texts(&format!("SELECT max({f}) FROM {}", qualified(ea, &src))).await?;
                    let n: u32 = r[0][0].as_deref().and_then(|s| s.parse().ok()).unwrap_or(0);
                    len = [255, 768].into_iter().find(|m| n <= *m);
                    if *k != Kind::Bytes {
                        *k = Kind::Text;
                    }
                }
                width.insert(c.name.clone(), match (&*k, len) {
                    (Kind::Bytes, Some(n)) => n,
                    (_, Some(n)) => n * 4,
                    (_, None) if long => 9999,
                    (Kind::Json, _) => 9999,
                    (Kind::Char(n) | Kind::Var(n), _) => n * 4,
                    (Kind::Uuid, _) => 144,
                    _ => 8,
                });
                // Sin esto, MySQL trataría «Ñ» y «n» o «A» y «a» como claves repetidas
                if matches!(k, Kind::Text | Kind::Char(_) | Kind::Var(_) | Kind::Uuid | Kind::Interval | Kind::Other) && (len.is_some() || !long) {
                    c.collation = "utf8mb4_bin".into();
                }
                if let (Some(_), Some(v)) = (len, c.default.as_mut()) {
                    *v = v.trim_start_matches('(').trim_end_matches(')').into();
                }
            }
            c.ty = translate::render(eb, k, len);
        }
        let fits = |l: &[String]| l.iter().map(|c| width.get(c).copied().unwrap_or(8)).sum::<u32>() <= 3072;
        if my && !fits(&d.pk) {
            return Err(format!("La clave primaria de «{}» es demasiado larga para MySQL.", src.name));
        }
        let mut kept = vec![];
        for x in &d.idx {
            if my && !fits(&x.columns) {
                notes.push(format!("El índice «{}» de «{}» es demasiado largo para MySQL y se omite.", x.name, src.name));
                continue;
            }
            let own = if x.name.starts_with("sqlite_") { format!("{}_{}_key", dst.name, x.columns.join("_")) } else { x.name.clone() };
            let own = if my { crate::output::clip(&own, 63).to_string() } else { names.take(&own) };
            kept.push(schema::Index { name: own, ..x.clone() });
        }
        for f in &mut d.fks {
            let own = if ea == Engine::Sqlite { format!("{}_{}_fkey", dst.name, f.columns.join("_")) } else { f.name.clone() };
            f.name = if my { names.take(&own) } else { crate::output::clip(&own, 63).to_string() };
        }
        let (before, after) = statements(eb, &dst, &d.cols, &d.pk, &kept, &d.fks)?;
        out.push(Build { src, dst, before, after, cols: std::mem::take(&mut d.cols), pk: std::mem::take(&mut d.pk), idx: kept, fks: std::mem::take(&mut d.fks) });
    }
    rep.notes.extend(notes);
    Ok(out)
}

/// Lo que crea una tabla a partir de sus piezas: antes y después de sus filas.
pub fn statements(eb: Engine, dst: &TableRef, cols: &[(Column, Kind)], pk: &[String], idx: &[schema::Index], fks: &[schema::ForeignKey]) -> Res<(Vec<String>, Vec<String>)> {
    let my = eb == Engine::Mysql;
    let list = |l: &[String]| l.iter().map(|c| ident(eb, c)).collect::<Vec<_>>().join(", ");
    let inline = eb == Engine::Sqlite && pk.len() == 1;
    let mut lines = vec![];
    for (c, k) in cols {
        lines.push(definition(eb, c, inline && pk[0] == c.name)?);
        if let (Kind::Enum(v), true) = (k, !my) {
            lines.push(format!("CHECK ({} IN ({}))", ident(eb, &c.name), v.iter().map(|x| lit(eb, x)).collect::<Vec<_>>().join(", ")));
        }
    }
    if eb == Engine::Sqlite {
        lines.sort_by_key(|l| l.starts_with("CHECK (")); // las restricciones de tabla van tras las columnas
    }
    if !pk.is_empty() && !inline {
        lines.push(format!("PRIMARY KEY ({})", list(pk)));
    }
    let q = qualified(eb, dst);
    let mut after = vec![];
    for x in idx {
        let unique = if x.unique { "UNIQUE " } else { "" };
        if my {
            lines.push(format!("{unique}KEY {} ({})", ident(eb, &x.name), list(&x.columns)));
        } else {
            let on = if eb == Engine::Sqlite { ident(eb, &dst.name) } else { q.clone() };
            after.push(format!("CREATE {unique}INDEX {} ON {on} ({})", ident(eb, &x.name), list(&x.columns)));
        }
    }
    for f in fks {
        let rule = |r: &str| if my && r == "SET DEFAULT" || r.is_empty() { "NO ACTION".to_string() } else { r.to_string() };
        let parent = if eb == Engine::Sqlite { ident(eb, &f.ref_table) } else { qualified(eb, &TableRef { name: f.ref_table.clone(), ..dst.clone() }) };
        let s = format!("CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {parent} ({}) ON DELETE {} ON UPDATE {}", ident(eb, &f.name), list(&f.columns), list(&f.ref_columns), rule(&f.on_delete), rule(&f.on_update));
        if eb == Engine::Postgres {
            after.push(format!("ALTER TABLE {q} ADD {s}"));
        } else {
            lines.push(s);
        }
    }
    let mut before = vec![format!("CREATE TABLE {q} (\n  {}\n){}", lines.join(",\n  "), if my { " DEFAULT CHARSET = utf8mb4" } else { "" })];
    if eb == Engine::Postgres {
        before.extend(cols.iter().filter(|(c, _)| !c.comment.is_empty()).map(|(c, _)| pg_comment(dst, c)));
    }
    Ok((before, after))
}

/// Ajustes de la sesión de destino mientras dura la copia.
async fn relax(b: &mut Side<'_>) -> Res<()> {
    if b.c.engine() == Engine::Mysql {
        b.prepare().await?;
        b.c.exec("SET FOREIGN_KEY_CHECKS = 0").await?;
    }
    Ok(())
}

async fn script(b: &mut Side<'_>, sql: &str, undo: &mut Undo, made: &mut impl Iterator<Item = (TableRef, bool)>) -> Res<()> {
    let e = b.c.engine();
    for (x, y) in split::split(e, sql) {
        let s = &sql[x..y];
        // La transacción de la copia ya está abierta
        if e == Engine::Sqlite && ["BEGIN", "COMMIT", "PRAGMA"].contains(&split::keyword(s).as_str()) {
            continue;
        }
        b.c.exec(s).await?;
        if s.starts_with("CREATE TABLE") {
            undo.made.extend(made.next());
        }
    }
    Ok(())
}

async fn run(a: &mut Side<'_>, b: &mut Side<'_>, o: &Options, rep: &mut Report, builds: &[Build], undo: &mut Undo, m: &Meter, say: Say<'_>) -> Res<()> {
    let (ea, eb) = (a.c.engine(), b.c.engine());
    let is = |i: &Item, l: &[Action]| l.contains(&i.action);
    let new: Vec<(String, String)> = rep.items.iter().filter(|i| is(i, &[Action::Create, Action::Replace])).map(|i| pair(&i.src)).collect();
    let (mut first, mut second) = (String::new(), String::new());
    if ea == eb && !new.is_empty() {
        let tmp = std::env::temp_dir().join(format!("castorsin-{}.sql", uuid::Uuid::new_v4()));
        let r = async {
            io::dump(a.c, a.db, &tmp, &new, false, false).await?;
            crate::import::read_text(&tmp)
        }
        .await;
        let _ = std::fs::remove_file(&tmp);
        let text = r?;
        let (x, y) = text.split_once(io::AFTER_DATA).ok_or("El volcado de la estructura está incompleto.")?;
        (first, second) = (x.into(), y.into());
        a.prepare().await?;
    }
    a.snapshot().await?;

    let touched: Vec<_> = rep.items.iter().filter(|i| i.action != Action::Skip && !i.view).map(|i| pair(&i.dst)).collect();
    let bad = |l: Vec<(String, u64)>| l.iter().map(|x| x.1).sum::<u64>();
    let before = if eb == Engine::Postgres { 0 } else { let all = schema::tables(b.c, b.db).await?; bad(orphans(b, &all, &touched).await?) };
    match eb {
        Engine::Mysql => relax(b).await?,
        Engine::Postgres => b.c.exec("BEGIN").await?,
        Engine::Sqlite => {
            // Con las claves foráneas activas, borrar una tabla borraría en cascada filas de otras
            b.c.exec("PRAGMA foreign_keys = OFF").await?;
            b.c.exec("BEGIN").await?;
        }
    }

    remove(b, rep, undo).await?;
    say("Creando las tablas")?;
    if ea == eb {
        let order = if new.is_empty() { vec![] } else { made_order(b.c.engine(), &first, rep) };
        script(b, &first, undo, &mut order.into_iter()).await?;
    } else {
        for x in builds {
            for s in &x.before {
                b.c.exec(s).await.map_err(|m| format!("No se pudo crear «{}»: {m}", x.dst.name))?;
            }
            undo.made.push((x.dst.clone(), false));
        }
    }

    // MySQL confirma cada CREATE por su cuenta: las filas de tablas que ya existían van al final, en su transacción
    let late = |i: &Item| eb == Engine::Mysql && is(i, &[Action::Append, Action::Refill]);
    let all = schema::tables(b.c, b.db).await?;
    let order = by_dependency(&touched, &all);
    if o.data {
        let size = |phase: bool| order.iter().filter_map(|t| rep.items.iter().find(|i| pair(&i.dst) == *t && late(i) == phase && !i.view)).map(|i| i.size).collect::<Vec<_>>();
        m.plan([size(false), size(true)].concat());
    }
    let mut after_ran = false;
    for phase in [false, true] {
        if phase && eb != Engine::Mysql {
            break;
        }
        if eb == Engine::Mysql {
            relax(b).await?;
            b.c.exec("START TRANSACTION").await?;
        }
        for t in order.iter().rev() {
            if let Some(i) = rep.items.iter().find(|i| pair(&i.dst) == *t && i.action == Action::Refill && late(i) == phase) {
                b.c.exec(&format!("DELETE FROM {}", qualified(eb, &i.dst))).await?;
            }
        }
        if o.data {
            for t in &order {
                let Some(n) = rep.items.iter().position(|i| pair(&i.dst) == *t && late(i) == phase && !i.view) else { continue };
                let tab = all.iter().find(|x| x.schema == t.0 && x.name == t.1).ok_or_else(|| format!("No se encontró «{}» en el destino.", t.1))?;
                let rows = pump(a, b, &rep.items[n], tab, again(o.exists, rep.items[n].action), m, say).await.map_err(|m| format!("Al copiar «{}»: {m}", rep.items[n].name))?;
                rep.items[n].rows = rows;
                rep.rows += rows;
            }
        }
        if !after_ran {
            after_ran = true;
            if eb == Engine::Mysql {
                b.c.exec("COMMIT").await?;
            }
            say("Creando relaciones e índices")?;
            let views = rep.items.iter().filter(|i| i.view && i.action == Action::Create).map(|i| (i.dst.clone(), true));
            undo.made.extend(views);
            script(b, &second, undo, &mut std::iter::empty()).await?;
            for x in builds {
                for s in &x.after {
                    b.c.exec(s).await.map_err(|m| format!("En «{}»: {m}", x.dst.name))?;
                }
            }
        }
    }
    if eb == Engine::Postgres && o.data {
        for t in &touched {
            let q = qualified(eb, &TableRef { db: String::new(), schema: t.0.clone(), name: t.1.clone() });
            for s in schema::pg_setvals(b.c, &q).await? {
                b.c.exec(&s).await?;
            }
        }
    }
    if eb != Engine::Postgres {
        let all = schema::tables(b.c, b.db).await?;
        let l = orphans(b, &all, &touched).await?;
        if bad(l.clone()) > before {
            let what = l.iter().filter(|x| x.1 > 0).map(|x| format!("{} filas de {}", x.1, x.0)).collect::<Vec<_>>().join("; ");
            return Err(format!("La copia dejaría relaciones rotas: {what}. Incluye esas tablas."));
        }
    }
    b.c.exec("COMMIT").await?;
    Ok(())
}

/// Tablas del volcado en el orden en que se crean, para saber cuáles existen ya si algo falla.
fn made_order(e: Engine, sql: &str, rep: &Report) -> Vec<(TableRef, bool)> {
    let mut out: Vec<(usize, TableRef)> = rep
        .items
        .iter()
        .filter(|i| !i.view && matches!(i.action, Action::Create | Action::Replace))
        .map(|i| (sql.find(&format!("CREATE TABLE {} ", ident(e, &i.src.name))).unwrap_or(usize::MAX), i.dst.clone()))
        .collect();
    out.sort_by_key(|x| x.0);
    out.into_iter().map(|x| (x.1, false)).collect()
}

/// Quita lo que se va a reemplazar. Nunca en cascada: si otro objeto depende de una tabla, PostgreSQL lo impide y no se cambia nada.
async fn remove(b: &mut Side<'_>, rep: &Report, undo: &mut Undo) -> Res<()> {
    let e = b.c.engine();
    let mut gone: Vec<&Item> = rep.items.iter().filter(|i| i.action == Action::Replace).collect();
    if gone.is_empty() {
        return Ok(());
    }
    let mut kinds: HashMap<(String, String), bool> = HashMap::new();
    if e == Engine::Postgres {
        let r = b.c.texts("SELECT n.nspname, c.relname, c.relkind = 'm' FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind IN ('v', 'm') ORDER BY c.oid DESC").await?;
        let pos = |i: &&Item| r.iter().position(|r| r[0].as_deref() == Some(&i.dst.schema) && r[1].as_deref() == Some(&i.dst.name));
        gone.sort_by_key(pos);
        kinds = r.iter().map(|r| ((r[0].clone().unwrap_or_default(), r[1].clone().unwrap_or_default()), r[2].as_deref() == Some("true"))).collect();
    }
    undo.dropped = true;
    let depends = |m: String| format!("No se puede reemplazar porque algo que no está en la copia depende de ello. {m}");
    for i in gone.iter().filter(|i| i.view) {
        let kind = if kinds.get(&pair(&i.dst)) == Some(&true) { "MATERIALIZED VIEW" } else { "VIEW" };
        b.c.exec(&format!("DROP {kind} {}", qualified(e, &i.dst))).await.map_err(depends)?;
    }
    let tables: Vec<String> = gone.iter().filter(|i| !i.view).map(|i| qualified(e, &i.dst)).collect();
    if e == Engine::Sqlite {
        for t in tables {
            b.c.exec(&format!("DROP TABLE {t}")).await?;
        }
    } else if !tables.is_empty() {
        b.c.exec(&format!("DROP TABLE {}", tables.join(", "))).await.map_err(depends)?;
    }
    Ok(())
}

/// Qué hacer con las claves repetidas: solo importa en las tablas que ya tenían filas.
fn again(x: Exists, a: Action) -> Rows {
    match (x, a) {
        (Exists::Missing, Action::Append) => Rows::Ignore,
        (Exists::Upsert, Action::Append) => Rows::Replace,
        _ => Rows::Insert,
    }
}

/// Copia las filas de una tabla por lotes, leyendo y escribiendo a la vez.
async fn pump(a: &mut Side<'_>, b: &mut Side<'_>, i: &Item, to: &schema::Table, rows: Rows, m: &Meter, say: Say<'_>) -> Res<u64> {
    let (ea, eb) = (a.c.engine(), b.c.engine());
    let none = Enums::new();
    let mut cols = vec![];
    for c in schema::columns(a.c, &i.src).await? {
        match to.columns.iter().find(|d| same_name(eb, &d.name, &c.name)) {
            Some(d) if d.generated => {}
            Some(d) => cols.push((c, d)),
            None => return Err(format!("la columna «{}» no existe en la tabla del destino.", c.name)),
        }
    }
    if cols.is_empty() {
        m.next();
        return Ok(0);
    }
    let read = cols.iter().map(|(c, _)| {
        let n = ident(ea, &c.name);
        // MySQL redondea los FLOAT al mostrarlos; como DOUBLE salen exactos
        if ea == Engine::Mysql && c.ty.starts_with("float") { format!("{n} + 0e0") } else { n }
    });
    let sql = format!("SELECT {} FROM {}", read.collect::<Vec<_>>().join(", "), qualified(ea, &i.src));
    let over = if eb == Engine::Postgres && cols.iter().any(|(_, d)| d.auto) { " OVERRIDING SYSTEM VALUE" } else { "" };
    let (verb, tail) = insert_shape(eb, rows, &cols.iter().map(|(_, d)| *d).collect::<Vec<_>>());
    let head = format!("{verb} {} ({}){over} VALUES\n", qualified(eb, &i.dst), cols.iter().map(|(_, d)| ident(eb, &d.name)).collect::<Vec<_>>().join(", "));
    // Entre motores iguales el literal se escribe según el tipo de origen; entre distintos, según el de destino
    let raw: Vec<_> = cols.iter().map(|(c, _)| col(&c.name, c.ty.split('(').next().unwrap_or(""))).collect();
    let kinds: Vec<_> = cols.iter().map(|(_, d)| translate::parse(eb, &d.ty, &none)).collect();
    let (tx, rx) = tokio::sync::mpsc::channel(2);
    let mut n = 0u64;
    say(&i.name)?;
    let put = async {
        let mut rx = rx; // al terminar, el emisor deja de leer
        let mut vals = String::new();
        while let Some(rows) = rx.recv().await {
            for r in rows {
                let r: Vec<crate::db::Cell> = r;
                let v = if ea == eb {
                    raw.iter().zip(&r).map(|(c, v)| dump_lit(eb, c, v)).collect::<Vec<_>>()
                } else {
                    kinds.iter().zip(&r).map(|(k, v)| translate::value(eb, k, v)).collect::<Res<Vec<_>>>()?
                };
                vals += &format!("{}({})", if vals.is_empty() { "" } else { ",\n" }, v.join(", "));
                n += 1;
                // Cabe en max_allowed_packet
                if vals.len() > 500_000 {
                    b.c.exec(&format!("{head}{vals}{tail}")).await?;
                    vals.clear();
                    m.rows(n);
                    say(&i.name)?;
                }
            }
        }
        if !vals.is_empty() {
            b.c.exec(&format!("{head}{vals}{tail}")).await?;
        }
        Res::Ok(())
    };
    let (w, r) = tokio::join!(put, a.c.feed(&sql, tx));
    // Si se corta la lectura, lo escrito a medias se deshace con todo lo demás
    r.and(w)?;
    m.rows(n);
    m.next();
    say(&i.name)?;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{Config, Ssl};

    fn cfg(engine: Engine, port: u16, user: &str, database: &str) -> Config {
        Config { id: String::new(), name: "t".into(), engine, host: "127.0.0.1".into(), port, user: user.into(), database: database.into(), ssl: Ssl::Prefer, save_password: false, ..Default::default() }
    }
    fn port(k: &str) -> Option<u16> {
        std::env::var(k).ok().map(|p| p.parse().unwrap())
    }
    fn opts(exists: Exists) -> Options {
        Options { only: vec![], structure: true, data: true, exists, create: false, drop: false, dry: false }
    }
    async fn all(c: &mut Conn, l: &[&str]) {
        for s in l {
            c.exec(s).await.unwrap_or_else(|m| panic!("{s}: {m}"));
        }
    }
    async fn go(a: &mut Conn, da: &str, b: &mut Conn, db: &str, o: Options) -> Result<Report, Failure> {
        let m = Meter::default();
        let r = copy(&mut Side { db: da, c: a }, &mut Side { db, c: b }, &o, &std::env::temp_dir().join("castorsin-copias"), &m, &|_| Ok(())).await;
        if let (Ok(r), true) = (&r, o.data && !o.dry) {
            let s = m.step();
            assert_eq!((s.done, s.rows), (s.total, r.rows), "el avance cuenta todas las tablas: {s:?}");
        }
        r
    }
    async fn one(c: &mut Conn, q: &str) -> String {
        let r = c.texts(q).await.unwrap_or_else(|m| panic!("{q}: {m}"));
        r.iter().map(|r| r.iter().map(|x| x.clone().unwrap_or("NULL".into())).collect::<Vec<_>>().join("|")).collect::<Vec<_>>().join("\n")
    }

    /// Bases vacías de cada motor disponible.
    async fn engines(tag: &str) -> Vec<(Conn, String)> {
        let mut out = vec![];
        let f = std::env::temp_dir().join(format!("castorsin-{tag}-{}.db", uuid::Uuid::new_v4()));
        std::fs::write(&f, "").unwrap();
        out.push((Conn::open(&cfg(Engine::Sqlite, 0, "", f.to_str().unwrap()), "", "").await.unwrap(), "main".to_string()));
        for (e, p, u) in [(Engine::Mysql, port("CASTORSIN_TEST_MYSQL"), "root"), (Engine::Postgres, port("CASTORSIN_TEST_PG"), "postgres")] {
            let Some(p) = p else { continue };
            let name = format!("tr_{tag}");
            let c = cfg(e, p, u, "");
            let mut k = Conn::open(&c, "", "").await.unwrap();
            all(&mut k, &[&format!("DROP DATABASE IF EXISTS {name}"), &format!("CREATE DATABASE {name}")]).await;
            out.push((Conn::open(&c, "", &name).await.unwrap(), name));
        }
        out
    }

    async fn fill(c: &mut Conn) {
        let e = c.engine();
        let (id, big, bin, ts, tz, ok, js, dbl) = match e {
            Engine::Mysql => ("int primary key auto_increment", "bigint unsigned", "varbinary(40)", "datetime(3)", "timestamp", "tinyint(1)", "json", "double"),
            Engine::Postgres => ("serial primary key", "bigint", "bytea", "timestamp(3)", "timestamptz", "boolean", "jsonb", "double precision"),
            Engine::Sqlite => ("integer primary key", "bigint", "blob", "datetime", "timestamptz", "boolean", "json", "real"),
        };
        let on = if e == Engine::Postgres { ("true", "false") } else { ("1", "0") };
        let bytes = |h: &str| match e { Engine::Postgres => format!("'\\x{h}'"), _ => format!("X'{h}'") };
        let slash = if e == Engine::Mysql { r"\\" } else { r"\" };
        let zone = if e == Engine::Mysql { "" } else { "+00:00" };
        if e == Engine::Mysql {
            c.exec("SET time_zone = '+00:00'").await.unwrap();
        }
        all(c, &[
            &format!("create table cliente(id {id}, nombre varchar(60) not null default 'O''Ñ', correo varchar(80) not null unique, saldo decimal(12,2), alta date, visto {ts}, creado {tz}, activo {ok} not null default {}, foto {bin}, extra {js}, total {big}, medida {dbl})", on.0),
            "create table pedido(id int not null primary key, cliente_id int, nota text, hora time, constraint fk_c foreign key (cliente_id) references cliente(id) on delete cascade)",
            "create index ix_nota on pedido(cliente_id, hora)",
            &format!("insert into cliente values (1, 'O''Hara \"Ñandú\" {slash} 100% 😀', 'A@x', 1234567890.10, '2026-02-28', '2026-02-28 23:59:59.125', '2026-01-01 10:00:00{zone}', {}, {}, '{{\"a\": [1, \"ñ\"]}}', 9007199254740993, 0.1), (7, 'línea 1\nlínea 2', '{}', -0.05, null, null, null, {}, null, null, null, null), (9, '', 'n@x', 0, '1999-12-31', null, null, {}, {}, '[]', 0, 1e300)", on.0, bytes("00ff275c0a"), if e == Engine::Mysql { "b@x" } else { "a@x" }, on.1, on.0, bytes("")),
            "insert into pedido values (1, 1, 'x', '08:30:00'), (2, 7, null, null), (3, null, 'ñ', '23:59:59')",
            "create view v as select id from cliente",
        ].map(|s| s as &str)).await;
    }

    /// Los mismos valores escritos igual en los tres motores.
    async fn look(c: &mut Conn) -> String {
        let e = c.engine();
        let hexa = match e { Engine::Postgres => "upper(encode(foto, 'hex'))", _ => "case when foto is not null then hex(foto) end" };
        let txt = |x: &str| match e { Engine::Mysql => format!("cast({x} as char)"), _ => format!("cast({x} as text)") };
        let q = format!(
            "select id, nombre, correo, {}, {}, {}, {}, {}, {hexa}, {}, {}, medida from cliente order by id",
            if e == Engine::Sqlite { "printf('%.2f', saldo)".into() } else { txt("saldo") }, txt("alta"), txt("visto"), txt("creado"), txt("activo"), txt("extra"), txt("total")
        );
        let mut s = one(c, &q).await;
        // Diferencias de presentación, no de valor
        for (x, y) in [("NULL|0.00|", "NULL|0|"), (".125000", ".125"), ("+00:00", ""), ("+00", ""), (".000000", ""), ("|true|", "|1|"), ("|false|", "|0|"), ("1e+300", "1e300")] {
            s = s.replace(x, y);
        }
        s + "\n" + &one(c, &format!("select id, cliente_id, nota, {} from pedido order by id", txt("hora"))).await.replace(".000000", "")
    }

    #[tokio::test]
    async fn between_engines() {
        let n = engines("x").await.len();
        for i in 0..n {
            for j in 0..n {
                let mut src = engines("x").await;
                let mut dst = engines("y").await;
                let (a, da) = &mut src[i];
                let (b, db) = &mut dst[j];
                let pair = format!("{:?} -> {:?}", a.engine(), b.engine());
                fill(a).await;
                let dry = go(a, da, b, db, Options { dry: true, ..opts(Exists::Skip) }).await.unwrap();
                assert!(schema::objects(b, db).await.unwrap().is_empty(), "{pair}: comprobar no debe crear nada");
                assert_eq!(dry.notes.iter().any(|n| n.contains("«v»")), i != j, "{pair}: {:?}", dry.notes);
                let r = go(a, da, b, db, opts(Exists::Skip)).await.unwrap_or_else(|m| panic!("{pair}: {m:?}"));
                assert_eq!(r.rows, 6, "{pair}");
                assert_eq!(look(a).await, look(b).await, "{pair}");
                // El autoincremento sigue después del último id, y las reglas se conservan
                b.exec("insert into cliente(correo) values ('nuevo')").await.unwrap_or_else(|m| panic!("{pair}: {m}"));
                let new = one(b, "select id, nombre from cliente where correo = 'nuevo'").await;
                assert_eq!(new, "10|O'Ñ", "{pair}");
                assert!(b.exec("insert into cliente(correo) values ('nuevo')").await.is_err(), "{pair}: único");
                assert!(b.exec("insert into pedido(id, cliente_id) values (50, 999)").await.is_err() || b.engine() == Engine::Mysql, "{pair}: relación");
                let t = |c: &str| TableRef { db: c.into(), schema: if j == 2 { "public".into() } else { String::new() }, name: "pedido".into() };
                assert_eq!(schema::fks(b, &t(db)).await.unwrap()[0].on_delete, "CASCADE", "{pair}");
                assert!(schema::indexes(b, &t(db)).await.unwrap().iter().any(|x| x.columns == ["cliente_id", "hora"]), "{pair}");

                // Omitir no toca nada; añadir con claves repetidas falla y lo deja igual; reemplazar lo rehace
                b.exec("update cliente set nombre = 'mío' where id = 1").await.unwrap();
                let was = look(b).await;
                assert!(go(a, da, b, db, opts(Exists::Skip)).await.is_err(), "{pair}: nada que hacer");
                let m = go(a, da, b, db, opts(Exists::Append)).await.unwrap_err();
                assert_eq!(m.after, UNTOUCHED, "{pair}: {m:?}");
                assert_eq!(look(b).await, was, "{pair}");
                let r = go(a, da, b, db, opts(Exists::Replace)).await.unwrap_or_else(|m| panic!("{pair}: {m:?}"));
                assert_eq!(r.rows, 6);
                assert_eq!(look(a).await, look(b).await, "{pair}");

                // Solo datos: vaciar y llenar, y añadir filas nuevas
                b.exec("update cliente set nombre = 'mío' where id = 1").await.unwrap();
                go(a, da, b, db, Options { structure: false, ..opts(Exists::Replace) }).await.unwrap_or_else(|m| panic!("{pair}: {m:?}"));
                assert_eq!(look(a).await, look(b).await, "{pair}");
                all(b, &["delete from pedido", "delete from cliente", "insert into cliente(id, correo) values (500, 'otro')"]).await;
                let r = go(a, da, b, db, opts(Exists::Append)).await.unwrap_or_else(|m| panic!("{pair}: {m:?}"));
                assert_eq!(r.rows, 6);
                assert_eq!(one(b, "select count(*) from cliente").await, "4", "{pair}");
            }
        }
    }

    /// Un fallo a mitad de un reemplazo no puede costarle sus tablas al destino.
    #[tokio::test]
    async fn failure_keeps_target() {
        let mut src = engines("f").await;
        let mut dst = engines("g").await;
        for i in 0..src.len() {
            for j in 0..dst.len() {
                let ((a, da), (b, db)) = (&mut src[i], &mut dst[j]);
                let pair = format!("{:?} -> {:?}", a.engine(), b.engine());
                for t in ["hijo", "padre"] {
                    a.exec(&format!("drop table if exists {t}")).await.unwrap();
                }
                all(b, &["drop table if exists nieto", "drop table if exists hijo", "drop table if exists padre"]).await;
                all(a, &["create table padre(id int not null primary key, v varchar(9))", "insert into padre values (1, 'nuevo')"]).await;
                all(b, &["create table padre(id int not null primary key, v varchar(9))", "insert into padre values (1, 'viejo'), (2, 'viejo')", "create table nieto(id int not null primary key, p int, constraint fk_n foreign key (p) references padre(id))", "insert into nieto values (1, 2)"]).await;
                // «nieto» apunta a la fila 2, que desaparecería
                let m = go(a, da, b, db, opts(Exists::Replace)).await.unwrap_err();
                assert_eq!(m.after, UNTOUCHED, "{pair}: {m:?}");
                assert_eq!(one(b, "select id, v from padre order by id").await, "1|viejo\n2|viejo", "{pair}");
                assert_eq!(one(b, "select count(*) from nieto").await, "1", "{pair}");
            }
        }
    }

    #[tokio::test]
    async fn special_types() {
        let (Some(_), Some(_)) = (port("CASTORSIN_TEST_MYSQL"), port("CASTORSIN_TEST_PG")) else { return };
        let mut k = engines("s").await;
        let (mut pg, dp) = k.pop().unwrap();
        let (mut my, dm) = k.pop().unwrap();
        let (mut li, dl) = k.pop().unwrap();
        all(&mut pg, &[
            "create type animo as enum ('feliz','it''s')",
            "create schema otro",
            "create table t(a text primary key, u uuid, e animo default 'it''s', l int[], n numeric, iv interval, tz timestamptz, g int generated always as (1 + 1) stored, r real, k numeric(30,10), b text unique)",
            "insert into t(a, u, e, l, n, iv, tz, r, k, b) values ('Ñ', 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', 'feliz', '{1,2}', 123.456789, '1 day', '1900-01-01 00:00+00', 0.1, 12345678901234567890.0123456789, 'x'), ('N', null, null, null, -5, null, null, 1234567, 1, 'X')",
            "create index parcial on t(e) where e = 'feliz'",
            "create table otro.w(id int primary key, t text references public.t(a))", "insert into otro.w values (1, 'Ñ')",
        ]).await;
        let r = go(&mut pg, &dp, &mut my, &dm, opts(Exists::Skip)).await.unwrap();
        assert!(r.notes.iter().any(|n| n.contains("parcial")) && r.notes.iter().any(|n| n.contains("«t.l»")), "{:?}", r.notes);
        assert_eq!(one(&mut my, "select a, u, e, l, n, iv, tz, g, r, k from t order by a").await,
            "N|NULL|NULL|NULL|-5.000000|NULL|NULL|2|1234567|1.0000000000\nÑ|a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11|feliz|{1,2}|123.456789|1 day|1900-01-01 00:00:00.000000|2|0.1|12345678901234567890.0123456789");
        go(&mut pg, &dp, &mut li, &dl, opts(Exists::Skip)).await.unwrap();
        assert_eq!(one(&mut li, "select n, k, r, tz from t where a = 'Ñ'").await, "123.456789|12345678901234567890.0123456789|0.1|1900-01-01 00:00:00+00:00");

        all(&mut my, &["drop table w", "drop table t", "set sql_mode = ''",
            "create table m(id bigint unsigned primary key auto_increment, b tinyint(1), h time, f float, c datetime default '0000-00-00 00:00:00', s set('a','b'), bi bit(4), ts timestamp default current_timestamp on update current_timestamp, d double default 1.5, x char(3), e enum('1','2'), key ix (b), fulltext key ft (x))",
            "insert into m(id, b, h, f, c, s, bi, ts, x, e) values (3, 2, '30:00:00', 1234567.875, '0000-00-00', 'a,b', b'101', '2020-01-01 00:00:00', 'ab', '2')",
            "create table m2(id int primary key, b int, key ix (b))"]).await;
        all(&mut pg, &["drop table otro.w", "drop table t"]).await;
        let r = go(&mut my, &dm, &mut pg, &dp, opts(Exists::Skip)).await.unwrap();
        assert!(r.notes.iter().any(|n| n.contains("«ft»")), "{:?}", r.notes);
        assert_eq!(one(&mut pg, "select id, b, h, f, c, s, bi, x, e from m").await, "3|2|30:00:00|1.2345679e+06|NULL|a,b|5|ab |2");
        assert_eq!(one(&mut pg, "select f = 1234567.875::real from m").await, "true");
        pg.exec("insert into m(b) values (1)").await.unwrap();
        assert_eq!(one(&mut pg, "select max(id) from m").await, "4");

        // SQLite admite cualquier valor en cualquier columna
        all(&mut li, &["drop table w", "drop table t", "create table s(a int, b date, c varchar(3), d, e boolean, f json, g decimal(5,2))", "insert into s values (1, '2026-01-01', 'abcdef', 5, 1, '{}', 1.5), ('dos', 'ayer', 'a', 'x', 3, 'no', null)"]).await;
        for (c, d) in [(&mut my, &dm), (&mut pg, &dp)] {
            go(&mut li, &dl, c, d, opts(Exists::Skip)).await.unwrap_or_else(|m| panic!("{m:?}"));
            assert_eq!(one(c, "select a, b, c, d, e, f, g from s order by a").await.replace("1.50", "1.5"), "1|2026-01-01|abcdef|5|1|{}|1.5\ndos|ayer|a|x|3|no|NULL");
        }
        // Aunque la conexión sea otra, es la misma base
        let c = cfg(Engine::Mysql, port("CASTORSIN_TEST_MYSQL").unwrap(), "root", "");
        let mut again = Session::new(Config { host: "localhost".into(), ..c.clone() }, String::new());
        again.cfg.id = String::new();
        let mut twin = Conn::open(&again.cfg, "", &dm).await.unwrap();
        assert!(go(&mut my, &dm, &mut twin, &dm, opts(Exists::Replace)).await.unwrap_err().why.contains("misma base de datos"));
    }

    /// Solo datos en tablas que ya existen: sumar las que faltan o sustituir las repetidas, sin tocar lo demás.
    #[tokio::test]
    async fn repeated_keys() {
        let n = engines("ra").await.len();
        for i in 0..n {
            for j in 0..n {
                let (mut src, mut dst) = (engines("ra").await, engines("rb").await);
                let ((a, da), (b, db)) = (&mut src[i], &mut dst[j]);
                let pair = format!("{:?} -> {:?}", a.engine(), b.engine());
                for c in [&mut *a, &mut *b] {
                    all(c, &["create table p(id int not null primary key, v varchar(9))", "create table h(id int not null primary key, p int, constraint fk_h foreign key (p) references p(id))"]).await;
                }
                all(a, &["insert into p values (1, 'nuevo'), (2, 'nuevo')", "insert into h values (1, 2)"]).await;
                all(b, &["insert into p values (1, 'viejo'), (3, 'mío')", "insert into h values (9, 1)"]).await;
                let only = |x| Options { structure: false, ..opts(x) };
                go(a, da, b, db, only(Exists::Missing)).await.unwrap_or_else(|m| panic!("{pair}: {m:?}"));
                assert_eq!(one(b, "select id, v from p order by id").await, "1|viejo\n2|nuevo\n3|mío", "{pair}");
                go(a, da, b, db, only(Exists::Upsert)).await.unwrap_or_else(|m| panic!("{pair}: {m:?}"));
                assert_eq!(one(b, "select id, v from p order by id").await, "1|nuevo\n2|nuevo\n3|mío", "{pair}");
                assert_eq!(one(b, "select id, p from h order by id").await, "1|2\n9|1", "{pair}");
                // Vaciar y copiar, aunque también se pida crear las que falten
                go(a, da, b, db, opts(Exists::Refill)).await.unwrap_or_else(|m| panic!("{pair}: {m:?}"));
                assert_eq!(one(b, "select id, v from p order by id").await, "1|nuevo\n2|nuevo", "{pair}");
                assert_eq!(one(b, "select id, p from h order by id").await, "1|2", "{pair}");
            }
        }
    }

    /// Borrar la base de destino: antes se guarda, y nunca es la de origen aunque se llegue por otra conexión.
    #[tokio::test]
    async fn clears_base() {
        let dir = std::env::temp_dir().join(format!("castorsin-{}", uuid::Uuid::new_v4()));
        for (e, p, u) in [(Engine::Mysql, port("CASTORSIN_TEST_MYSQL"), "root"), (Engine::Postgres, port("CASTORSIN_TEST_PG"), "postgres")] {
            let Some(p) = p else { continue };
            let c = cfg(e, p, u, "");
            let mut k = Conn::open(&c, "", "").await.unwrap();
            for d in ["tr_ca", "tr_cb"] {
                all(&mut k, &[&format!("DROP DATABASE IF EXISTS {d}"), &format!("CREATE DATABASE {d}")]).await;
                let mut x = Conn::open(&c, "", d).await.unwrap();
                all(&mut x, &["create table t(a int)", "insert into t values (77)"]).await;
            }
            let (sa, sb) = (Session::new(c.clone(), String::new()), Session::new(Config { host: "localhost".into(), ..c.clone() }, String::new()));
            for dry in [true, false] {
                assert!(clear_base((&sa, "tr_ca"), (&sb, "tr_ca"), "x", &dir, dry, &Default::default()).await.unwrap_err().contains("misma base de datos"));
            }
            assert_eq!(clear_base((&sa, "tr_ca"), (&sb, "tr_cb"), "x", &dir, true, &Default::default()).await.unwrap(), None);
            assert!(exists(&sb, "x", "tr_cb").await.unwrap(), "comprobar no borra");
            // Con una conexión propia abierta a la base, como la de una pestaña
            let slot = sb.slot("pestaña").await;
            drop(sb.ready(&slot, "tr_cb").await.unwrap());
            drop(slot);
            let m = Meter::default();
            m.seal(); // como si se hubiera pulsado «Detener»
            assert!(clear_base((&sa, "tr_ca"), (&sb, "tr_cb"), "x", &dir, false, &m).await.unwrap_err().contains("cancelada"));
            assert!(exists(&sb, "x", "tr_cb").await.unwrap(), "detenida a tiempo, la base de datos sigue");
            let path = clear_base((&sa, "tr_ca"), (&sb, "tr_cb"), "x", &dir, false, &Default::default()).await.unwrap().unwrap();
            assert!(!exists(&sb, "x", "tr_cb").await.unwrap() && exists(&sb, "x", "tr_ca").await.unwrap());
            admin(&sb, "x", "CREATE DATABASE tr_cb").await.unwrap();
            let mut b = Conn::open(&c, "", "tr_cb").await.unwrap();
            assert_eq!(io::run_file(&mut b, Path::new(&path)).await.unwrap().error, None);
            assert_eq!(one(&mut b, "select a from t").await, "77", "la copia sirve para recuperarla");
            if e == Engine::Mysql {
                assert!(clear_base((&sa, "tr_ca"), (&sb, "mysql"), "x", &dir, false, &Default::default()).await.unwrap_err().contains("servidor"));
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Un archivo con cada combinación de base, tablas y datos, importado como lo haría la aplicación.
    #[tokio::test]
    async fn file_parts() {
        use io::{dump_parts, Make, Parts};
        let f = std::env::temp_dir().join(format!("castorsin-{}.sql", uuid::Uuid::new_v4()));
        let (mut src, mut dst) = (engines("pa").await, engines("pb").await);
        for ((a, da), (b, db)) in src.iter_mut().zip(&mut dst) {
            let e = a.engine();
            // «a_hija» va antes por nombre, pero apunta a «z_madre»
            let make = ["create table z_madre(id int not null primary key, v varchar(20), n int)", "create table a_hija(id int not null primary key, m int, constraint fk_m foreign key (m) references z_madre(id))", "create table solo(id int not null primary key)", "create table libre(x int)"];
            all(a, &make).await;
            all(b, &make).await;
            all(a, &["insert into z_madre values (1, 'O''Ñ', 5), (2, null, null)", "insert into a_hija values (1, 2)", "insert into solo values (1), (2)", "insert into libre values (4)", "create view vi as select id from solo"]).await;
            all(b, &["insert into z_madre values (1, 'viejo', 0), (3, 'mío', 0)", "insert into a_hija values (8, 3)", "insert into solo values (1)"]).await;
            let state = "select id, v, n from z_madre order by id";
            for (rows, want, kids) in [
                (Rows::Ignore, "1|viejo|0\n2|NULL|NULL\n3|mío|0", "1\n8"),
                (Rows::Replace, "1|O'Ñ|5\n2|NULL|NULL\n3|mío|0", "1\n8"),
                (Rows::Refill, "1|O'Ñ|5\n2|NULL|NULL", "1"),
            ] {
                assert_eq!(dump_parts(a, da, &f, &[], Parts { base: Make::None, tables: Make::None, rows, ..Default::default() }, &Default::default()).await.unwrap(), 6);
                let text = std::fs::read_to_string(&f).unwrap();
                assert!(!text.contains("CREATE") && !text.contains("DROP"), "{text}");
                assert_eq!(io::run_file(b, &f).await.unwrap().error, None, "{e:?} {rows:?}\n{text}");
                assert_eq!(one(b, state).await, want, "{e:?} {rows:?}");
                assert_eq!(one(b, "select id from a_hija order by id").await, kids, "{e:?} {rows:?}");
                assert_eq!(one(b, "select count(*) from solo").await, "2");
            }
            // INSERT normal sobre claves repetidas se detiene
            dump_parts(a, da, &f, &[], Parts { base: Make::None, tables: Make::None, rows: Rows::Insert, ..Default::default() }, &Default::default()).await.unwrap();
            assert!(io::run_file(b, &f).await.unwrap().error.is_some(), "{e:?}");
            assert!(dump_parts(a, da, &f, &[], Parts { base: Make::None, tables: Make::None, rows: Rows::None, ..Default::default() }, &Default::default()).await.is_err());
            // Creando también las tablas, el mismo archivo sirve donde ya están y donde no
            all(a, &["create unique index ix on z_madre(v)"]).await;
            match e {
                Engine::Postgres => all(a, &["create function f() returns trigger language plpgsql as $$ begin return new; end $$", "create trigger tr before insert on solo for each row execute function f()", "create materialized view mv as select id from solo"]).await,
                Engine::Sqlite => all(a, &["create trigger tr after insert on solo begin update libre set x = x; end"]).await,
                Engine::Mysql => all(a, &["create trigger tr before insert on solo for each row set new.id = new.id"]).await,
            }
            for (rows, twice) in [(Rows::Ignore, "3"), (Rows::Replace, "3"), (Rows::Refill, "2")] {
                for x in ["view vi", "table a_hija", "table z_madre", "table solo", "table libre"] {
                    let _ = b.exec(&format!("drop {x}{}", if e == Engine::Postgres { " cascade" } else { "" })).await;
                }
                assert_eq!(dump_parts(a, da, &f, &[], Parts { rows, insert: 0, ..Default::default() }, &Default::default()).await.unwrap(), 6);
                let text = std::fs::read_to_string(&f).unwrap();
                assert_eq!(text.matches(" INTO ").count(), 6, "un INSERT por fila\n{text}");
                for again in [false, true] {
                    assert_eq!(io::run_file(b, &f).await.unwrap().error, None, "{e:?} {rows:?} {again}\n{text}");
                    assert_eq!(one(b, "select id from vi order by id").await, "1\n2", "{e:?} {rows:?} {again}");
                    assert_eq!(one(b, "select id, v from z_madre order by id").await, if again { format!("1|O'Ñ\n2|NULL{}", if twice == "3" { "\n9|mío" } else { "" }) } else { "1|O'Ñ\n2|NULL".into() }, "{e:?} {rows:?} {again}");
                    if !again {
                        all(b, &["insert into z_madre values (9, 'mío', 0)"]).await;
                    }
                }
            }
            // Solo borrar, y lo que no tiene sentido
            assert!(dump_parts(a, da, &f, &[], Parts { tables: Make::Drop, ..Default::default() }, &Default::default()).await.is_err());
            dump_parts(a, da, &f, &[], Parts { tables: Make::Drop, rows: Rows::None, ..Default::default() }, &Default::default()).await.unwrap();
            assert_eq!(io::run_file(b, &f).await.unwrap().error, None);
            assert!(b.texts("select * from solo").await.is_err(), "{e:?}");
            // En carpeta, por orden de nombre, se recupera todo; el ZIP lleva lo mismo que el .sql
            for parts in [Parts::default(), Parts { rows: Rows::Refill, ..Default::default() }] {
                let at = std::env::temp_dir().join(format!("castorsin-{}", uuid::Uuid::new_v4()));
                std::fs::create_dir(&at).unwrap();
                for n in ["", " (2)"] {
                    let mut out = io::Out::to(&at, io::To::Dir).unwrap();
                    io::dump_into(a, da, &mut out, &[], parts, false, &Default::default()).await.unwrap();
                    out.finish().unwrap();
                    assert!(at.join(format!("{da}{n}")).is_dir(), "no se mezcla con la anterior");
                }
                let mut l: Vec<_> = std::fs::read_dir(at.join(&**da)).unwrap().map(|x| x.unwrap().path()).collect();
                l.sort();
                assert!(l.iter().any(|p| p.ends_with("2 z_madre.sql")), "{l:?}");
                for x in ["view vi", "table a_hija", "table z_madre", "table solo", "table libre"] {
                    let _ = b.exec(&format!("drop {x}{}", if e == Engine::Postgres { " cascade" } else { "" })).await;
                }
                for p in &l {
                    assert_eq!(io::run_file(b, p).await.unwrap().error, None, "{e:?} {p:?}\n{}", std::fs::read_to_string(p).unwrap());
                }
                assert_eq!(one(b, "select id from vi order by id").await, "1\n2", "{e:?} {l:?}");
                assert_eq!(one(b, "select count(*) from a_hija").await, "1");
                std::fs::remove_dir_all(&at).unwrap();
            }
            all(a, &[match e { Engine::Postgres => "drop materialized view mv", _ => "drop trigger tr" }]).await;
            // Con la base incluida, el archivo la nombra y la importación puede llevarlo a otra
            dump_parts(a, da, &f, &[], Parts { base: Make::Replace, tables: Make::Replace, rows: Rows::Insert, ..Default::default() }, &Default::default()).await.unwrap();
            let text = std::fs::read_to_string(&f).unwrap();
            assert_eq!(text.contains("DROP DATABASE") && text.contains("CREATE DATABASE"), e != Engine::Sqlite, "{text}");
            assert_eq!(crate::import::info(&f).unwrap().creates.as_deref(), (e != Engine::Sqlite).then_some(da.as_str()));
            let r = crate::import::run(b, &f, db, |_, _, _| ()).await.unwrap();
            assert_eq!(r.error, None, "{e:?}\n{text}");
            assert_eq!(one(b, "select id from vi order by id").await, "1\n2", "{e:?}");
            assert_eq!(one(a, "select count(*) from solo").await, "2", "{e:?}: el origen sigue");
            if e == Engine::Mysql {
                // Siguiendo el archivo al pie de la letra se rehace la base que nombra
                all(a, &["create table sobra(x int)"]).await;
                let mut k = Conn::open(&cfg(e, port("CASTORSIN_TEST_MYSQL").unwrap(), "root", ""), "", "").await.unwrap();
                assert_eq!(crate::import::run(&mut k, &f, "", |_, _, _| ()).await.unwrap().error, None);
                assert_eq!(one(&mut k, &format!("select count(*) from information_schema.tables where table_schema = '{da}'")).await, "5");
            }
        }
        let _ = std::fs::remove_file(f);
    }

    /// En el mismo motor también viajan triggers, enumerados y esquemas, sin que los triggers se disparen al copiar.
    #[tokio::test]
    async fn same_engine_extras() {
        let (mut src, mut dst) = (engines("e").await, engines("h").await);
        for ((a, da), (b, db)) in src.iter_mut().zip(&mut dst) {
            let e = a.engine();
            let (t, extra) = match e { Engine::Postgres => ("otro.t", "animo"), _ => ("t", "varchar(9)") };
            if e == Engine::Postgres {
                all(a, &["create schema otro", "create type animo as enum ('a','b')"]).await;
            }
            all(a, &[&format!("create table {t}(id int not null primary key, n int, x {extra})"), &format!("create view a1 as select id, n from {t}"), "create view v as select n from a1", &format!("insert into {t} values (1, 1, 'a'), (2, 2, null)")]).await;
            match e {
                Engine::Mysql => a.exec("create trigger tr before insert on t for each row begin set new.n = 99; end").await.unwrap(),
                Engine::Sqlite => a.exec("create trigger tr after insert on t begin update t set n = 99 where id = new.id; end").await.unwrap(),
                Engine::Postgres => all(a, &["create function f() returns trigger language plpgsql as $$ begin new.n := 99; return new; end $$", "create trigger tr before insert on otro.t for each row execute function f()"]).await,
            }
            for o in [Exists::Skip, Exists::Replace] {
                go(a, da, b, db, opts(o)).await.unwrap_or_else(|m| panic!("{e:?}: {m:?}"));
                assert_eq!(one(b, "select n from v order by n").await, "1\n2", "{e:?}");
            }
            b.exec(&format!("insert into {t}(id, n) values (3, 3)")).await.unwrap();
            assert_eq!(one(b, "select max(n) from v").await, "99", "{e:?}: trigger");
            if e == Engine::Postgres {
                // Una vista ajena a la copia impide reemplazar su tabla
                b.exec("create view mia as select id from otro.t").await.unwrap();
                let o = Options { only: vec![("otro".into(), "t".into()), ("public".into(), "a1".into()), ("public".into(), "v".into())], ..opts(Exists::Replace) };
                let m = go(a, da, b, db, o).await.unwrap_err();
                assert!(m.why.contains("mia") && m.after == UNTOUCHED, "{m:?}");
            }
        }
    }
}
