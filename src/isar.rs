//! Bases de Isar 3, la base local de Flutter. El archivo solo se lee, sin bloquearlo: su contenido pasa a una copia SQLite temporal,
//! de solo lectura, y con ella funciona todo lo demás.
//! Por dentro son páginas de libmdbx: una tabla por colección, `_info` con los esquemas en JSON y `_l_…` con los enlaces.
use crate::{
    db::{err, Config, Engine, Res, Session},
    ddl::ident,
};
use serde_json::{Map, Value};
use sqlx::{
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqliteSynchronous},
    AssertSqlSafe, ConnectOptions, Connection, SqliteConnection,
};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::runtime::Handle;

/// Versión que se enseña junto al nombre.
pub const VERSION: &str = "3";
/// Desde este tamaño se pregunta antes de hacer la copia.
const BIG: u64 = 300 << 20;
const BUSY: &str = "La aplicación está guardando datos en esta base de datos. Espera un momento y vuelve a intentarlo, ciérrala o abre una copia del archivo.";
const MAGIC: u64 = 0x59659DBDEF4C11 << 8;
/// Cabecera de cada página.
const HEAD: usize = 20;

fn bad<T>() -> Res<T> {
    Err("El archivo Isar está dañado o incompleto y no se puede leer.".into())
}

fn at(b: &[u8], i: usize, n: usize) -> Res<&[u8]> {
    i.checked_add(n).and_then(|e| b.get(i..e)).map_or_else(bad, Ok)
}

fn uint(b: &[u8], i: usize, n: usize) -> Res<u64> {
    Ok(at(b, i, n)?.iter().rev().fold(0, |a, x| a << 8 | *x as u64))
}

fn id(b: &[u8]) -> Res<i64> {
    if b.len() == 8 { Ok((uint(b, 0, 8)? ^ 1 << 63) as i64) } else { bad() }
}

/// Reconoce el archivo por su principio.
pub fn is_isar(head: &[u8]) -> bool {
    uint(head, HEAD, 8).is_ok_and(|m| m & !0xff == MAGIC)
}

/// Lee un trozo del archivo. En Windows, Isar lo bloquea mientras guarda, casi siempre unos milisegundos: se espera hasta 3 segundos.
fn chunk(mut f: &File, from: u64, n: usize) -> Res<Vec<u8>> {
    for _ in 0..30 {
        let mut b = Vec::with_capacity(n);
        match f.seek(SeekFrom::Start(from)).and_then(|_| f.take(n as u64).read_to_end(&mut b)) {
            Err(e) if cfg!(windows) && e.raw_os_error() == Some(33) => std::thread::sleep(Duration::from_millis(100)),
            r => return r.map(|_| b).map_err(|e| format!("No se pudo leer el archivo Isar: {e}")),
        }
    }
    Err(BUSY.into())
}

// ---------------------------------------------------------------- páginas

type Each<'a> = &'a mut dyn FnMut(&[u8], &[u8]) -> Res<()>;

struct Isar {
    file: File,
    len: u64,
    size: usize,
    /// Última transacción confirmada al abrir y raíz del árbol principal.
    txn: u64,
    main: u32,
}

impl Isar {
    fn open(path: &Path) -> Res<Isar> {
        let io = |e: std::io::Error| format!("No se pudo abrir {}: {e}", path.display());
        let file = File::open(path).map_err(io)?;
        let head = chunk(&file, 0, HEAD + 48)?;
        if head.starts_with(b"SQLite format 3\0") {
            return Err("Este archivo es de SQLite, no de Isar 3. Isar 4 también puede guardar así sus datos. En «Motor», elige SQLite para abrirlo.".into());
        }
        if !is_isar(&head) {
            return Err("Este archivo no es una base de datos de Isar 3, o está dañado o cifrado.".into());
        }
        let size = uint(&head, HEAD + 44, 4)? as usize;
        if !(256..=65536).contains(&size) || !size.is_power_of_two() {
            return bad();
        }
        let mut db = Isar { len: file.metadata().map_err(io)?.len(), file, size, txn: 0, main: 0 };
        (db.txn, db.main) = db.newest()?;
        Ok(db)
    }

    fn read(&self, from: u64, n: usize) -> Res<Vec<u8>> {
        if from + n as u64 > self.len {
            return bad();
        }
        let b = chunk(&self.file, from, n)?;
        if b.len() == n { Ok(b) } else { bad() }
    }

    /// De las tres cabeceras del archivo, la confirmada más reciente.
    fn newest(&self) -> Res<(u64, u32)> {
        let mut best = None;
        for n in 0..3 {
            let m = self.read((n * self.size + HEAD) as u64, 184)?;
            let txn = uint(&m, 8, 8)?;
            // 3 es el formato actual de libmdbx y 2 el anterior, con las mismas páginas
            let known = [2, 3].contains(&(uint(&m, 0, 8)?.wrapping_sub(MAGIC) & !64));
            if known && txn > 0 && txn == uint(&m, 176, 8)? {
                best = best.max(Some((txn, uint(&m, 96, 4)? as u32)));
            }
        }
        best.map_or_else(bad, Ok)
    }

    /// Recorre un árbol en orden de clave. `inner`: los valores repetidos de una clave, que no pueden tener otros dentro.
    fn walk(&self, root: u32, inner: bool, f: Each) -> Res<()> {
        let mut left = self.len / self.size as u64; // un archivo dañado podría formar un ciclo
        if root == u32::MAX { Ok(()) } else { self.page(root, inner, &mut left, 0, f) }
    }

    fn page(&self, n: u32, inner: bool, left: &mut u64, deep: u8, f: Each) -> Res<()> {
        if deep > 32 || *left == 0 {
            return bad();
        }
        *left -= 1;
        let p = self.read(n as u64 * self.size as u64, self.size)?;
        if uint(&p, 16, 4)? != n as u64 {
            return bad();
        }
        if uint(&p, 10, 2)? & 1 == 0 {
            return self.leaf(&p, inner, f);
        }
        for i in 0..uint(&p, 12, 2)? as usize / 2 {
            let o = HEAD + uint(&p, HEAD + i * 2, 2)? as usize;
            self.page(uint(&p, o, 4)? as u32, inner, left, deep + 1, f)?;
        }
        Ok(())
    }

    fn leaf(&self, p: &[u8], inner: bool, f: Each) -> Res<()> {
        let flags = uint(p, 10, 2)?;
        let n = uint(p, 12, 2)? as usize / 2;
        // Página de valores de igual tamaño, sin índice
        if flags & 0x20 != 0 {
            let k = uint(p, 8, 2)? as usize;
            return (0..n).try_for_each(|i| f(at(p, HEAD + i * k, k)?, &[]));
        }
        if flags & 2 == 0 {
            return bad();
        }
        for i in 0..n {
            let o = HEAD + uint(p, HEAD + i * 2, 2)? as usize;
            let (len, kind, k) = (uint(p, o, 4)? as usize, uint(p, o + 4, 1)?, uint(p, o + 6, 2)? as usize);
            let key = at(p, o + 8, k)?;
            let v = o + 8 + k;
            match kind {
                0 => f(key, at(p, v, len)?)?,
                1 => f(key, &self.read(uint(p, v, 4)? * self.size as u64 + HEAD as u64, len)?)?, // valor grande, en páginas propias
                2 => f(key, at(p, v, 48)?)?,                                                      // otro árbol con nombre
                4 if !inner => self.leaf(at(p, v, len)?, true, &mut |d, _| f(key, d))?,
                6 if !inner => self.walk(uint(p, v + 8, 4)? as u32, true, &mut |d, _| f(key, d))?,
                _ => return bad(),
            }
        }
        Ok(())
    }

    /// Raíz de cada tabla interna.
    fn tables(&self) -> Res<HashMap<Vec<u8>, u32>> {
        let mut out = HashMap::new();
        self.walk(self.main, false, &mut |k, v| {
            out.insert(k.to_vec(), uint(v, 8, 4)? as u32);
            Ok(())
        })?;
        Ok(out)
    }

    fn schemas(&self, tables: &HashMap<Vec<u8>, u32>) -> Res<Vec<Value>> {
        let info = tables.get(&b"_info"[..]).ok_or("Este archivo usa el mismo formato que Isar, pero no lo creó Isar.")?;
        let mut out: Vec<Value> = vec![];
        self.walk(*info, false, &mut |k, v| {
            if k == b"version" && v.len() == 8 {
                return Err("Esta base de datos es de Isar 2, que Beavon no puede leer. Ábrela una vez con la aplicación actualizada a Isar 3 y vuelve a intentarlo.".into());
            }
            out.push(serde_json::from_slice(v).or_else(|_| bad())?);
            Ok(())
        })?;
        match out.iter().find(|c| c["version"] != 2) {
            Some(c) if c["version"] == 3 => Err("Esta base de datos es de Isar 4, que Beavon todavía no puede leer.".into()),
            Some(_) => Err("Esta base de datos usa una versión de Isar que Beavon no conoce.".into()),
            None => Ok(out),
        }
    }
}

// ---------------------------------------------------------------- objetos

enum Val {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl Val {
    fn json(self) -> Value {
        match self {
            Val::Null => Value::Null,
            Val::Bool(b) => b.into(),
            Val::Int(i) => i.into(),
            Val::Real(f) if f.is_infinite() => f.to_string().into(),
            Val::Real(f) => f.into(),
            Val::Text(s) => s.into(),
            Val::Blob(b) => b.into(),
        }
    }

    fn len(&self) -> usize {
        match self {
            Val::Text(s) => s.len(),
            Val::Blob(b) => b.len(),
            _ => 8,
        }
    }
}

/// Bytes de un tipo en la parte fija del objeto; lo que no cabe ahí ocupa 3, con la posición de su contenido.
fn width(ty: &str) -> usize {
    match ty {
        "Bool" | "Byte" => 1,
        "Int" | "Float" => 4,
        "Long" | "Double" | "DateTime" => 8,
        _ => 3,
    }
}

fn scalar(ty: &str, b: &[u8], i: usize) -> Res<Val> {
    let v = uint(b, i, width(ty))?;
    Ok(match ty {
        "Bool" if v == 0 => Val::Null,
        "Bool" => Val::Bool(v == 2),
        "Byte" => Val::Int(v as i64),
        "Int" if v as i32 == i32::MIN => Val::Null,
        "Int" => Val::Int((v as i32).into()),
        "Float" if f32::from_bits(v as u32).is_nan() => Val::Null,
        "Float" => Val::Real(f32::from_bits(v as u32).to_string().parse().unwrap_or(f64::NAN)), // 0.1 y no 0.10000000149011612
        "Double" if f64::from_bits(v).is_nan() => Val::Null,
        "Double" => Val::Real(f64::from_bits(v)),
        _ if v as i64 == i64::MIN => Val::Null,
        _ => Val::Int(v as i64),
    })
}

struct Prop<'a> {
    name: &'a str,
    ty: &'a str,
    target: &'a Value,
    at: usize,
}

fn props(col: &Value) -> Vec<Prop<'_>> {
    let mut at = 2;
    let mut out = vec![];
    for p in list(col, "properties") {
        let ty = text(p, "type");
        // Una propiedad que se quitó pierde el nombre, pero sigue ocupando su sitio
        if let Some(name) = p["name"].as_str() {
            out.push(Prop { name, ty, target: &p["target"], at });
        }
        at += width(ty);
    }
    out
}

fn list<'a>(v: &'a Value, k: &str) -> &'a [Value] {
    v[k].as_array().map_or(&[], |a| a)
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}

fn object(all: &[Value], target: &Value, b: &[u8], deep: u8) -> Res<Value> {
    let col = all.iter().find(|c| c["name"] == *target).ok_or("Al archivo Isar le falta el esquema de un objeto.")?;
    if deep > 32 {
        return bad();
    }
    Ok(Value::Object(props(col).iter().map(|p| Ok((p.name.to_string(), value(all, p, b, deep)?.json()))).collect::<Res<Map<_, _>>>()?))
}

fn value(all: &[Value], p: &Prop, b: &[u8], deep: u8) -> Res<Val> {
    let fixed = uint(b, 0, 2)? as usize;
    if p.at >= fixed {
        return Ok(if p.ty == "Byte" { Val::Int(0) } else { Val::Null }); // fila anterior a la propiedad
    }
    if width(p.ty) != 3 {
        return scalar(p.ty, b, p.at);
    }
    let start = uint(b, p.at, 3)? as usize;
    if start == 0 {
        return Ok(Val::Null);
    }
    if start < fixed {
        return bad();
    }
    let n = uint(b, start, 3)? as usize;
    let start = start + 3;
    let one = |ty: &str, b: &[u8]| -> Res<Value> { if ty == "String" { Ok(String::from_utf8_lossy(b).into()) } else { object(all, p.target, b, deep + 1) } };
    let items: Vec<Value> = match p.ty.strip_suffix("List") {
        None if p.ty == "String" => return Ok(Val::Text(String::from_utf8_lossy(at(b, start, n)?).into())),
        None => return Ok(Val::Text(one(p.ty, at(b, start, n)?)?.to_string())),
        Some("Byte") => return Ok(Val::Blob(at(b, start, n)?.into())),
        Some(el) if width(el) != 3 => {
            at(b, start, n * width(el))?;
            (0..n).map(|i| Ok(scalar(el, b, start + i * width(el))?.json())).collect::<Res<_>>()?
        }
        Some(el) => {
            let sizes = at(b, start, n * 3)?;
            let mut from = start + n * 3;
            (0..n)
                .map(|i| match uint(sizes, i * 3, 3)? as usize {
                    0 => Ok(Value::Null),
                    len => {
                        from += len - 1;
                        one(el, at(b, from + 1 - len, len - 1)?)
                    }
                })
                .collect::<Res<_>>()?
        }
    };
    Ok(Val::Text(Value::Array(items).to_string()))
}

// ---------------------------------------------------------------- copia en SQLite

fn q(name: &str) -> String {
    ident(Engine::Sqlite, name)
}

/// Nombre libre: Isar distingue mayúsculas y SQLite no.
fn free(taken: &mut HashSet<String>, name: &str) -> String {
    let mut n = name.to_string();
    while !taken.insert(n.to_ascii_lowercase()) {
        n.push('_');
    }
    n
}

/// Filas que se insertan con una sola sentencia.
struct Rows<'a> {
    c: &'a mut SqliteConnection,
    table: String,
    cols: usize,
    vals: Vec<Val>,
    bytes: usize,
}

impl Rows<'_> {
    fn add(&mut self, row: impl Iterator<Item = Res<Val>>) -> Res<()> {
        for v in row {
            let v = v?;
            self.bytes += v.len();
            self.vals.push(v);
        }
        // SQLite admite 32.766 valores por sentencia
        if self.vals.len() + self.cols > 2000 || self.bytes > 4 << 20 { self.flush() } else { Ok(()) }
    }

    fn flush(&mut self) -> Res<()> {
        if self.vals.is_empty() {
            return Ok(());
        }
        let one = format!("({})", vec!["?"; self.cols].join(","));
        let sql = format!("INSERT INTO {} VALUES {}", self.table, vec![one; self.vals.len() / self.cols].join(","));
        let mut s = sqlx::query(AssertSqlSafe(sql));
        for v in self.vals.drain(..) {
            s = match v {
                Val::Null => s.bind(None::<i64>),
                Val::Bool(b) => s.bind(b),
                Val::Int(i) => s.bind(i),
                Val::Real(f) => s.bind(f),
                Val::Text(t) => s.bind(t),
                Val::Blob(b) => s.bind(b),
            };
        }
        self.bytes = 0;
        Handle::current().block_on(s.execute(&mut *self.c)).map_err(err).map(|_| ())
    }
}

fn fill(db: &Isar, c: &mut SqliteConnection) -> Res<()> {
    let run = |c: &mut SqliteConnection, sql: String| Handle::current().block_on(sqlx::raw_sql(AssertSqlSafe(sql)).execute(c)).map_err(err).map(|_| ());
    let tables = db.tables()?;
    let all = db.schemas(&tables)?;
    let mut taken = HashSet::new();
    // Colección, su tabla y su columna de id. El archivo no dice cómo se llama el id en la aplicación.
    let cols: Vec<(&Value, String, String)> = all
        .iter()
        .filter(|c| c["embedded"] != true)
        .map(|c| {
            let mut names = props(c).iter().map(|p| p.name.to_ascii_lowercase()).collect::<HashSet<_>>();
            let key = if names.contains("id") { "isar_id" } else { "id" };
            (c, free(&mut taken, text(c, "name")), free(&mut names, key))
        })
        .collect();
    run(c, "BEGIN".into())?;
    let mut indexes = vec![];
    for (col, table, key) in &cols {
        let props = props(col);
        let mut names = HashSet::from([key.to_ascii_lowercase()]);
        let named: Vec<String> = props.iter().map(|p| free(&mut names, p.name)).collect();
        let defs: String = props.iter().zip(&named).map(|(p, n)| {
            let ty = match p.ty { "Bool" => "BOOLEAN", "Byte" | "Int" | "Long" | "DateTime" => "INTEGER", "Float" | "Double" => "REAL", "String" => "TEXT", "ByteList" => "BLOB", _ => "JSON" };
            format!(", {} {ty}", q(n))
        }).collect();
        run(c, format!("CREATE TABLE {} ({} INTEGER PRIMARY KEY{defs})", q(table), q(key)))?;
        let name = text(col, "name");
        let mut rows = Rows { c: &mut *c, table: q(table), cols: props.len() + 1, vals: vec![], bytes: 0 };
        if let Some(root) = tables.get(name.as_bytes()) {
            db.walk(*root, false, &mut |k, v| rows.add(std::iter::once(id(k).map(Val::Int)).chain(props.iter().map(|p| value(&all, p, v, 0)))))?;
        }
        rows.flush()?;
        for i in list(col, "indexes") {
            // Los índices por elementos de una lista no tienen equivalente en SQLite
            let on: Option<Vec<String>> = list(i, "properties").iter().map(|x| props.iter().position(|p| p.name == text(x, "name") && !p.ty.ends_with("List")).map(|n| q(&named[n]))).collect();
            if let Some(on) = on.filter(|l| !l.is_empty()) {
                let unique = if i["unique"] == true { "UNIQUE " } else { "" };
                indexes.push(format!("CREATE {unique}INDEX {} ON {} ({})", q(&free(&mut taken, &format!("{table}_{}", text(i, "name")))), q(table), on.join(", ")));
            }
        }
    }
    for (col, table, key) in &cols {
        for l in list(col, "links") {
            let name = text(l, "name");
            let Some((_, to, to_key)) = cols.iter().find(|x| x.0["name"] == l["target"]) else { continue };
            let mut two = HashSet::new();
            let (a, b) = (free(&mut two, &format!("{table}_id")), free(&mut two, &format!("{name}_id")));
            let link = q(&free(&mut taken, &format!("{table}_{name}")));
            run(c, format!("CREATE TABLE {link} ({a} INTEGER NOT NULL REFERENCES {} ({}), {b} INTEGER NOT NULL REFERENCES {} ({}), PRIMARY KEY ({a}, {b})) WITHOUT ROWID", q(table), q(key), q(to), q(to_key), a = q(&a), b = q(&b)))?;
            let mut rows = Rows { c: &mut *c, table: link, cols: 2, vals: vec![], bytes: 0 };
            if let Some(root) = tables.get(format!("_l_{}_{name}", text(col, "name")).as_bytes()) {
                db.walk(*root, false, &mut |k, v| rows.add([id(k), id(v)].into_iter().map(|x| x.map(Val::Int))))?;
            }
            rows.flush()?;
        }
    }
    for sql in indexes {
        let _ = run(c, sql); // solo aceleran: sin uno de ellos los datos se ven igual
    }
    run(c, "COMMIT".into())
}

fn copy(from: &Path, to: &Path) -> Res<()> {
    let rt = Handle::current();
    for _ in 0..4 {
        let db = Isar::open(from)?;
        let _ = fs::remove_file(to);
        let o = SqliteConnectOptions::new().filename(to).create_if_missing(true).foreign_keys(false).journal_mode(SqliteJournalMode::Off).synchronous(SqliteSynchronous::Off).disable_statement_logging();
        let mut c = rt.block_on(o.connect()).map_err(err)?;
        let r = fill(&db, &mut c);
        let _ = rt.block_on(c.close());
        // Si la aplicación guardó algo mientras tanto, lo leído puede mezclar dos momentos: se repite
        if db.newest().is_ok_and(|n| n.0 == db.txn) {
            return r;
        }
    }
    Err(BUSY.into())
}

/// Copia temporal. Se borra cuando ya no la usa nadie.
pub struct Temp(PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        let p = std::mem::take(&mut self.0);
        // Las conexiones tardan un poco en soltar el archivo
        std::thread::spawn(move || (0..100).any(|_| gone(&p) || { std::thread::sleep(Duration::from_millis(100)); false }));
    }
}

fn gone(p: &Path) -> bool {
    fs::remove_file(p).map_or_else(|e| e.kind() == std::io::ErrorKind::NotFound, |_| true)
}

fn folder(conns: &Path) -> PathBuf {
    conns.with_file_name("isar")
}

/// Borra las copias que queden. Devuelve si no queda ninguna.
pub fn clean(conns: &Path) -> bool {
    let Ok(dir) = fs::read_dir(folder(conns)) else { return true };
    dir.flatten().map(|f| f.path()).filter(|p| p.extension().is_some_and(|e| e == "db")).fold(true, |ok, p| gone(&p) && ok)
}

/// Comprueba que el archivo se puede leer.
pub fn check(path: &str) -> Res<String> {
    let db = Isar::open(Path::new(path))?;
    db.schemas(&db.tables()?)?;
    Ok(VERSION.into())
}

/// La sesión de una conexión guardada. Con Isar, sobre una copia recién hecha que comparten todas sus pestañas.
pub async fn session(cfg: Config, password: String, conns: &Path, sure: bool) -> Res<Session> {
    if !cfg.isar {
        return Ok(Session::new(cfg, password));
    }
    let from = PathBuf::from(&cfg.database);
    let bytes = fs::metadata(&from).map_err(|e| format!("No se pudo abrir {}: {e}", cfg.database))?.len();
    if bytes > BIG && !sure {
        return Err(format!("GRANDE|{bytes}")); // la interfaz pregunta y repite la orden con `sure`
    }
    fs::create_dir_all(folder(conns)).map_err(|e| format!("No se pudo crear la carpeta de la copia temporal: {e}"))?;
    let to = folder(conns).join(format!("{}.db", uuid::Uuid::new_v4()));
    let temp = Temp(to.clone());
    let database = to.to_string_lossy().into_owned();
    tokio::task::spawn_blocking(move || copy(&from, &to)).await.map_err(|e| e.to_string())??;
    let mut s = Session::new(Config { database, ..cfg }, password);
    s.temp = Some(Arc::new(temp));
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Conn;

    /// Tres colecciones inventadas, escritas con Isar 3: textos, listas, objetos, enlaces, filas borradas y un esquema que cambió.
    const SAMPLE: &[u8] = include_bytes!("fixtures/ejemplo.isar");

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    impl Dir {
        fn new() -> Dir {
            let d = std::env::temp_dir().join(format!("castorsin-isar-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&d).unwrap();
            Dir(d)
        }
        fn file(&self, b: &[u8]) -> Config {
            let f = self.0.join("x.isar");
            fs::write(&f, b).unwrap();
            serde_json::from_value(serde_json::json!({ "id": "i", "name": "Ejemplo", "engine": "sqlite", "host": "", "port": 0, "user": "", "database": f, "isar": true })).unwrap()
        }
        fn conns(&self) -> PathBuf {
            self.0.join("connections.json")
        }
    }

    async fn rows(c: &mut Conn, sql: &str) -> Vec<String> {
        c.texts(sql).await.unwrap().into_iter().map(|r| r.into_iter().map(|v| v.unwrap_or("NULL".into())).collect::<Vec<_>>().join("|")).collect()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn copies_everything_and_never_writes() {
        let d = Dir::new();
        let cfg = d.file(SAMPLE);
        let s = session(cfg.clone(), String::new(), &d.conns(), false).await.unwrap();
        let copy = PathBuf::from(&s.cfg.database);
        let mut c = Conn::open(&s.cfg, "", "").await.unwrap();
        assert_eq!(rows(&mut c, "SELECT activo, altura, creado, edad, hex(foto), nivel, nombre, saldo, direccion, enteros, etiquetas FROM Cliente WHERE id = 1").await,
            [r#"1|0.1|1700000000000000|-5|00FF07|200|Niño 😀|12.5|{"calle":"Ñ","numero":null}|[1,null]|["á",null,""]"#]);
        assert_eq!(rows(&mut c, "SELECT id, nombre, etiquetas, activo FROM Cliente WHERE id = -3").await, ["-3|Antes|NULL|NULL"]); // fila de antes de cambiar el esquema
        assert_eq!(rows(&mut c, "SELECT count(*), min(id), max(id), max(length(nombre)) FROM Cliente").await, ["303|-3|302|9000"]);
        assert_eq!(rows(&mut c, "SELECT Cliente_id, count(*), min(amigos_id), max(amigos_id) FROM Cliente_amigos GROUP BY 1").await, ["1|300|3|302", "2|3|1|3"]);
        assert_eq!(rows(&mut c, "SELECT p.isar_id, p.id, length(c.nombre) FROM Pedido p LEFT JOIN Pedido_cliente x ON x.Pedido_id = p.isar_id LEFT JOIN Cliente c ON c.id = x.cliente_id ORDER BY 1").await, ["1|propio|9000", "2|NULL|NULL"]);
        assert_eq!(rows(&mut c, "SELECT * FROM pedido_").await, ["9|otra colección"]);
        assert_eq!(rows(&mut c, "SELECT name FROM sqlite_schema WHERE type = 'index' AND sql IS NOT NULL ORDER BY 1").await, ["Cliente_nombre", "Pedido_folio"]);
        assert!(rows(&mut c, "PRAGMA foreign_key_check").await.is_empty());
        for sql in ["DELETE FROM Cliente", "WITH x AS (SELECT 1) UPDATE Cliente SET edad = 1", "PRAGMA query_only = 0; DROP TABLE Cliente", "VACUUM"] {
            assert!(c.texts(sql).await.is_err(), "{sql}");
        }
        assert!(c.texts("DELETE FROM Cliente").await.unwrap_err().contains("Isar"));
        assert!(s.writable().unwrap_err().contains("Isar"));
        assert_eq!(rows(&mut c, "SELECT count(*) FROM Cliente").await, ["303"]);
        assert_eq!(fs::read(&cfg.database).unwrap(), SAMPLE);
        // Aunque la conexión guardada diga otra cosa, sigue siendo de solo lectura
        assert!(Session::new(Config { read_only: false, ..cfg }, String::new()).cfg.read_only);

        drop(c);
        assert!(copy.exists());
        drop(s);
        for _ in 0..50 {
            if !copy.exists() { return }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("la copia temporal sigue en el disco");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn explains_what_it_cannot_read() {
        let d = Dir::new();
        let find = |x: &[u8]| SAMPLE.windows(x.len()).enumerate().filter(|w| w.1 == x).map(|w| w.0).collect::<Vec<_>>();
        let mut four = SAMPLE.to_vec();
        for i in find(br#""version":2"#) { four[i + 10] = b'3' }
        for (b, says) in [(&four[..], "Isar 4"), (b"SQLite format 3\0 y lo que siga", "elige SQLite"), (b"hola", "no es una base de datos de Isar 3"), (b"", "no es una base de datos de Isar 3"), (&SAMPLE[..9000], "dañado")] {
            let cfg = d.file(b);
            assert!(check(&cfg.database).unwrap_err().contains(says), "{says}");
            assert!(session(cfg, String::new(), &d.conns(), false).await.err().unwrap().contains(says), "{says}");
        }
        let as_sqlite = Config { isar: false, ..d.file(SAMPLE) };
        assert!(Conn::open(&as_sqlite, "", "").await.err().unwrap().contains("elige Isar"));
        // Tras un cierre inesperado quedan copias: se borran al arrancar
        fs::write(folder(&d.conns()).join("vieja.db"), "x").unwrap();
        for _ in 0..50 {
            if clean(&d.conns()) { break }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(fs::read_dir(folder(&d.conns())).unwrap().count(), 0);
    }

    /// Isar bloquea el archivo mientras guarda.
    #[cfg(windows)]
    #[test]
    fn waits_for_the_app_to_save() {
        let d = Dir::new();
        let f = File::options().read(true).write(true).open(d.file(SAMPLE).database).unwrap();
        f.lock().unwrap();
        let path = d.0.join("x.isar").to_string_lossy().into_owned();
        let other = std::thread::spawn(move || (check(&path), check(&path)));
        std::thread::sleep(Duration::from_millis(3400));
        f.unlock().unwrap();
        let (busy, free) = other.join().unwrap();
        assert_eq!(busy.unwrap_err(), BUSY);
        assert_eq!(free.unwrap(), VERSION);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn damaged_files_end_in_an_answer() {
        let d = Dir::new();
        let mut seed = 7u64;
        let mut next = |n: usize| { seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407); (seed >> 33) as usize % n };
        let (mut good, mut bad) = (0, 0);
        for i in 0..80 {
            let mut b = SAMPLE.to_vec();
            if i % 8 == 0 { b.truncate(next(SAMPLE.len())) } else { for _ in 0..[1, 20, 2000][i % 3] { let at = next(b.len()); b[at] = next(256) as u8 } }
            let (from, to) = (PathBuf::from(d.file(&b).database), d.0.join("x.db"));
            // Un fallo del programa (panic) haría fallar la prueba en el primer unwrap
            match tokio::time::timeout(Duration::from_secs(20), tokio::task::spawn_blocking(move || copy(&from, &to))).await.unwrap().unwrap() { Ok(()) => good += 1, Err(_) => bad += 1 }
        }
        assert!(good > 0 && bad > 0, "{good} {bad}");
    }
}
