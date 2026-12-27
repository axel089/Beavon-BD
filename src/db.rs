//! Conexiones y ejecución de SQL. Todo se lee en formato texto para mostrar cualquier tipo sin perder precisión.
use crate::{
    guard,
    output::Log,
    tunnel::{Ssh, Tunnel},
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sqlx::{
    mysql::{MySqlConnectOptions, MySqlRow, MySqlSslMode},
    postgres::{PgConnectOptions, PgRow, PgSslMode, PgValueFormat},
    sqlite::{SqliteConnectOptions, SqliteRow},
    AssertSqlSafe, Column, ConnectOptions, Connection, Either, Executor, MySqlConnection, PgConnection, Row, SqlSafeStr, SqliteConnection, Statement, TypeInfo,
    ValueRef,
};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, Notify};

pub type Res<T> = Result<T, String>;

pub fn err(e: sqlx::Error) -> String {
    match e {
        sqlx::Error::Database(d) => {
            let code = d.code().map(|c| format!(" [{c}]")).unwrap_or_default();
            // El detalle de PostgreSQL dice qué clave o qué objeto causó el error
            let detail = d.try_downcast_ref::<sqlx::postgres::PgDatabaseError>().and_then(|p| p.detail()).map(|t| format!(" {t}")).unwrap_or_default();
            format!("{}{detail}{code}", d.message())
        }
        sqlx::Error::Io(e) => {
            use std::io::ErrorKind::*;
            match e.kind() {
                UnexpectedEof | ConnectionReset | ConnectionAborted | BrokenPipe => format!("{LOST}: se cortó la conexión."),
                ConnectionRefused => format!("{LOST}: nadie contesta en esa dirección y puerto."),
                TimedOut => format!("{LOST}: no respondió a tiempo."),
                _ => format!("{LOST}: {e}"),
            }
        }
        // Antes de identificarse, PostgreSQL escribe el error en la codificación de Windows
        sqlx::Error::Protocol(m) if m.contains("non-UTF-8 string") => "PostgreSQL rechazó la conexión. Revisa el usuario, la contraseña y la base de datos inicial.".into(),
        e => e.to_string(),
    }
}

const LOST: &str = "Sin comunicación con el servidor";
const MUTE: &str = "El servidor no respondió";
/// Tiempo máximo de una consulta del catálogo.
const CATALOG_LIMIT: Duration = Duration::from_secs(60);

/// Texto que se guarda como mucho de cada resultado del editor SQL.
const MAX_SHOWN: usize = 50 << 20;

/// El error se debe a que se cortó la conexión.
pub fn lost(m: &str) -> bool {
    m.starts_with(LOST)
}

/// Espera la respuesta, salvo que se agote el tiempo o se pida soltar una conexión que no contesta.
async fn answer<T>(abort: &Notify, limit: Duration, f: impl std::future::Future<Output = Res<T>>) -> Res<T> {
    tokio::select! {
        r = f => r,
        _ = abort.notified() => Err(format!("{MUTE} y se cerró la conexión.")),
        _ = tokio::time::sleep(limit) => Err(format!("{MUTE} en {} segundos.", limit.as_secs())),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    #[default]
    Mysql,
    Postgres,
    Sqlite,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Ssl {
    Off,
    #[default]
    Prefer,
    /// Cifrado siempre, sin comprobar quién es el servidor.
    Require,
    /// Cifrado siempre, y el certificado debe ser válido y estar a nombre del servidor.
    Verify,
}

/// Marca que el usuario pone a la conexión. `Prod` pide confirmación antes de las sentencias peligrosas.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Env {
    #[default]
    None,
    Dev,
    Test,
    Prod,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub engine: Engine,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub user: String,
    /// Base inicial (MySQL/PostgreSQL) o ruta del archivo (SQLite).
    #[serde(default)]
    pub database: String,
    #[serde(default)]
    pub ssl: Ssl,
    /// Archivos PEM: autoridad propia, y certificado y clave del cliente. Vacíos si no se usan.
    #[serde(default)]
    pub ssl_ca: String,
    #[serde(default)]
    pub ssl_cert: String,
    #[serde(default)]
    pub ssl_key: String,
    /// Nombre que debe figurar en el certificado, si no es el del servidor.
    #[serde(default)]
    pub ssl_name: String,
    #[serde(default)]
    pub ssh: Option<Ssh>,
    #[serde(default)]
    pub env: Env,
    #[serde(default)]
    pub read_only: bool,
    /// El archivo es de Isar. Siempre de solo lectura: lo que se consulta es una copia en SQLite (`isar.rs`).
    #[serde(default)]
    pub isar: bool,
    #[serde(default)]
    pub save_password: bool,
}

/// Valor de una celda. `n` y `b` conservan el tipo dinámico de SQLite y los binarios.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Cell {
    Null,
    Text(String),
    Num { n: String },
    Blob { b: String, len: usize },
}

impl Cell {
    fn size(&self) -> usize {
        match self {
            Cell::Null => 0,
            Cell::Text(s) | Cell::Num { n: s } | Cell::Blob { b: s, .. } => s.len(),
        }
    }

    pub fn text(&self) -> Option<String> {
        match self {
            Cell::Null => None,
            Cell::Text(s) | Cell::Num { n: s } => Some(s.clone()),
            Cell::Blob { b, .. } => Some(String::from_utf8_lossy(&unhex(b).unwrap_or_default()).into_owned()),
        }
    }
}

pub fn hex(b: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    b.iter().flat_map(|x| [H[(x >> 4) as usize] as char, H[(x & 15) as usize] as char]).collect()
}

pub fn unhex(s: &str) -> Res<Vec<u8>> {
    let ok = s.len() % 2 == 0 && s.bytes().all(|c| c.is_ascii_hexdigit());
    if !ok {
        return Err("Valor hexadecimal no válido.".into());
    }
    Ok((0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect())
}

/// Bytes de un binario que se envían a la rejilla; por encima solo se muestra un extracto.
const BLOB_PREVIEW: usize = 4096;

fn blob(b: &[u8], full: bool) -> Cell {
    let cut = if full { b.len() } else { b.len().min(BLOB_PREVIEW) };
    Cell::Blob { b: hex(&b[..cut]), len: b.len() }
}

#[derive(Clone, Debug, Serialize)]
pub struct Col {
    pub name: String,
    pub ty: String,
    pub num: bool,
    /// Tabla y campo del que sale; en PostgreSQL, sus números en el catálogo.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<(String, String)>,
}

/// De dónde sale una columna, si el servidor lo dice.
trait Origin {
    fn from(&self) -> Option<(String, String)>;
}
macro_rules! named_origin {
    ($($t:ty),*) => { $(impl Origin for $t {
        fn from(&self) -> Option<(String, String)> {
            self.origin().table_column().map(|t| (t.table.to_string(), t.name.to_string()))
        }
    })* };
}
named_origin!(sqlx::mysql::MySqlColumn, sqlx::sqlite::SqliteColumn);
impl Origin for sqlx::postgres::PgColumn {
    fn from(&self) -> Option<(String, String)> {
        self.relation_id().zip(self.relation_attribute_no()).filter(|x| x.0 .0 > 0).map(|(t, n)| (t.0.to_string(), n.to_string()))
    }
}

pub fn col(name: &str, ty: &str) -> Col {
    let t = ty.to_ascii_uppercase();
    let num = !t.ends_with("[]")
        && ["INT", "SERIAL", "FLOAT", "DOUBLE", "DECIMAL", "NUMERIC", "REAL", "MONEY", "BIT"].iter().any(|k| t.contains(k))
        && !t.contains("INTERVAL")
        && !t.contains("POINT");
    Col { name: name.into(), ty: ty.into(), num, from: None }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ResultSet {
    pub sql: String,
    pub columns: Vec<Col>,
    pub rows: Vec<Vec<Cell>>,
    pub affected: u64,
    pub total: u64,
    pub truncated: bool,
    pub ms: u64,
    pub is_query: bool,
    pub error: Option<String>,
    /// Valores de los que solo va el principio: (fila, columna, caracteres que tiene).
    pub cut: Vec<(usize, usize, usize)>,
}

pub enum Ev {
    Cols(Vec<Col>),
    Row(Vec<Cell>),
    Done(u64),
}

/// Conexión abierta. Todo lo que ejecuta queda en el registro de salida.
pub struct Conn {
    raw: Raw,
    pub log: Log,
    ro: bool,
    isar: bool,
    /// Mantiene abierto el túnel mientras viva la conexión.
    _tunnel: Option<Arc<Tunnel>>,
    /// Se cortó o se soltó a medias: no se puede volver a usar.
    dead: bool,
    /// Hay una transacción abierta con BEGIN.
    tx: bool,
    maria: Option<bool>,
    /// Versión del servidor como número; 0 si aún no se sabe.
    ver: u32,
    /// Lo que se perdió al adaptar la estructura a un servidor viejo.
    pub adapted: Vec<String>,
    /// Servidor sin transacciones de solo lectura (MySQL 5.5): solo protege la aplicación.
    unlocked: bool,
    abort: Arc<Notify>,
    /// Órdenes enviadas; sirve para saber si sigue avanzando.
    beat: Arc<AtomicU64>,
}

enum Raw {
    My(MySqlConnection),
    Pg(PgConnection),
    Lite(SqliteConnection),
}

fn my_row(r: &MySqlRow, full: bool) -> Res<Vec<Cell>> {
    r.columns()
        .iter()
        .enumerate()
        .map(|(i, c)| {
            if r.try_get_raw(i).map_err(err)?.is_null() {
                return Ok(Cell::Null);
            }
            let v: Vec<u8> = r.try_get_unchecked(i).map_err(err)?;
            let ty = c.type_info().name();
            Ok(if ty == "BIT" {
                Cell::Text(v.iter().fold(0u64, |a, x| a << 8 | *x as u64).to_string())
            // El nombre solo mira la marca BINARY, que también llevan los textos *_bin y el JSON, uuid o inet6 de MariaDB
            } else if ty == "GEOMETRY" || ((ty.contains("BLOB") || ty.contains("BINARY")) && !<str as sqlx::Type<sqlx::MySql>>::compatible(c.type_info())) {
                blob(&v, full)
            } else {
                Cell::Text(String::from_utf8(v).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
            })
        })
        .collect()
}

fn pg_row(r: &PgRow, full: bool) -> Res<Vec<Cell>> {
    r.columns()
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let v = r.try_get_raw(i).map_err(err)?;
            if v.is_null() {
                return Ok(Cell::Null);
            }
            if v.format() != PgValueFormat::Text {
                return Err("PostgreSQL devolvió un valor en formato binario.".into());
            }
            let s = v.as_str().map_err(|e| e.to_string())?;
            Ok(match c.type_info().name() {
                "BYTEA" if s.starts_with("\\x") => blob(&unhex(&s[2..])?, full),
                "BOOL" => Cell::Text(if s == "t" { "true" } else { "false" }.into()),
                // Antes de PostgreSQL 12 un 0.1 llega como 0.10000000000000001
                "FLOAT8" => Cell::Text(short::<f64>(s, 17)),
                "FLOAT4" => Cell::Text(short::<f32>(s, 8)),
                _ => Cell::Text(s.into()),
            })
        })
        .collect()
}

/// El decimal más corto que da el mismo número, si trae al menos `max` cifras.
fn short<T: std::str::FromStr + std::fmt::Display + std::fmt::LowerExp>(s: &str, max: usize) -> String {
    let (m, exp) = s.split_once('e').map_or((s, None), |(m, e)| (m, Some(e)));
    if m.bytes().filter(u8::is_ascii_digit).collect::<Vec<_>>().iter().skip_while(|c| **c == b'0').count() < max {
        return s.into();
    }
    match (s.parse::<T>(), exp) {
        (Ok(x), None) => x.to_string(),
        (Ok(x), Some(e)) => {
            let t = format!("{x:e}");
            match t.split_once('e') {
                Some((m, n)) if n.parse::<i32>().ok() == e.parse().ok() => format!("{m}e{e}"),
                _ => s.into(),
            }
        }
        _ => s.into(),
    }
}

fn lite_row(r: &SqliteRow, full: bool) -> Res<Vec<Cell>> {
    (0..r.columns().len())
        .map(|i| {
            let v = r.try_get_raw(i).map_err(err)?;
            if v.is_null() {
                return Ok(Cell::Null);
            }
            let ty = v.type_info().name().to_string();
            Ok(match ty.as_str() {
                "INTEGER" => Cell::Num { n: r.try_get_unchecked::<i64, _>(i).map_err(err)?.to_string() },
                "REAL" => Cell::Num { n: format!("{:?}", r.try_get_unchecked::<f64, _>(i).map_err(err)?) },
                "BLOB" => blob(&r.try_get_unchecked::<Vec<u8>, _>(i).map_err(err)?, full),
                _ => Cell::Text(String::from_utf8_lossy(&r.try_get_unchecked::<Vec<u8>, _>(i).map_err(err)?).into_owned()),
            })
        })
        .collect()
}

macro_rules! stream_rows {
    ($c:expr, $sql:expr, $f:expr, $row:ident, $full:expr) => {{
        let mut s = sqlx::raw_sql(AssertSqlSafe($sql.to_string())).fetch_many($c);
        let mut first = true;
        while let Some(x) = s.next().await {
            match x.map_err(err)? {
                Either::Left(d) => {
                    first = true;
                    $f(Ev::Done(d.rows_affected()))?
                }
                Either::Right(r) => {
                    if first {
                        $f(Ev::Cols(r.columns().iter().map(|c| Col { from: Origin::from(c), ..col(c.name(), c.type_info().name()) }).collect()))?;
                        first = false;
                    }
                    $f(Ev::Row($row(&r, $full)?))?
                }
            }
        }
        Ok(())
    }};
}

impl Raw {
    async fn stream<F: FnMut(Ev) -> Res<()>>(&mut self, sql: &str, full: bool, mut f: F) -> Res<()> {
        match self {
            Raw::My(c) => stream_rows!(&mut *c, sql, f, my_row, full),
            Raw::Pg(c) => stream_rows!(&mut *c, sql, f, pg_row, full),
            Raw::Lite(c) => stream_rows!(&mut *c, sql, f, lite_row, full),
        }
    }

    async fn feed(&mut self, sql: &str, n: &mut u64, tx: tokio::sync::mpsc::Sender<Vec<Vec<Cell>>>) -> Res<()> {
        macro_rules! go {
            ($c:expr, $row:ident) => {{
                let mut s = sqlx::raw_sql(AssertSqlSafe(sql.to_string())).fetch_many($c);
                let (mut buf, mut size) = (vec![], 0);
                while let Some(x) = s.next().await {
                    if let Either::Right(r) = x.map_err(err)? {
                        *n += 1;
                        let r = $row(&r, true)?;
                        size += r.iter().map(Cell::size).sum::<usize>();
                        buf.push(r);
                        // Con binarios grandes, 500 filas no cabrían en memoria
                        if buf.len() == 500 || size > 4_000_000 {
                            size = 0;
                            if tx.send(std::mem::take(&mut buf)).await.is_err() {
                                return Ok(()); // el receptor falló y ya informa del motivo
                            }
                        }
                    }
                }
                let _ = tx.send(buf).await;
                Ok(())
            }};
        }
        match self {
            Raw::My(c) => go!(&mut *c, my_row),
            Raw::Pg(c) => go!(&mut *c, pg_row),
            Raw::Lite(c) => go!(&mut *c, lite_row),
        }
    }

    /// Pone la sesión en solo lectura en el propio servidor. SQLite ya se abre así.
    async fn lock(&mut self) -> Res<()> {
        let sql = match self {
            Raw::My(_) => "SET SESSION TRANSACTION READ ONLY",
            Raw::Pg(_) => "SET default_transaction_read_only = on",
            Raw::Lite(_) => return Ok(()),
        };
        self.stream(sql, false, |_| Ok(())).await
    }

    /// El servidor solo prepara una sentencia: si hay varias, por mucho que se disimulen, falla aquí sin ejecutar nada.
    async fn single(&mut self, sql: &str) -> Res<()> {
        let q = AssertSqlSafe(sql.to_string()).into_sql_str();
        let r = match self {
            Raw::My(c) => c.prepare(q).await.map(|_| ()),
            Raw::Pg(c) => c.prepare(q).await.map(|_| ()),
            Raw::Lite(_) => return Ok(()),
        };
        match r {
            // 1295: MySQL la entendió, pero no admite prepararla (algunos SHOW)
            Err(sqlx::Error::Database(d)) if d.try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>().is_some_and(|m| m.number() == 1295) => Ok(()),
            r => r.map_err(err),
        }
    }

    /// Columnas de una consulta que no devolvió filas.
    async fn describe(&mut self, sql: &str) -> Option<Vec<Col>> {
        macro_rules! cols {
            ($c:expr) => {
                $c.prepare(AssertSqlSafe(sql.to_string()).into_sql_str()).await.ok()?.columns().iter().map(|c| col(c.name(), c.type_info().name())).collect()
            };
        }
        Some(match self {
            Raw::My(c) => cols!(c),
            Raw::Pg(c) => cols!(c),
            Raw::Lite(c) => cols!(c),
        })
    }

    async fn exec_bind(&mut self, sql: &str, params: &[Cell]) -> Res<u64> {
        let q = AssertSqlSafe(sql.to_string());
        match self {
            Raw::My(c) => {
                let mut q = sqlx::query(q);
                for p in params {
                    q = q.bind(bind_text(p));
                }
                Ok(q.execute(c).await.map_err(err)?.rows_affected())
            }
            Raw::Pg(c) => {
                let mut q = sqlx::query(q);
                for p in params {
                    q = q.bind(match p {
                        Cell::Blob { b, .. } => Some(format!("\\x{b}")),
                        p => bind_text(p),
                    });
                }
                Ok(q.execute(c).await.map_err(err)?.rows_affected())
            }
            Raw::Lite(c) => {
                let mut q = sqlx::query(q);
                for p in params {
                    q = match p {
                        Cell::Null => q.bind(None::<String>),
                        Cell::Text(s) => q.bind(s.clone()),
                        Cell::Num { n } => match (n.parse::<i64>(), n.parse::<f64>()) {
                            (Ok(i), _) => q.bind(i),
                            (_, Ok(f)) => q.bind(f),
                            _ => q.bind(n.clone()),
                        },
                        Cell::Blob { b, .. } => q.bind(unhex(b)?),
                    };
                }
                Ok(q.execute(c).await.map_err(err)?.rows_affected())
            }
        }
    }
}

impl Conn {
    /// Abre una conexión suelta, con su propio túnel si lo necesita.
    pub async fn open(cfg: &Config, password: &str, db: &str) -> Res<Conn> {
        let t = tunnel(cfg).await?;
        Conn::open_via(cfg, password, db, t).await
    }

    async fn open_via(cfg: &Config, password: &str, db: &str, tunnel: Option<Arc<Tunnel>>) -> Res<Conn> {
        if cfg.engine == Engine::Sqlite {
            use std::io::Read;
            let mut b = [0; 33];
            if std::fs::File::open(&cfg.database).and_then(|mut f| f.read_exact(&mut b)).is_ok() && b.ends_with(b"contains an SQLite 2") {
                return Err("Este archivo es de SQLite 2, un formato retirado en 2005 que SQLite 3 no lee. Conviértelo antes con: sqlite viejo.db .dump | sqlite3 nuevo.db".into());
            }
            if crate::isar::is_isar(&b) {
                return Err("Este archivo es de Isar, no de SQLite. Edita la conexión y elige Isar en «Motor».".into());
            }
        }
        let db = if db.is_empty() { cfg.database.as_str() } else { db };
        let log = Log::new(cfg.id.clone(), if cfg.engine == Engine::Sqlite { "main" } else { db }.into());
        let tls = if cfg.engine == Engine::Sqlite || cfg.ssl == Ssl::Off { TlsFiles::default() } else { TlsFiles::read(cfg)? };
        let fut = async {
            let mut i = 0;
            loop {
                match connect(cfg, password, db, tunnel.as_ref().map(|t| t.port), &tls, i).await {
                    // El archivo puede traer varias autoridades y solo se prueba una cada vez
                    Err(sqlx::Error::Tls(_)) if i + 1 < tls.ca.len() => i += 1,
                    // «Si se puede»: un servidor que solo conoce cifrados retirados se usa sin cifrar, como con los clientes oficiales
                    Err(sqlx::Error::Tls(_) | sqlx::Error::Io(_)) if cfg.ssl == Ssl::Prefer => {
                        return connect(&Config { ssl: Ssl::Off, ..cfg.clone() }, password, db, tunnel.as_ref().map(|t| t.port), &TlsFiles::default(), 0).await;
                    }
                    r => return r,
                }
            }
        };
        let raw = match tokio::time::timeout(Duration::from_secs(12), fut).await {
            Ok(Ok(raw)) => raw,
            r => {
                if let Some(m) = tunnel.as_ref().and_then(|t| t.failure()) {
                    return Err(m);
                }
                return Err(match r {
                    Ok(Err(e)) if cfg.engine == Engine::Sqlite => format!("No se pudo abrir {}: {}", cfg.database, err(e)),
                    Ok(Err(sqlx::Error::Tls(e))) => tls_error(cfg, &e.to_string()),
                    Ok(Err(e)) => err(e),
                    _ => format!("{}:{} no respondió en 12 segundos.", cfg.host, cfg.port),
                });
            }
        };
        let mut c = Conn { raw, log, ro: cfg.read_only, isar: cfg.isar, _tunnel: tunnel, dead: false, tx: false, maria: None, ver: 0, adapted: vec![], unlocked: false, abort: Default::default(), beat: Default::default() };
        if let Raw::Pg(p) = &c.raw {
            c.ver = p.server_version_num().unwrap_or(0);
        }
        if c.ro {
            match answer(&c.abort, CATALOG_LIMIT, c.raw.lock()).await {
                Ok(()) => {}
                Err(_) if c.engine() == Engine::Mysql && { c.maria().await?; c.ver < 50605 } => c.unlocked = true,
                Err(m) => return Err(format!("El servidor no aceptó el modo de solo lectura: {m}")),
            }
        }
        Ok(c)
    }

    fn guard(&self, sql: &str, own: bool) -> Res<()> {
        guard::read_only(self.engine(), sql, own).map_err(|m| if self.isar { ISAR_RO.into() } else { m })
    }

    /// En solo lectura, deja pasar únicamente una sentencia y que solo lea.
    async fn allow(&mut self, sql: &str) -> Res<()> {
        if !self.ro {
            return Ok(());
        }
        let e = self.engine();
        self.guard(sql, false)?;
        if self.unlocked {
            if let Some(f) = crate::explain::writer(self, sql).await? {
                return Err(format!("Esta conexión es de solo lectura y {f}() podría modificar datos."));
            }
        }
        let closing = ["COMMIT", "END", "ROLLBACK", "ABORT"].contains(&crate::split::keyword(sql).as_str());
        let work = async {
            if !closing && !self.unlocked {
                self.raw.lock().await?; // una función pudo cambiar el ajuste de la sesión
            }
            if guard::is_tx(e, sql) { Ok(()) } else { self.raw.single(sql).await }
        };
        let r = answer(&self.abort, CATALOG_LIMIT, work).await;
        self.check(r)
    }

    /// Comprueba el SQL propio de la aplicación, sin viajes al servidor.
    fn own(&self, sql: &str) -> Res<()> {
        // En un archivo importado, el SQL no es de la aplicación
        if self.ro { self.guard(sql, !self.log.batch) } else { Ok(()) }
    }

    pub fn engine(&self) -> Engine {
        match &self.raw {
            Raw::My(_) => Engine::Mysql,
            Raw::Pg(_) => Engine::Postgres,
            Raw::Lite(_) => Engine::Sqlite,
        }
    }

    /// MariaDB habla el protocolo de MySQL, pero su catálogo y su DDL difieren.
    pub async fn maria(&mut self) -> Res<bool> {
        if self.maria.is_none() {
            let v = if self.engine() == Engine::Mysql { self.texts("SELECT VERSION()").await?[0][0].clone().unwrap_or_default() } else { String::new() };
            self.versioned(&v);
        }
        Ok(self.maria == Some(true))
    }

    fn versioned(&mut self, v: &str) {
        self.maria = Some(v.contains("MariaDB"));
        if !v.is_empty() {
            self.ver = crate::compat::number(v);
        }
    }

    /// Versión como número; 0 si aún no se sabe.
    pub fn number(&self) -> u32 {
        self.ver
    }

    /// Sentencia de estructura tal como la entiende este servidor.
    pub fn ddl(&self, sql: &str) -> Res<String> {
        Ok(match self.engine() {
            Engine::Mysql => crate::compat::mysql(self.ver, sql).0.into_owned(),
            e => crate::compat::ddl(e, self.ver, sql)?.into_owned(),
        })
    }

    /// Se llama antes de cada orden.
    fn begin(&mut self, sql: &str) -> Res<()> {
        if self.dead {
            return Err(format!("{LOST}: la conexión ya se cerró."));
        }
        self.beat.fetch_add(1, Ordering::Relaxed);
        match crate::split::keyword(sql).as_str() {
            "BEGIN" | "START" => self.tx = true,
            "COMMIT" | "ROLLBACK" | "END" | "ABORT" => self.tx = false,
            _ => {}
        }
        Ok(())
    }

    fn check<T>(&mut self, r: Res<T>) -> Res<T> {
        let gone = r.as_ref().is_err_and(|m| m.starts_with(LOST) || m.starts_with(MUTE));
        let first = gone && !self.dead;
        self.dead |= gone;
        r.map_err(|m| if first && self.tx { format!("{m} Los cambios sin confirmar con COMMIT se deshicieron.") } else { m })
    }

    async fn alive(&mut self) -> bool {
        let ping = async {
            match &mut self.raw {
                Raw::My(c) => c.ping().await.is_ok(),
                Raw::Pg(c) => c.ping().await.is_ok(),
                Raw::Lite(_) => true,
            }
        };
        tokio::time::timeout(Duration::from_secs(4), ping).await.unwrap_or(false)
    }

    /// Recorre el resultado. `full` entrega los binarios completos.
    pub async fn stream<F: FnMut(Ev) -> Res<()>>(&mut self, sql: &str, full: bool, f: F) -> Res<()> {
        self.allow(sql).await?;
        self.logged(sql, full, false, Duration::MAX, f).await
    }

    async fn logged<F: FnMut(Ev) -> Res<()>>(&mut self, sql: &str, full: bool, internal: bool, limit: Duration, mut f: F) -> Res<()> {
        self.begin(sql)?;
        let run = self.log.start(sql, &[], internal);
        let (mut rows, mut changed) = (0, 0);
        let seen = self.log.rows.clone();
        let work = self.raw.stream(sql, full, |e| {
            match &e {
                Ev::Row(_) => {
                    rows += 1;
                    seen.fetch_add(1, Ordering::Relaxed);
                }
                Ev::Done(n) => changed += n,
                _ => {}
            }
            f(e)
        });
        let r = answer(&self.abort, limit, work).await;
        let r = self.check(r);
        self.log.end(run, if rows > 0 { rows } else { changed }, r.as_ref().err());
        r
    }

    /// Envía las filas en bloques, para escribirlas a la vez en otra conexión sin cargarlas todas en memoria.
    pub async fn feed(&mut self, sql: &str, tx: tokio::sync::mpsc::Sender<Vec<Vec<Cell>>>) -> Res<()> {
        self.allow(sql).await?;
        let run = self.log.start(sql, &[], false);
        let mut n = 0;
        self.begin(sql)?;
        let r = answer(&self.abort, Duration::MAX, self.raw.feed(sql, &mut n, tx)).await;
        let r = self.check(r);
        self.log.end(run, n, r.as_ref().err());
        r
    }

    /// Ejecuta una sentencia guardando como mucho `cap` filas.
    pub async fn run(&mut self, sql: &str, cap: usize) -> Res<ResultSet> {
        let t = Instant::now();
        let mut r = ResultSet { sql: sql.into(), ..Default::default() };
        let mut size = 0;
        self.stream(sql, false, |e| {
            match e {
                Ev::Cols(c) if r.columns.is_empty() => r.columns = c,
                Ev::Row(x) => {
                    r.total += 1;
                    // Un tope de filas no basta si cada una pesa megas
                    if r.rows.len() < cap && (cap == usize::MAX || size < MAX_SHOWN) {
                        size += x.iter().map(Cell::size).sum::<usize>();
                        r.rows.push(x)
                    }
                }
                Ev::Done(n) => r.affected += n,
                _ => {}
            }
            Ok(())
        })
        .await?;
        r.truncated = r.total > r.rows.len() as u64;
        let kw = crate::split::keyword(sql);
        r.is_query = !r.columns.is_empty() || ["SELECT", "WITH", "SHOW", "EXPLAIN", "VALUES", "TABLE", "PRAGMA", "DESCRIBE", "DESC"].contains(&kw.as_str());
        if r.is_query && r.columns.is_empty() {
            r.columns = self.raw.describe(sql).await.unwrap_or_default();
            // WITH ... INSERT y PRAGMA x=y no devuelven columnas
            r.is_query = !r.columns.is_empty();
        }
        r.ms = t.elapsed().as_millis() as u64;
        Ok(r)
    }

    /// Filas como texto, para consultas internas de catálogo.
    pub async fn texts(&mut self, sql: &str) -> Res<Vec<Vec<Option<String>>>> {
        let sql = &*crate::compat::query(self.engine(), self.ver, sql);
        self.own(sql)?;
        let mut out = vec![];
        self.logged(sql, true, true, Duration::MAX, |e| {
            if let Ev::Row(r) = e {
                out.push(r.iter().map(Cell::text).collect())
            }
            Ok(())
        })
        .await?;
        Ok(out)
    }

    /// Como `catalog`, para listas largas: las reparte en unos pocos viajes.
    pub async fn many(&mut self, sqls: &[String]) -> Res<Vec<Vec<Vec<Option<String>>>>> {
        let mut out = vec![];
        for l in sqls.chunks(50) {
            out.extend(self.catalog(l).await?);
        }
        Ok(out)
    }

    /// Varias consultas del catálogo en un solo viaje al servidor, con tiempo máximo. Devuelve las filas de cada una.
    pub async fn catalog(&mut self, sqls: &[String]) -> Res<Vec<Vec<Vec<Option<String>>>>> {
        let sqls: Vec<_> = sqls.iter().map(|s| crate::compat::query(self.engine(), self.ver, s)).collect();
        for s in &sqls {
            self.own(s)?;
        }
        let mut out = vec![vec![]];
        self.logged(&sqls.join(";\n"), true, true, CATALOG_LIMIT, |e| {
            match e {
                Ev::Row(r) => out.last_mut().unwrap().push(r.iter().map(Cell::text).collect()),
                Ev::Done(_) => out.push(vec![]),
                _ => {}
            }
            Ok(())
        })
        .await?;
        out.truncate(sqls.len());
        Ok(out)
    }

    /// Es para el SQL de la aplicación: el que escribe el usuario va por `run`, `stream` o `feed`.
    pub async fn exec(&mut self, sql: &str) -> Res<()> {
        let sql = &*match self.engine() {
            _ if self.log.batch => sql.into(),
            Engine::Mysql => {
                let (s, notes) = crate::compat::mysql(self.ver, sql);
                for n in notes {
                    if !self.adapted.iter().any(|x| x == n) {
                        self.adapted.push(n.into());
                    }
                }
                s
            }
            e => crate::compat::ddl(e, self.ver, sql)?,
        };
        self.own(sql)?;
        // Los ajustes de sesión que hace la propia aplicación no interesan; los de un archivo importado, sí
        let setup = !self.log.batch && ["SET", "USE", "PRAGMA", "SAVEPOINT", "ROLLBACK"].contains(&crate::split::keyword(sql).as_str());
        self.logged(sql, false, setup, Duration::MAX, |_| Ok(())).await
    }

    pub fn in_tx(&self) -> bool {
        self.tx
    }

    /// Varias sentencias de un archivo en un solo viaje. Devuelve cuántas se completaron.
    pub async fn batch(&mut self, sqls: &[String]) -> (usize, Res<()>) {
        for (i, s) in sqls.iter().enumerate() {
            if let Err(m) = self.own(s) {
                return (0, if i == 0 { Err(m) } else { Err(format!("{m} No se ejecutó nada de este grupo.")) });
            }
        }
        let mut n = 0;
        let all;
        // El salto protege de un comentario al final de una sentencia
        let sql = if sqls.len() == 1 { &sqls[0] } else { all = sqls.join("\n;\n"); &all };
        let r = self
            .logged(sql, false, false, Duration::MAX, |e| {
                n += matches!(e, Ev::Done(_)) as usize;
                Ok(())
            })
            .await;
        if r.is_ok() { (sqls.len(), r) } else { (n.min(sqls.len()), r) }
    }

    /// COPY … FROM stdin. `next` entrega los datos por trozos y `None` al acabar.
    pub async fn copy(&mut self, sql: &str, next: &mut impl FnMut() -> Res<Option<Vec<u8>>>) -> Res<u64> {
        self.own(sql)?;
        self.begin(sql)?;
        let Raw::Pg(pg) = &mut self.raw else { return Err("COPY … FROM stdin solo existe en PostgreSQL.".into()) };
        let run = self.log.start(sql, &[], false);
        // El contexto dice en qué línea de los datos está el fallo
        let bad = |e: sqlx::Error| {
            let at = e.as_database_error().and_then(|d| d.try_downcast_ref::<sqlx::postgres::PgDatabaseError>()).and_then(|p| p.r#where()).map(|w| format!(" ({w})")).unwrap_or_default();
            err(e) + &at
        };
        let work = async {
            let mut to = pg.copy_in_raw(sql).await.map_err(bad)?;
            loop {
                match next() {
                    Ok(Some(b)) => {
                        if let Err(e) = to.send(b).await {
                            return Err(bad(e));
                        }
                    }
                    Ok(None) => return to.finish().await.map_err(bad),
                    Err(m) => {
                        let _ = to.abort("lectura").await;
                        return Err(m);
                    }
                }
            }
        };
        let r = answer(&self.abort, Duration::MAX, work).await;
        let r = self.check(r);
        self.log.end(run, *r.as_ref().unwrap_or(&0), r.as_ref().err());
        r
    }

    /// Sentencia preparada con parámetros; devuelve las filas afectadas.
    pub async fn exec_bind(&mut self, sql: &str, params: &[Cell]) -> Res<u64> {
        self.own(sql)?;
        let run = self.log.start(sql, params, false);
        self.begin(sql)?;
        let r = answer(&self.abort, Duration::MAX, self.raw.exec_bind(sql, params)).await;
        let r = self.check(r);
        self.log.rows.fetch_add(*r.as_ref().unwrap_or(&0), Ordering::Relaxed);
        self.log.end(run, *r.as_ref().unwrap_or(&0), r.as_ref().err());
        r
    }

}

/// Túnel de la conexión, si lo tiene.
async fn tunnel(cfg: &Config) -> Res<Option<Arc<Tunnel>>> {
    match &cfg.ssh {
        Some(s) if cfg.engine != Engine::Sqlite => Ok(Some(Arc::new(Tunnel::open(s, &cfg.host, cfg.port).await?))),
        _ => Ok(None),
    }
}

#[derive(Default)]
struct TlsFiles {
    ca: Vec<Vec<u8>>,
    client: Option<(Vec<u8>, Vec<u8>)>,
}

impl TlsFiles {
    fn read(cfg: &Config) -> Res<TlsFiles> {
        let read = |p: &str| std::fs::read(p).map_err(|e| format!("No se pudo leer {p}: {e}"));
        let mut ca = vec![];
        if !cfg.ssl_ca.is_empty() && cfg.ssl == Ssl::Verify {
            const END: &str = "-----END CERTIFICATE-----";
            let text = String::from_utf8_lossy(&read(&cfg.ssl_ca)?).into_owned();
            ca = text.split_inclusive(END).filter(|p| p.ends_with(END)).filter_map(|p| Some(p[p.find("-----BEGIN CERTIFICATE-----")?..].as_bytes().to_vec())).collect();
            match ca.len() {
                0 => return Err(format!("{} no contiene ningún certificado en formato PEM.", cfg.ssl_ca)),
                1..=8 => {}
                n => return Err(format!("{} contiene {n} autoridades. Usa el archivo que trae solo las de tu servidor (como mucho 8).", cfg.ssl_ca)),
            }
        }
        let client = match (cfg.ssl_cert.as_str(), cfg.ssl_key.as_str()) {
            ("", "") => None,
            ("", _) | (_, "") => return Err("El certificado de cliente necesita los dos archivos: el certificado y su clave.".into()),
            (c, k) => {
                let mut key = read(k)?;
                let text = String::from_utf8_lossy(&key).into_owned();
                // Windows solo admite PKCS#8 y MySQL suele generar las claves en el formato antiguo
                if !text.contains("-----BEGIN PRIVATE KEY-----") {
                    let bad = |e: russh::keys::Error| match e {
                        russh::keys::Error::KeyIsEncrypted => format!("La clave {k} tiene contraseña. Usa una copia sin ella."),
                        e => format!("No se pudo leer la clave {k}: {e}"),
                    };
                    let parsed = russh::keys::decode_secret_key(&text, None).map_err(bad)?;
                    key.clear();
                    russh::keys::encode_pkcs8_pem(&parsed, &mut key).map_err(bad)?;
                }
                Some((read(c)?, key))
            }
        };
        Ok(TlsFiles { ca, client })
    }
}

/// Un intento de conexión. `local` es el puerto del túnel; `ca`, la autoridad del archivo que se prueba.
async fn connect(cfg: &Config, password: &str, db: &str, local: Option<u16>, tls: &TlsFiles, ca: usize) -> Result<Raw, sqlx::Error> {
    let name = if cfg.ssl_name.is_empty() { &cfg.host } else { &cfg.ssl_name };
    let port = local.unwrap_or(cfg.port);
    Ok(match cfg.engine {
        Engine::Mysql => {
            // sqlx cambia la zona horaria y el modo SQL por defecto: aquí se respetan los del servidor
            let mut o = MySqlConnectOptions::new()
                .host(if local.is_some() { "127.0.0.1" } else { &cfg.host })
                .port(port)
                .username(&cfg.user)
                .password(password)
                .timezone(None)
                .pipes_as_concat(false)
                .no_engine_substitution(false)
                .tls_sni_servername(name)
                .ssl_mode(match cfg.ssl {
                    Ssl::Off => MySqlSslMode::Disabled,
                    Ssl::Prefer => MySqlSslMode::Preferred,
                    Ssl::Require => MySqlSslMode::Required,
                    Ssl::Verify => MySqlSslMode::VerifyIdentity,
                });
            if let Some(c) = tls.ca.get(ca) {
                o = o.ssl_ca_from_pem(c.clone());
            }
            if let Some((c, k)) = &tls.client {
                o = o.ssl_client_cert_from_pem(c).ssl_client_key_from_pem(k);
            }
            if !db.is_empty() {
                o = o.database(db);
            }
            Raw::My(o.disable_statement_logging().connect().await?)
        }
        Engine::Postgres => {
            let mut o = PgConnectOptions::new_without_pgpass()
                .host(name)
                .port(port)
                .username(&cfg.user)
                .password(password)
                .database(if db.is_empty() { "postgres" } else { db })
                .application_name("Beavon")
                .ssl_mode(match cfg.ssl {
                    Ssl::Off => PgSslMode::Disable,
                    Ssl::Prefer => PgSslMode::Prefer,
                    Ssl::Require => PgSslMode::Require,
                    Ssl::Verify => PgSslMode::VerifyFull,
                });
            // `host` da el nombre que se comprueba; la dirección puede ser otra
            if local.is_some() {
                o = o.hostaddr(std::net::Ipv4Addr::LOCALHOST);
            } else if name != &cfg.host {
                let a = tokio::net::lookup_host((cfg.host.as_str(), port)).await?.next().ok_or_else(|| sqlx::Error::Configuration("No se encontró el servidor.".into()))?;
                o = o.hostaddr(a.ip());
            }
            if let Some(c) = tls.ca.get(ca) {
                o = o.ssl_root_cert_from_pem(c.clone());
            }
            if let Some((c, k)) = &tls.client {
                o = o.ssl_client_cert_from_pem(c).ssl_client_key_from_pem(k);
            }
            Raw::Pg(o.disable_statement_logging().connect().await?)
        }
        Engine::Sqlite => Raw::Lite(
            SqliteConnectOptions::new()
                .filename(&cfg.database)
                .read_only(cfg.read_only)
                .foreign_keys(true)
                .busy_timeout(Duration::from_secs(5))
                .disable_statement_logging()
                .connect()
                .await?,
        ),
    })
}

fn tls_error(cfg: &Config, m: &str) -> String {
    let name = if cfg.ssl_name.is_empty() { &cfg.host } else { &cfg.ssl_name };
    // Códigos de Windows: el texto cambia con el idioma del sistema
    let why = if m.contains("does not support TLS") {
        "el servidor no ofrece cifrado TLS".into()
    } else if m.contains("-2146762487") || m.contains("-2146762486") {
        "el certificado del servidor no lo firma una autoridad de confianza. Si es propia, elige su archivo en «Autoridad»".into()
    } else if m.contains("-2146762481") {
        format!("el certificado del servidor no está a nombre de «{name}»")
    } else if m.contains("-2146762495") {
        "el certificado del servidor ha caducado o todavía no es válido".into()
    } else {
        m.to_string()
    };
    format!("No se pudo establecer la conexión cifrada: {why}.")
}

/// Los binarios viajan en hexadecimal; el SQL los convierte con UNHEX.
fn bind_text(p: &Cell) -> Option<String> {
    match p {
        Cell::Null => None,
        Cell::Text(s) | Cell::Num { n: s } | Cell::Blob { b: s, .. } => Some(s.clone()),
    }
}

/// Una conexión con nombre: cada pestaña SQL tiene la suya, así BEGIN y COMMIT funcionan entre ejecuciones.
pub struct Slot {
    pub conn: Mutex<Option<(Conn, Instant)>>,
    pid: AtomicU64,
    stop: Arc<AtomicBool>,
    abort: Arc<Notify>,
    beat: Arc<AtomicU64>,
    /// Filas de la orden en marcha.
    pub rows: Arc<AtomicU64>,
}

impl Slot {
    /// Indica si se pidió detener lo que hacía.
    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Olvida la petición, para poder deshacer lo que se dejó a medias.
    pub fn resume(&self) {
        self.stop.store(false, Ordering::Relaxed)
    }
}

const ISAR_RO: &str = "Las bases de datos Isar solo se pueden consultar: Beavon no cambia nada en ellas. Para trabajar con sus datos, usa «Exportar o copiar» y llévalos a otra BD.";

pub struct Session {
    pub cfg: Config,
    password: String,
    slots: Mutex<HashMap<String, Arc<Slot>>>,
    /// Compartido por todas las conexiones de la sesión; se abre con la primera.
    tunnel: Mutex<Option<Arc<Tunnel>>>,
    /// Copia de una base Isar, que se borra con la sesión.
    pub temp: Option<Arc<crate::isar::Temp>>,
}

impl Session {
    pub fn new(mut cfg: Config, password: String) -> Self {
        cfg.read_only |= cfg.isar;
        Session { cfg, password, slots: Default::default(), tunnel: Default::default(), temp: None }
    }

    /// La misma sesión con otra marca o con otro modo de solo lectura. Las conexiones se vuelven a abrir.
    pub fn marked(&self, new: &Config) -> Option<Session> {
        let same = (self.cfg.env, self.cfg.read_only) == (new.env, new.read_only);
        (!same).then(|| Session { temp: self.temp.clone(), ..Session::new(Config { env: new.env, read_only: new.read_only, ..self.cfg.clone() }, self.password.clone()) })
    }

    /// Corta antes de empezar una operación que escribe, en vez de fallar a la mitad.
    pub fn writable(&self) -> Res<()> {
        if self.cfg.isar {
            return Err(ISAR_RO.into());
        }
        if self.cfg.read_only {
            return Err(format!("«{}» es de solo lectura y no admite cambios. Puedes cambiarlo en «Editar conexión».", self.cfg.name));
        }
        Ok(())
    }

    async fn open(&self, db: &str) -> Res<Conn> {
        let t = {
            let mut g = self.tunnel.lock().await;
            if g.is_none() {
                *g = tunnel(&self.cfg).await?;
            }
            g.clone()
        };
        Conn::open_via(&self.cfg, &self.password, db, t).await
    }

    pub async fn slot(&self, key: &str) -> Arc<Slot> {
        let mut m = self.slots.lock().await;
        m.entry(key.into()).or_insert_with(|| Arc::new(Slot { conn: Mutex::new(None), pid: AtomicU64::new(0), stop: Default::default(), abort: Default::default(), beat: Default::default(), rows: Default::default() })).clone()
    }

    /// Asegura que la conexión del hueco está viva y la entrega a `f`.
    pub async fn ready<'a>(&self, slot: &'a Slot, db: &str) -> Res<tokio::sync::MutexGuard<'a, Option<(Conn, Instant)>>> {
        let mut g = slot.conn.lock().await;
        if let Some((c, last)) = g.as_mut() {
            if c.dead || (last.elapsed() > Duration::from_secs(60) && !c.alive().await) {
                let undone = c.tx && !c.dead; // si ya falló, el corte ya se avisó
                *g = None;
                slot.pid.store(0, Ordering::Relaxed);
                if undone {
                    return Err("Se cortó la conexión con una transacción abierta: lo que no confirmaste con COMMIT se deshizo. Vuelve a ejecutarlo desde BEGIN.".into());
                }
            }
        }
        if g.is_none() {
            let mut c = answer(&slot.abort, Duration::MAX, self.open(db)).await?;
            c.log.stop = Some(slot.stop.clone());
            c.log.rows = slot.rows.clone();
            c.abort = slot.abort.clone();
            c.beat = slot.beat.clone();
            let pid = match &mut c.raw {
                Raw::My(_) => {
                    let r = c.texts("SELECT CONNECTION_ID(), VERSION()").await?;
                    c.versioned(r[0][1].as_deref().unwrap_or_default());
                    r
                }
                Raw::Pg(_) => c.texts("SELECT pg_backend_pid()").await?,
                Raw::Lite(l) => {
                    let stop = slot.stop.clone();
                    l.lock_handle().await.map_err(err)?.set_progress_handler(2000, move || !stop.load(Ordering::Relaxed));
                    vec![]
                }
            };
            let pid = pid.first().and_then(|r| r[0].as_ref()).and_then(|s| s.parse().ok()).unwrap_or(0);
            slot.pid.store(pid, Ordering::Relaxed);
            *g = Some((c, Instant::now()));
        }
        slot.stop.store(false, Ordering::Relaxed);
        slot.rows.store(0, Ordering::Relaxed);
        g.as_mut().unwrap().1 = Instant::now();
        Ok(g)
    }

    pub async fn cancel(&self, key: &str) -> Res<()> {
        let Some(slot) = self.slots.lock().await.get(key).cloned() else { return Ok(()) };
        let busy = || slot.conn.try_lock().is_err();
        if !busy() {
            return Ok(()); // ya terminó: detener ahora alcanzaría a la siguiente orden
        }
        slot.stop.store(true, Ordering::Relaxed);
        let pid = slot.pid.load(Ordering::Relaxed);
        let (sql, at_work) = match self.cfg.engine {
            Engine::Mysql => (format!("KILL QUERY {pid}"), format!("SELECT 1 FROM information_schema.PROCESSLIST WHERE ID = {pid} AND COMMAND <> 'Sleep'")),
            Engine::Postgres => (format!("SELECT pg_cancel_backend({pid})"), format!("SELECT 1 FROM pg_stat_activity WHERE pid = {pid} AND state NOT LIKE 'idle%'")),
            Engine::Sqlite => return Ok(()),
        };
        if pid == 0 {
            slot.abort.notify_waiters(); // todavía estaba conectando
            return Ok(());
        }
        let kill = async {
            let mut c = self.open("").await?;
            // Si mientras tanto se enteró sola, la orden cortaría lo que está deshaciendo
            if slot.stopped() {
                c.exec(&sql).await?;
            }
            Ok::<_, String>(c)
        };
        let Ok(Ok(mut c)) = tokio::time::timeout(Duration::from_secs(5), kill).await else {
            slot.abort.notify_waiters(); // no se llega al servidor para detenerla: se abandona la conexión
            return Ok(());
        };
        // El servidor la detuvo, pero si la conexión murió en silencio la respuesta no llegará nunca
        let mut quiet = None;
        while busy() && slot.stopped() {
            tokio::time::sleep(Duration::from_millis(if quiet.is_none() { 20 } else { 2000 })).await;
            let beat = slot.beat.load(Ordering::Relaxed);
            if !busy() || !slot.stopped() {
                break;
            }
            let working = c.catalog(&[at_work.clone()]).await.is_ok_and(|r| !r[0].is_empty());
            if !working && quiet == Some(beat) {
                slot.abort.notify_waiters();
                break;
            }
            quiet = Some(if working { u64::MAX } else { beat });
        }
        Ok(())
    }

    pub async fn close(&self, key: &str) {
        let _ = self.cancel(key).await; // lo que siga en marcha ya no le sirve a nadie
        self.slots.lock().await.remove(key);
    }

    /// Identificadores que tienen en el servidor las conexiones de esta sesión.
    pub async fn pids(&self) -> Vec<u64> {
        self.slots.lock().await.values().map(|s| s.pid.load(Ordering::Relaxed)).filter(|p| *p > 0).collect()
    }

    /// Cierra las conexiones auxiliares cuyo nombre empieza por `prefix`.
    pub async fn close_under(&self, prefix: &str) {
        self.slots.lock().await.retain(|k, _| !k.starts_with(prefix));
    }

    /// Cierra las conexiones que nadie está usando, necesario antes de borrar una base. Las de otros trabajos se quedan: hay que poder detenerlos.
    pub async fn close_all(&self) {
        self.slots.lock().await.retain(|_, s| Arc::strong_count(s) > 1);
    }
}

#[cfg(test)]
mod short_tests {
    #[test]
    fn short() {
        for (a, b) in [("0.10000000000000001", "0.1"), ("1.0000000000000001e+300", "1e+300"), ("1.2345679e+06", "1.2345679e+06"), ("-Infinity", "-Infinity"), ("NaN", "NaN"), ("12.5", "12.5")] {
            assert_eq!(super::short::<f64>(a, 17), b);
        }
        assert_eq!(super::short::<f32>("0.100000001", 8), "0.1");
        assert_eq!(super::short::<f32>("1.2345679e+06", 8), "1.2345679e+06");
    }
}
