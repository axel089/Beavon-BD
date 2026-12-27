//! Importación y exportación: CSV, JSON y volcados SQL.
use crate::{
    compare::by_dependency,
    db::{lost, Cell, Col, Conn, Engine, Ev, Res},
    ddl::{ident, insert_sql, lit, qualified, row_sql, RowChange},
    import::{self, text_reader},
    jobs::Meter,
    routines,
    schema::{self, Column, TableRef},
    zip::Zip,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{BufRead, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
};

pub fn io(e: std::io::Error) -> String {
    format!("Error de archivo: {e}")
}

/// Forma del destino de un volcado.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum To {
    File,
    /// El .sql, dentro de un ZIP.
    Zip,
    /// Una carpeta por base de datos, con un archivo por tabla o vista.
    Dir,
}

enum Sink {
    /// En una carpeta, hasta que haya algo que escribir no se crea el archivo.
    Idle,
    Plain(BufWriter<File>),
    Zip(Box<Zip>),
}
impl Sink {
    fn close(&mut self) -> std::io::Result<()> {
        match std::mem::replace(self, Sink::Idle) {
            Sink::Idle => Ok(()),
            Sink::Plain(mut w) => w.flush(),
            Sink::Zip(z) => z.finish(),
        }
    }
}

/// Escribe en un temporal y solo sustituye el destino si todo salió bien.
pub struct Out {
    /// Cómo llamar a la carpeta, si no es como la base: en SQLite todas son «main».
    pub alias: Option<String>,
    w: Sink,
    dst: PathBuf,
    dir: bool,
    /// (temporal, definitivo): el archivo, o la carpeta de cada base.
    done: Vec<(PathBuf, PathBuf)>,
    /// En una carpeta: nombre, principio y final de cada archivo, y los nombres ya usados.
    file: String,
    head: String,
    tail: String,
    used: HashSet<String>,
}
impl Out {
    fn new(dst: &Path) -> Res<Out> {
        Out::to(dst, To::File)
    }
    pub fn to(dst: &Path, to: To) -> Res<Out> {
        let mut out = Out { alias: None, w: Sink::Idle, dst: dst.into(), dir: to == To::Dir, done: vec![], file: String::new(), head: String::new(), tail: String::new(), used: HashSet::new() };
        if out.dir {
            return Ok(out);
        }
        let mut n = dst.file_name().ok_or("Ruta de destino no válida.")?.to_os_string();
        n.push(".parcial");
        let tmp = dst.with_file_name(n);
        let f = File::create(&tmp).map_err(io)?;
        out.done.push((tmp, dst.into()));
        out.w = if to == To::Zip {
            let stem = dst.file_stem().unwrap_or_default().to_string_lossy();
            let name = if stem.to_lowercase().ends_with(".sql") { stem.to_string() } else { format!("{stem}.sql") };
            Sink::Zip(Box::new(Zip::new(f, &name).map_err(io)?))
        } else {
            Sink::Plain(BufWriter::new(f))
        };
        Ok(out)
    }
    /// Empieza una base, con lo que va antes y después de su contenido. En una carpeta, cada archivo lleva los dos.
    fn open(&mut self, db: &str, head: String, tail: &str) -> Res<()> {
        self.tail = tail.into();
        if !self.dir {
            return self.put(&head);
        }
        self.head = head;
        let name = file_name(self.alias.as_deref().unwrap_or(db));
        // Nunca se escribe en una carpeta que ya exista: mezclaría archivos viejos y nuevos
        let free = (1..).map(|i| self.dst.join(if i == 1 { name.clone() } else { format!("{name} ({i})") })).find(|p| !p.exists() && !partial(p).exists()).unwrap();
        fs::create_dir(partial(&free)).map_err(io)?;
        self.done.push((partial(&free), free));
        Ok(())
    }
    /// Lo que sigue va en este archivo, si el destino es una carpeta. Los nombres, por orden, dan el orden de importación.
    fn part(&mut self, name: &str) -> Res<()> {
        if self.dir && self.file != name {
            self.shut()?;
            self.file = name.into();
        }
        Ok(())
    }
    /// Lo que además debe ir al principio de cada archivo.
    fn every(&mut self, s: &str) -> Res<()> {
        self.head += s;
        if self.dir && matches!(self.w, Sink::Idle) { Ok(()) } else { self.put(s) }
    }
    fn shut(&mut self) -> Res<()> {
        if !matches!(self.w, Sink::Idle) {
            let tail = std::mem::take(&mut self.tail);
            self.put(&tail)?;
            self.tail = tail;
        }
        self.w.close().map_err(io)
    }
    /// Termina la base que se abrió con `open`.
    fn end(&mut self) -> Res<()> {
        if !self.dir {
            let tail = std::mem::take(&mut self.tail);
            return self.put(&tail);
        }
        self.shut()?;
        self.file.clear();
        self.used.clear();
        Ok(())
    }
    fn put(&mut self, s: &str) -> Res<()> {
        if self.dir && matches!(self.w, Sink::Idle) {
            if s.trim().is_empty() {
                return Ok(());
            }
            let base = file_name(&self.file);
            // Windows no distingue «Clientes» de «clientes»
            let name = (1..).map(|i| if i == 1 { base.clone() } else { format!("{base} ({i})") }).find(|n| !self.used.contains(&n.to_lowercase())).unwrap();
            self.used.insert(name.to_lowercase());
            let at = &self.done.last().ok_or("Falta la carpeta de destino.")?.0;
            let mut w = BufWriter::new(File::create(at.join(format!("{name}.sql"))).map_err(io)?);
            w.write_all(self.head.as_bytes()).map_err(io)?;
            self.w = Sink::Plain(w);
        }
        match &mut self.w {
            Sink::Idle => Ok(()),
            Sink::Plain(w) => w.write_all(s.as_bytes()).map_err(io),
            Sink::Zip(w) => w.write_all(s.as_bytes()).map_err(io),
        }
    }
    pub fn finish(mut self) -> Res<()> {
        self.w.close().map_err(io)?;
        for (tmp, dst) in &self.done {
            fs::rename(tmp, dst).map_err(io)?;
        }
        Ok(())
    }
}
impl Drop for Out {
    fn drop(&mut self) {
        self.w = Sink::Idle; // Windows no borra un archivo abierto
        for (tmp, _) in &self.done {
            // Tras finish() ya no existen
            let _ = if self.dir { fs::remove_dir_all(tmp) } else { fs::remove_file(tmp) };
        }
    }
}

fn partial(p: &Path) -> PathBuf {
    let mut n = p.file_name().unwrap_or_default().to_os_string();
    n.push(".parcial");
    p.with_file_name(n)
}

/// Nombre válido en Windows.
fn file_name(s: &str) -> String {
    let s: String = s.chars().map(|c| if c.is_control() || "\\/:*?\"<>|".contains(c) { '_' } else { c }).take(120).collect();
    let s = s.trim_end_matches([' ', '.']);
    let stem = s.split('.').next().unwrap_or_default().to_uppercase();
    let odd = ["CON", "PRN", "AUX", "NUL"].contains(&&*stem) || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.ends_with(|c: char| c.is_ascii_digit()));
    if s.is_empty() || odd { format!("_{s}") } else { s.into() }
}

fn plain(c: &Cell) -> String {
    match c {
        Cell::Null => String::new(),
        Cell::Text(s) | Cell::Num { n: s } => s.clone(),
        Cell::Blob { b, .. } => format!("0x{b}"),
    }
}

/// Exporta el resultado completo de una consulta. Devuelve las filas escritas.
pub async fn export_query(c: &mut Conn, sql: &str, path: &Path, format: &str, target: &str, m: &Meter) -> Res<u64> {
    let e = c.engine();
    let mut out = Out::new(path)?;
    let mut n = 0u64;
    let mut cols: Vec<Col> = vec![];
    if format == "csv" {
        out.put("\u{feff}")?; // Excel necesita la marca para leer los acentos
    }
    if format == "json" {
        out.put("[")?;
    }
    c.stream(sql, true, |ev| {
        match ev {
            Ev::Cols(x) => {
                cols = x;
                if format == "csv" {
                    out.put(&csv_line(cols.iter().map(|c| c.name.clone()))?)?;
                }
            }
            Ev::Row(r) => {
                match format {
                    "csv" => out.put(&csv_line(r.iter().map(plain))?)?,
                    "json" => {
                        let o: serde_json::Map<String, serde_json::Value> = cols.iter().zip(&r).map(|(c, v)| (c.name.clone(), json(c, v))).collect();
                        out.put(if n == 0 { "\n  " } else { ",\n  " })?;
                        out.put(&serde_json::to_string(&o).unwrap())?;
                    }
                    _ => {
                        let names = cols.iter().map(|c| ident(e, &c.name)).collect::<Vec<_>>().join(", ");
                        let v = cols.iter().zip(&r).map(|(c, v)| dump_lit(e, c, v)).collect::<Vec<_>>().join(", ");
                        out.put(&format!("INSERT INTO {} ({names}) VALUES ({v});\n", ident(e, target)))?;
                    }
                }
                n += 1;
                m.rows(n);
                m.check()?;
            }
            Ev::Done(_) => {}
        }
        Ok(())
    })
    .await?;
    m.check()?;
    if format == "json" {
        out.put(if n == 0 { "]\n" } else { "\n]\n" })?;
    }
    out.finish()?;
    Ok(n)
}

fn csv_line(v: impl Iterator<Item = String>) -> Res<String> {
    let mut w = csv::WriterBuilder::new().terminator(csv::Terminator::CRLF).from_writer(vec![]);
    w.write_record(v.collect::<Vec<_>>()).map_err(|e| e.to_string())?;
    Ok(String::from_utf8(w.into_inner().map_err(|e| e.to_string())?).unwrap())
}

fn json(c: &Col, v: &Cell) -> serde_json::Value {
    use serde_json::Value;
    match v {
        Cell::Null => Value::Null,
        // Los enteros que JavaScript no representa con exactitud se quedan como texto
        Cell::Text(s) | Cell::Num { n: s } if c.num || matches!(v, Cell::Num { .. }) => match s.parse::<i64>() {
            Ok(i) if i.unsigned_abs() < 1 << 53 => i.into(),
            Ok(_) => s.clone().into(),
            Err(_) if c.ty.contains("FLOAT") || c.ty.contains("DOUBLE") || matches!(v, Cell::Num { .. }) => s.parse::<f64>().map(Value::from).unwrap_or(Value::String(s.clone())),
            Err(_) => s.clone().into(),
        },
        Cell::Text(s) if c.ty == "BOOL" => (s == "true").into(),
        Cell::Text(s) if c.ty.starts_with("JSON") => serde_json::from_str(s).unwrap_or(Value::String(s.clone())),
        v => plain(v).into(),
    }
}

pub fn dump_lit(e: Engine, c: &Col, v: &Cell) -> String {
    let text = |s: &str| match e {
        // El volcado fija SQL_MODE, así que la barra invertida siempre escapa
        Engine::Mysql => format!("'{}'", s.replace('\\', "\\\\").replace('\'', "''").replace('\n', "\\n").replace('\r', "\\r").replace('\0', "\\0")),
        _ => lit(e, s),
    };
    match v {
        Cell::Null => "NULL".into(),
        Cell::Num { n } if n.ends_with("inf") => if n.starts_with('-') { "-9e999" } else { "9e999" }.into(),
        Cell::Num { n } => n.clone(),
        Cell::Text(s) if c.num && !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || b"+-.eE".contains(&b)) && e != Engine::Sqlite => {
            if e == Engine::Postgres { format!("'{s}'") } else { s.clone() }
        }
        Cell::Text(s) => text(s),
        Cell::Blob { b, .. } => match e {
            Engine::Mysql if b.is_empty() => "''".into(),
            Engine::Mysql => format!("0x{b}"),
            Engine::Postgres => format!("'\\x{b}'"),
            Engine::Sqlite => format!("X'{b}'"),
        },
    }
}

/// En un volcado sin datos, separa las tablas de lo que conviene crear cuando ya tienen filas (claves foráneas, triggers, vistas).
pub const AFTER_DATA: &str = "-- Relaciones, triggers y vistas\n\n";

/// Si el volcado crea la base o las tablas, y si antes las borra (o solo las borra).
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Make {
    None,
    Create,
    Replace,
    Drop,
}

/// Qué se hace con las filas.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Rows {
    None,
    Insert,
    /// Las que repiten una clave se quedan como están.
    Ignore,
    /// Las que repiten una clave se sustituyen.
    Replace,
    /// Vaciar la tabla antes.
    Refill,
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct Parts {
    pub base: Make,
    pub tables: Make,
    pub rows: Rows,
    /// KB que ocupa como mucho cada INSERT; con 0, uno por fila.
    #[serde(default = "packet")]
    pub insert: usize,
    /// Dejar fuera por dónde va el AUTO_INCREMENT de cada tabla.
    #[serde(default)]
    pub restart: bool,
}

/// Cabe en max_allowed_packet y es rápido de importar.
fn packet() -> usize {
    500
}

impl Default for Parts {
    fn default() -> Parts {
        Parts { base: Make::None, tables: Make::Create, rows: Rows::Insert, insert: packet(), restart: false }
    }
}

/// Lo que se exporta de una base; `only` vacío = entera.
#[derive(Debug, Deserialize)]
pub struct Pick {
    pub db: String,
    pub only: Vec<(String, String)>,
}

/// Volcado de tablas, datos y vistas y, si es de la base entera, también de sus rutinas, eventos y secuencias.
pub async fn dump(c: &mut Conn, db: &str, path: &Path, only: &[(String, String)], data: bool, drop: bool) -> Res<u64> {
    let parts = Parts { tables: if drop { Make::Replace } else { Make::Create }, rows: if data { Rows::Insert } else { Rows::None }, ..Default::default() };
    dump_parts(c, db, path, only, parts, &Meter::default()).await
}

pub async fn dump_parts(c: &mut Conn, db: &str, path: &Path, only: &[(String, String)], parts: Parts, m: &Meter) -> Res<u64> {
    let mut out = Out::new(path)?;
    let n = dump_into(c, db, &mut out, only, parts, false, m).await?;
    out.finish()?;
    Ok(n)
}

/// Añade una base al destino. `named`: decir a cuál pertenece aunque no se cree, porque hay más en el mismo archivo.
pub async fn dump_into(c: &mut Conn, db: &str, out: &mut Out, only: &[(String, String)], parts: Parts, named: bool, m: &Meter) -> Res<u64> {
    if parts.tables == Make::None && parts.rows == Rows::None {
        return Err("Elige exportar las tablas, los datos o ambos.".into());
    }
    if parts.tables == Make::Drop && parts.rows != Rows::None {
        return Err("Si las tablas se borran y no se crean, no hay dónde insertar los datos.".into());
    }
    let e = c.engine();
    let all = schema::objects(c, db).await?;
    let mut objs: Vec<_> = all.into_iter().filter(|o| only.is_empty() || only.iter().any(|x| x.0 == o.schema && x.1 == o.name)).collect();
    let made = match e {
        Engine::Mysql => "MySQL",
        Engine::Postgres => "PostgreSQL",
        Engine::Sqlite => "SQLite",
    };
    // `import::info` reconoce el motor por esta línea
    let head = format!("-- Beavon · {} · {made}\n\n", db.replace('\n', " "));
    let gone = if matches!(parts.base, Make::Replace | Make::Drop) { format!("DROP DATABASE IF EXISTS {};\n", ident(e, db)) } else { String::new() };
    let first = "1 inicio";
    match e {
        Engine::Mysql => {
            let set = "SET NAMES utf8mb4;\nSET @TZ = @@TIME_ZONE;\nSET TIME_ZONE = '+00:00';\nSET FOREIGN_KEY_CHECKS = 0;\nSET SQL_MODE = 'NO_AUTO_VALUE_ON_ZERO';\n\n";
            out.open(db, head + set, "SET FOREIGN_KEY_CHECKS = 1;\nSET TIME_ZONE = @TZ;\n")?;
            out.part(first)?;
            // Los TIMESTAMP se escriben en UTC para poder restaurarlos en cualquier zona
            c.exec("SET time_zone = '+00:00'").await?;
            if parts.base != Make::None {
                let r = c.texts(&format!("SHOW CREATE DATABASE IF NOT EXISTS {}", ident(e, db))).await?;
                let make = r.first().and_then(|r| r[1].clone()).ok_or_else(|| format!("«{db}» ya no existe."))?;
                out.put(&format!("{gone}{make};\n"))?;
            }
            if named || parts.base != Make::None {
                let to = format!("USE {};\n\n", ident(e, db));
                out.every(&to)?;
            }
            c.exec("START TRANSACTION WITH CONSISTENT SNAPSHOT").await?;
        }
        Engine::Postgres => {
            out.open(db, head, "")?;
            out.part(first)?;
            if parts.base != Make::None {
                out.put(&format!("{gone}CREATE DATABASE {};\n", ident(e, db)))?;
            }
            // Una base no se puede crear y usar en la misma conexión: psql y la importación entienden \\connect
            let to = if named || parts.base != Make::None { format!("\\connect {}\n\n", ident(e, db)) } else { String::new() };
            // Una función puede nombrar a otra que todavía no existe
            let set = to + "SET check_function_bodies = false;\n\n";
            out.every(&set)?;
            c.exec("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY").await?;
            // Las particiones se omiten: sus filas ya salen por la tabla madre
            let order = c.texts("SELECT n.nspname, c.relname, c.oid FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind IN ('r','p','v','m') AND NOT c.relispartition ORDER BY c.oid").await?;
            let pos = |o: &schema::Object| order.iter().position(|r| r[0].as_deref() == Some(&o.schema) && r[1].as_deref() == Some(&o.name));
            objs.retain(|o| pos(o).is_some());
            objs.sort_by_key(pos);
        }
        Engine::Sqlite => {
            out.open(db, head + "PRAGMA foreign_keys = OFF;\nBEGIN;\n\n", "COMMIT;\nPRAGMA foreign_keys = ON;\n")?;
            out.part(first)?;
            c.exec("BEGIN").await?;
        }
    }
    let r = match parts {
        Parts { tables: Make::None, .. } => dump_only_rows(c, db, out, &objs, parts, m).await,
        _ => dump_body(c, db, out, &objs, only.is_empty(), parts, m).await,
    };
    m.check()?; // detenido: la conexión se cierra, y deshacer esperaría a leer las filas pendientes
    let _ = c.exec("ROLLBACK").await;
    if e == Engine::Mysql {
        c.exec("SET time_zone = @@GLOBAL.time_zone").await?;
    }
    let n = r?;
    out.end()?;
    Ok(n)
}

/// Solo filas, para tablas que ya existen donde se importe: primero las referidas, para no romper relaciones.
async fn dump_only_rows(c: &mut Conn, db: &str, out: &mut Out, objs: &[schema::Object], parts: Parts, m: &Meter) -> Res<u64> {
    let e = c.engine();
    let all = schema::tables(c, db).await?;
    let list: Vec<_> = objs.iter().filter(|o| !o.view).map(|o| (o.schema.clone(), o.name.clone())).collect();
    let order = by_dependency(&list, &all);
    let target = |t: &(String, String)| qualified(e, &TableRef { db: String::new(), schema: t.0.clone(), name: t.1.clone() });
    if parts.rows == Rows::Refill {
        out.part("3.000 vaciar")?;
        for t in order.iter().rev() {
            out.put(&format!("DELETE FROM {};\n", target(t)))?;
        }
        out.put("\n")?;
    }
    m.plan(order.iter().map(|t| objs.iter().find(|o| o.schema == t.0 && o.name == t.1).and_then(size)).collect());
    let mut total = 0;
    for (i, t) in order.iter().enumerate() {
        let Some(x) = all.iter().find(|x| x.schema == t.0 && x.name == t.1) else { continue };
        out.part(&format!("3.{:03} {}", i + 1, called(&t.0, &t.1)))?;
        total += dump_rows(c, out, &TableRef { db: db.into(), schema: t.0.clone(), name: t.1.clone() }, &target(t), &x.columns, parts, m).await?;
    }
    out.part(LINKS)?;
    if e == Engine::Postgres {
        for q in schema::pg_all_setvals(c, &order.iter().map(target).collect::<Vec<_>>()).await? {
            out.put(&format!("{q}\n"))?;
        }
    }
    Ok(total)
}

/// Principio y final de un INSERT según qué hacer con las claves repetidas.
pub fn insert_shape(e: Engine, rows: Rows, cs: &[&Column]) -> (&'static str, String) {
    let list = |l: &[&&Column]| l.iter().map(|c| ident(e, &c.name)).collect::<Vec<_>>().join(", ");
    let plain = ("INSERT INTO", String::new());
    match (e, rows) {
        (Engine::Mysql, Rows::Replace) => ("REPLACE INTO", String::new()),
        // INSERT IGNORE también callaría los valores que no caben y los recortaría
        (Engine::Mysql, Rows::Ignore) => cs.first().map_or(plain, |c| ("INSERT INTO", format!("\nON DUPLICATE KEY UPDATE {0} = {0}", ident(e, &c.name)))),
        (_, Rows::Ignore) => ("INSERT INTO", "\nON CONFLICT DO NOTHING".into()),
        (_, Rows::Replace) => {
            let (pk, rest): (Vec<&&Column>, Vec<&&Column>) = cs.iter().partition(|c| c.pk);
            // Una columna de identidad que no es clave no admite que se la cambie
            let set = rest.iter().filter(|c| !c.auto).map(|c| format!("{0} = EXCLUDED.{0}", ident(e, &c.name))).collect::<Vec<_>>().join(", ");
            match (pk.is_empty(), set.is_empty()) {
                (true, _) => plain,
                (_, true) => ("INSERT INTO", format!("\nON CONFLICT ({}) DO NOTHING", list(&pk))),
                _ => ("INSERT INTO", format!("\nON CONFLICT ({}) DO UPDATE SET {set}", list(&pk))),
            }
        }
        _ => plain,
    }
}

async fn dump_body(c: &mut Conn, db: &str, out: &mut Out, objs: &[schema::Object], whole: bool, parts: Parts, m: &Meter) -> Res<u64> {
    let e = c.engine();
    let data = parts.rows != Rows::None;
    let drop = matches!(parts.tables, Make::Replace | Make::Drop);
    // El archivo tiene que servir igual si las tablas ya existen
    let soft = parts.tables == Make::Create && !matches!(parts.rows, Rows::None | Rows::Insert);
    let with = |s: String| if soft { if_absent(e, &s) } else { s };
    let mut total = 0;
    let mut late: Vec<String> = vec![];
    // Sin el nombre de la base en MySQL, para poder importar en otra
    let target = |o: &schema::Object| qualified(e, &TableRef { db: String::new(), schema: o.schema.clone(), name: o.name.clone() });
    if drop {
        for o in objs.iter().rev() {
            let cascade = if e == Engine::Postgres { " CASCADE" } else { "" };
            let kind = if o.note == "materializada" { "MATERIALIZED VIEW" } else if o.view { "VIEW" } else { "TABLE" };
            out.put(&format!("DROP {kind} IF EXISTS {}{cascade};\n", target(o)))?;
        }
        out.put("\n")?;
    }
    if parts.tables == Make::Drop {
        return Ok(0);
    }
    let code = if whole { routines::list(c).await? } else { Default::default() };
    for n in &code.notes {
        out.put(&format!("-- AVISO: {}\n", n.replace('\n', " ")))?;
    }
    if e == Engine::Postgres {
        pg_prelude(c, out, objs, &code.list, drop).await?;
    } else {
        for r in code.list.iter().filter(|r| r.kind == "sequence") {
            out.put(&routines::script(e, r, drop))?;
        }
    }
    let tref = |o: &schema::Object| TableRef { db: db.into(), schema: o.schema.clone(), name: o.name.clone() };
    let tables: Vec<_> = objs.iter().filter(|o| !o.view).collect();
    // El catálogo se lee de una vez: tabla a tabla, con un servidor lejano, tardaría más que los datos
    let mut cols = match (e, objs) {
        (Engine::Sqlite, _) => Default::default(),
        (_, [o]) => [((o.schema.clone(), o.name.clone()), schema::columns(c, &tref(o)).await?)].into(),
        _ => schema::all_columns(c, db).await?,
    };
    let one = if let [o] = objs { Some(tref(o)) } else { None };
    let pg = if e == Engine::Postgres { Some(schema::pg_catalog(c, one.as_ref()).await?) } else { None };
    let mut made = if e == Engine::Mysql {
        let q: Vec<_> = tables.iter().map(|o| format!("SHOW CREATE TABLE {}", qualified(e, &tref(o)))).collect();
        c.many(&q).await?
    } else {
        vec![]
    }
    .into_iter();
    if !soft {
        m.plan(tables.iter().map(|o| if data { size(o) } else { Some(0) }).collect());
    }
    for o in &tables {
        out.part(&format!("2 {}", called(&o.schema, &o.name)))?;
        let t = tref(o);
        let cs = if e == Engine::Sqlite { schema::columns(c, &t).await? } else { cols.remove(&(o.schema.clone(), o.name.clone())).unwrap_or_default() };
        match e {
            Engine::Postgres => {
                let p = schema::pg_parts_of(pg.as_ref().unwrap(), &t, &cs);
                out.put(&format!("{}\n\n", p.create.into_iter().map(with).collect::<Vec<_>>().join("\n\n")))?;
                late.extend(p.fks.into_iter().map(|f| with(f.2)));
                // Sin OWNED BY, la secuencia de un serial quedaría suelta y sin reajustar
                for (seq, col) in p.owned {
                    out.put(&format!("ALTER SEQUENCE {seq} OWNED BY {}.{};\n\n", target(o), ident(e, &col)))?;
                }
            }
            Engine::Mysql => {
                let sql = made.next().and_then(|r| r.first().and_then(|r| r[1].clone())).ok_or_else(|| format!("«{}» ya no existe.", o.name))?;
                // MariaDB escribe la secuencia con su base, y el volcado puede restaurarse en otra
                let sql = sql.replace(&format!(" DEFAULT nextval({}.", ident(e, db)), " DEFAULT nextval(");
                out.put(&format!("{};\n\n", with(if parts.restart { no_counter(sql) } else { sql })))?
            }
            Engine::Sqlite => {
                // Índices y triggers después de los datos, para que no se disparen al importar
                let rows = c.texts(&format!("SELECT sql, type = 'table' FROM sqlite_master WHERE tbl_name = {} AND sql IS NOT NULL ORDER BY type = 'table' DESC, rowid", lit(e, &t.name))).await?;
                for r in rows {
                    let s = with(format!("{};", r[0].clone().unwrap_or_default()));
                    if r[1].as_deref() == Some("1") {
                        out.put(&format!("{s}\n\n"))?
                    } else {
                        late.push(s)
                    }
                }
            }
        }
        if soft {
            continue;
        }
        if data {
            total += dump_rows(c, out, &t, &target(o), &cs, parts, m).await?;
        } else {
            m.next();
        }
    }
    if soft {
        // Las tablas pueden traer ya sus relaciones: primero las referidas
        total = dump_only_rows(c, db, out, objs, parts, m).await?;
    }
    out.part(LINKS)?;
    if !data {
        out.put(AFTER_DATA)?;
    }
    for s in late {
        out.put(&format!("{s}\n\n"))?;
    }
    if data && !soft && e == Engine::Postgres {
        for q in schema::pg_all_setvals(c, &tables.iter().map(|o| target(o)).collect::<Vec<_>>()).await? {
            out.put(&format!("{q}\n"))?;
        }
    }
    for r in code.list.iter().filter(|r| r.kind != "sequence" && (e != Engine::Postgres || r.late)) {
        out.put(&routines::script(e, r, drop || soft))?;
    }
    dump_triggers(c, out, objs, soft).await?;
    let views: Vec<_> = objs.iter().filter(|o| o.view).collect();
    if e == Engine::Mysql {
        // Una vista puede usar otra que aún no existe: primero se crean vacías
        for o in &views {
            let cs = cols.remove(&(String::new(), o.name.clone())).unwrap_or_default().iter().map(|x| format!("1 AS {}", ident(e, &x.name))).collect::<Vec<_>>().join(", ");
            out.put(&format!("CREATE OR REPLACE VIEW {} AS SELECT {cs};\n", target(o)))?;
        }
    }
    for (i, o) in views.into_iter().enumerate() {
        out.part(&format!("5.{:03} {}", i + 1, called(&o.schema, &o.name)))?;
        let t = TableRef { db: db.into(), schema: o.schema.clone(), name: o.name.clone() };
        let mut s = schema::ddl(c, &t, true, &[]).await?;
        if e == Engine::Mysql {
            s = schema::mysql_view(s);
        } else {
            s = with(s);
        }
        out.put(&format!("{s}\n\n"))?;
    }
    Ok(total)
}

/// Triggers de MySQL y PostgreSQL (los de SQLite salen con su tabla). Van tras los datos para no dispararse al importar.
async fn dump_triggers(c: &mut Conn, out: &mut Out, objs: &[schema::Object], soft: bool) -> Res<()> {
    let e = c.engine();
    if e == Engine::Sqlite {
        return Ok(());
    }
    for t in schema::triggers(c).await? {
        if !objs.iter().any(|o| o.schema == t.schema && o.name == t.table) {
            continue;
        }
        for s in t.create {
            let s = if soft { if_absent(e, &s) } else { s };
            let gone = if soft && e == Engine::Mysql { format!("DROP TRIGGER IF EXISTS {};\n", ident(e, &t.name)) } else { String::new() };
            out.put(&if e == Engine::Mysql { format!("{gone}DELIMITER $$\n{s}$$\nDELIMITER ;\n\n") } else { format!("{s};\n\n") })?;
        }
    }
    Ok(())
}

/// Esquemas, enumerados, secuencias y funciones que las tablas necesitan.
async fn pg_prelude(c: &mut Conn, out: &mut Out, objs: &[schema::Object], code: &[routines::Routine], drop: bool) -> Res<()> {
    let e = Engine::Postgres;
    let mut schemas: Vec<&str> = objs.iter().map(|o| o.schema.as_str()).chain(code.iter().map(|r| r.schema.as_str())).collect();
    schemas.sort();
    schemas.dedup();
    for s in schemas.iter().filter(|s| **s != "public") {
        out.put(&(c.ddl(&format!("CREATE SCHEMA IF NOT EXISTS {}", ident(e, s)))? + ";\n"))?;
    }
    let ins = schemas.iter().map(|s| lit(e, s)).collect::<Vec<_>>().join(", ");
    if ins.is_empty() {
        return Ok(());
    }
    for r in c.texts(&format!("SELECT t.oid::regtype::text, string_agg(quote_literal(l.enumlabel), ', ' ORDER BY l.enumsortorder) FROM pg_type t JOIN pg_enum l ON l.enumtypid = t.oid JOIN pg_namespace n ON n.oid = t.typnamespace WHERE n.nspname IN ({ins}) GROUP BY t.oid")).await? {
        let (n, l) = (r[0].clone().unwrap_or_default(), r[1].clone().unwrap_or_default());
        out.put(&format!("DO $$ BEGIN CREATE TYPE {n} AS ENUM ({l}); EXCEPTION WHEN duplicate_object THEN NULL; END $$;\n"))?;
    }
    for r in code.iter().filter(|r| r.kind == "sequence") {
        out.put(&(c.ddl(&routines::script(e, r, drop))?.trim_end_matches(['\n', ';']).to_string() + ";\n\n"))?;
    }
    // Las secuencias de identidad (deptype 'i') las crea la propia tabla
    for r in c
        .texts(&format!("SELECT c.oid::regclass::text FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind = 'S' AND n.nspname IN ({ins}) AND NOT EXISTS(SELECT 1 FROM pg_depend d WHERE d.objid = c.oid AND d.deptype = 'i')"))
        .await?
    {
        out.put(&(c.ddl(&format!("CREATE SEQUENCE IF NOT EXISTS {}", r[0].clone().unwrap_or_default()))? + ";\n"))?;
    }
    out.put("\n")?;
    for r in code.iter().filter(|r| r.kind != "sequence" && !r.late) {
        out.put(&routines::script(e, r, drop))?;
    }
    Ok(())
}

/// Archivo para lo que necesita que ya estén todas las tablas.
const LINKS: &str = "4 relaciones y triggers";

fn called(schema: &str, name: &str) -> String {
    if schema.is_empty() || schema == "public" { name.into() } else { format!("{schema}.{name}") }
}

/// La misma sentencia, pero que no falle si lo que crea ya existe.
fn if_absent(e: Engine, s: &str) -> String {
    for k in ["CREATE TABLE ", "CREATE VIRTUAL TABLE ", "CREATE INDEX ", "CREATE UNIQUE INDEX "] {
        if let Some(rest) = s.strip_prefix(k) {
            return format!("{k}IF NOT EXISTS {rest}");
        }
    }
    match e {
        Engine::Mysql => s.into(),
        // Una vista trae detrás sus triggers
        Engine::Sqlite => ["VIEW", "TRIGGER"].iter().fold(format!("\n\n{s}"), |s, k| s.replace(&format!("\n\nCREATE {k} "), &format!("\n\nCREATE {k} IF NOT EXISTS "))).split_off(2),
        Engine::Postgres if s.starts_with("CREATE OR REPLACE ") || s.starts_with("COMMENT ") => s.into(),
        Engine::Postgres => format!("DO $si_falta$ BEGIN\n{};\nEXCEPTION WHEN duplicate_object OR duplicate_table THEN NULL; END $si_falta$;", s.trim_end().trim_end_matches(';')),
    }
}

/// CREATE TABLE de MySQL sin `AUTO_INCREMENT=n` entre las opciones de la tabla.
fn no_counter(sql: String) -> String {
    let Some(at) = sql.rfind("\n) ") else { return sql };
    let (body, opts) = sql.split_at(at);
    let Some((a, b)) = opts.split_once(" AUTO_INCREMENT=").filter(|(a, _)| !a.contains('\'')) else { return sql };
    format!("{body}{a}{}", b.trim_start_matches(|c: char| c.is_ascii_digit()))
}

/// Filas de una tabla según el catálogo, si las sabe.
fn size(o: &schema::Object) -> Option<u64> {
    o.rows.and_then(|n| n.try_into().ok())
}

async fn dump_rows(c: &mut Conn, out: &mut Out, t: &TableRef, target: &str, cs: &[Column], parts: Parts, m: &Meter) -> Res<u64> {
    m.check()?;
    m.say(&t.name);
    let e = c.engine();
    let names = cs.iter().filter(|c| !c.generated).map(|c| ident(e, &c.name)).collect::<Vec<_>>().join(", ");
    if names.is_empty() {
        m.next();
        return Ok(0);
    }
    let over = if e == Engine::Postgres && cs.iter().any(|c| c.auto) { " OVERRIDING SYSTEM VALUE" } else { "" };
    let (verb, tail) = insert_shape(e, parts.rows, &cs.iter().filter(|c| !c.generated).collect::<Vec<_>>());
    let head = format!("{verb} {target} ({names}){over} VALUES\n");
    let (mut n, mut size) = (0u64, 0usize);
    let mut cols = vec![];
    c.stream(&format!("SELECT {names} FROM {}", qualified(e, t)), true, |ev| {
        match ev {
            Ev::Cols(x) => cols = x,
            Ev::Row(r) => {
                let v = format!("({})", cols.iter().zip(&r).map(|(c, v)| dump_lit(e, c, v)).collect::<Vec<_>>().join(", "));
                if size == 0 || size + v.len() > parts.insert * 1024 {
                    if size > 0 {
                        out.put(&format!("{tail};\n"))?;
                    }
                    out.put(&head)?;
                    size = head.len();
                } else {
                    out.put(",\n")?;
                }
                size += v.len();
                out.put(&v)?;
                n += 1;
                m.rows(n);
                m.check()?;
            }
            Ev::Done(_) => {}
        }
        Ok(())
    })
    .await?;
    if n > 0 {
        out.put(&format!("{tail};\n\n"))?;
    }
    m.next();
    Ok(n)
}

#[derive(Serialize)]
pub struct Imported {
    pub done: usize,
    pub error: Option<String>,
    /// Lo que se cambió u omitió sin que falte ningún dato.
    pub notes: Vec<String>,
}

/// Ejecuta un archivo .sql propio y se detiene en el primer error.
pub async fn run_file(c: &mut Conn, path: &Path) -> Res<Imported> {
    import::run(c, path, "", |_, _, _| {}).await
}

#[derive(Serialize)]
pub struct CsvPreview {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub delimiter: char,
}

fn delimiter(first: &str) -> u8 {
    *b",;\t|".iter().max_by_key(|&&d| first.bytes().filter(|&b| b == d).count()).filter(|&&d| first.as_bytes().contains(&d)).unwrap_or(&b',')
}

/// CSV abierto por partes, con el separador que indica su primera línea. `probe`: bytes que se miran para saber la codificación.
fn open_csv(path: &Path, probe: u64, flexible: bool) -> Res<(csv::Reader<impl Read>, char)> {
    let mut r = BufReader::with_capacity(1 << 16, text_reader(path, probe)?);
    let head = String::from_utf8_lossy(r.fill_buf().map_err(io)?).into_owned();
    let d = delimiter(head.lines().next().unwrap_or(""));
    Ok((csv::ReaderBuilder::new().delimiter(d).flexible(flexible).from_reader(r), d as char))
}

pub fn csv_preview(path: &Path) -> Res<CsvPreview> {
    let (mut r, delimiter) = open_csv(path, 1 << 20, true)?;
    let headers = r.headers().map_err(|e| e.to_string())?.iter().map(str::to_string).collect();
    let rows = r.records().take(5).map(|x| x.map(|x| x.iter().map(str::to_string).collect()).map_err(|e| e.to_string())).collect::<Res<_>>()?;
    Ok(CsvPreview { headers, rows, delimiter })
}

/// Inserta un CSV en una tabla. `map[i]` es la columna de destino del campo i, o vacío para omitirlo.
pub async fn import_csv(c: &mut Conn, t: &TableRef, path: &Path, map: &[String], empty_null: bool) -> Res<u64> {
    let cs = schema::columns(c, t).await?;
    let (mut r, _) = open_csv(path, u64::MAX, false)?;
    // Por debajo de los parámetros que admite cada motor (SQLite, 32.766)
    let used = map.iter().filter(|m| !m.is_empty()).count();
    let most = if used == 0 { 1 } else { (30_000 / used).clamp(1, 500) };
    c.exec("BEGIN").await?;
    let mut n = 0u64;
    let res: Res<()> = async {
        let (mut rows, mut size) = (vec![], 0);
        let mut it = r.records();
        loop {
            let rec = it.next().transpose().map_err(|e| e.to_string())?;
            let end = rec.is_none();
            if let Some(rec) = rec {
                size += rec.as_slice().len();
                let set: Vec<_> = map
                    .iter()
                    .zip(rec.iter())
                    .filter(|(m, _)| !m.is_empty())
                    .map(|(m, v)| {
                        let bin = v.strip_prefix("0x").filter(|h| is_bin(&cs, m) && h.len() % 2 == 0);
                        let cell = match bin {
                            Some(h) => Cell::Blob { b: h.into(), len: h.len() / 2 },
                            None if v.is_empty() && empty_null => Cell::Null,
                            None => Cell::Text(v.into()),
                        };
                        (m.clone(), cell)
                    })
                    .collect();
                rows.push(set);
            }
            if !rows.is_empty() && (end || rows.len() >= most || size > 1 << 20) {
                insert_rows(c, t, &cs, std::mem::take(&mut rows), &mut n).await?;
                size = 0;
            }
            if end {
                return Ok(());
            }
        }
    }
    .await;
    match res {
        Ok(()) => c.exec("COMMIT").await.map(|_| n),
        Err(m) => {
            let _ = c.exec("ROLLBACK").await;
            Err(m)
        }
    }
}

/// Inserta el bloque de una vez; si falla, lo repite fila a fila para decir cuál es la mala.
async fn insert_rows(c: &mut Conn, t: &TableRef, cs: &[Column], rows: Vec<Vec<(String, Cell)>>, n: &mut u64) -> Res<()> {
    let e = c.engine();
    if rows.len() > 1 {
        c.exec("SAVEPOINT bloque").await?;
        let (sql, p) = insert_sql(e, t, cs, &rows)?;
        match c.exec_bind(&sql, &p).await {
            Ok(_) => {
                *n += rows.len() as u64;
                return Ok(());
            }
            Err(m) if lost(&m) || c.log.stop.as_ref().is_some_and(|s| s.load(std::sync::atomic::Ordering::Relaxed)) => return Err(format!("{m} No se importó nada.")),
            Err(_) => c.exec("ROLLBACK TO SAVEPOINT bloque").await?,
        }
    }
    for set in rows {
        let (sql, p) = row_sql(e, t, cs, &RowChange::Insert { set })?;
        c.exec_bind(&sql, &p).await.map_err(|m| format!("Fila {}: {m}. No se importó nada.", *n + 1))?;
        *n += 1;
    }
    Ok(())
}

fn is_bin(cs: &[Column], n: &str) -> bool {
    cs.iter().any(|c| c.name == n && ["blob", "binary", "bytea"].iter().any(|k| c.ty.to_ascii_lowercase().contains(k)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters() {
        let t = |o: &str| format!("CREATE TABLE `t` (\n  `a` int NOT NULL AUTO_INCREMENT COMMENT ' AUTO_INCREMENT=5'\n) ENGINE=InnoDB{o}");
        assert_eq!(no_counter(t(" AUTO_INCREMENT=42 DEFAULT CHARSET=utf8mb4")), t(" DEFAULT CHARSET=utf8mb4"));
        for s in [t(""), t(" COMMENT='va por AUTO_INCREMENT=9'")] {
            assert_eq!(no_counter(s.clone()), s);
        }
    }

    #[test]
    fn names() {
        for (a, b) in [("ventas", "ventas"), ("a/b:c", "a_b_c"), ("con", "_con"), ("COM1.x", "_COM1.x"), ("fin. ", "fin"), ("..", "_")] {
            assert_eq!(file_name(a), b);
        }
    }
}
