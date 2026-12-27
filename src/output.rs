//! Registro en vivo de las sentencias que ejecuta la aplicación, para el panel de salida.
use crate::{
    db::Cell,
    split::keyword,
};
use serde::Serialize;
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Notify;

/// Longitud máxima del SQL que se envía al panel.
const MAX_SQL: usize = 20_000;
/// Sentencias pendientes de enviar; por encima se descartan las más antiguas.
const MAX_QUEUE: usize = 2000;
/// Escrituras seguidas y parecidas que se muestran una a una antes de agruparlas.
const ONE_BY_ONE: u64 = 20;

static QUEUE: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());
static WAKE: Notify = Notify::const_new();
static SEQ: AtomicU64 = AtomicU64::new(1);

/// Una sentencia. Se envía al empezar y otra vez, con el mismo `id`, al terminar.
#[derive(Clone, Debug, Serialize)]
pub struct Entry {
    id: u64,
    conn: String,
    db: String,
    sql: String,
    /// El SQL se recortó: no sirve para volver a ejecutarlo.
    cut: bool,
    at: u64,
    /// Microsegundos; vacío mientras se ejecuta.
    us: Option<u64>,
    rows: u64,
    /// Devuelve filas en vez de modificarlas.
    read: bool,
    error: Option<String>,
    /// Consulta del catálogo o ajuste de la sesión, no pedida por el usuario.
    internal: bool,
    /// Sentencias que resume la entrada.
    n: u64,
}

fn push(e: Entry) {
    let mut q = QUEUE.lock().unwrap();
    match q.iter_mut().rev().find(|x| x.id == e.id) {
        Some(x) => *x = e,
        None => {
            if q.len() == MAX_QUEUE {
                q.pop_front();
            }
            q.push_back(e)
        }
    }
    drop(q);
    WAKE.notify_one();
}

/// Entrega lo registrado en lotes, para no enviar un evento por sentencia.
pub async fn deliver(send: impl Fn(Vec<Entry>)) {
    loop {
        WAKE.notified().await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        let v: Vec<_> = std::mem::take(&mut *QUEUE.lock().unwrap()).into();
        if !v.is_empty() {
            send(v)
        }
    }
}

/// Lo que cada conexión necesita para registrar sus sentencias.
#[derive(Default)]
pub struct Log {
    conn: String,
    db: String,
    /// Todas las sentencias pertenecen a una importación: se agrupan aunque no se parezcan.
    pub batch: bool,
    /// Petición de detener de su hueco. MySQL puede terminar «bien» una sentencia detenida.
    pub stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Filas leídas o escritas desde que empezó la orden, para enseñar el avance.
    pub rows: std::sync::Arc<std::sync::atomic::AtomicU64>,
    key: String,
    run: u64,
    last: Option<Instant>,
    fold: Option<Entry>,
}

pub struct Running {
    e: Entry,
    t: Instant,
    fold: bool,
}

impl Log {
    pub fn new(conn: String, db: String) -> Log {
        Log { conn, db, ..Default::default() }
    }

    /// `None` si la conexión no está guardada todavía (prueba de conexión).
    pub fn start(&mut self, sql: &str, params: &[Cell], internal: bool) -> Option<Running> {
        if self.conn.is_empty() {
            return None;
        }
        let kw = keyword(sql);
        let mut fold = false;
        if !internal {
            let write = ["INSERT", "UPDATE", "DELETE", "REPLACE"].contains(&kw.as_str());
            let key = if self.batch { "*" } else if write { shape(sql) } else { "" };
            let again = !key.is_empty() && key == self.key && self.last.is_some_and(|l| l.elapsed() < Duration::from_secs(1));
            if !again {
                self.key = key.into();
                self.run = 0;
                self.fold = None;
            }
            self.run += 1;
            fold = self.run > ONE_BY_ONE;
        }
        let mut text = secret(&kw, sql).unwrap_or_else(|| clip(sql, MAX_SQL).to_string());
        let cut = text.len() < sql.len() || text.ends_with(HIDDEN);
        if !params.is_empty() {
            let v: Vec<_> = params.iter().map(show).collect();
            text += &format!("\n-- valores: {}", clip(&v.join(", "), 2000));
        }
        let at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        let read = ["SELECT", "WITH", "SHOW", "EXPLAIN", "VALUES", "TABLE", "PRAGMA", "DESCRIBE", "DESC"].contains(&kw.as_str());
        let e = Entry { id: SEQ.fetch_add(1, Ordering::Relaxed), conn: self.conn.clone(), db: self.db.clone(), sql: text, cut, at, us: None, rows: 0, read, error: None, internal, n: 1 };
        if !fold {
            push(e.clone());
        }
        Some(Running { e, t: Instant::now(), fold })
    }

    pub fn end(&mut self, r: Option<Running>, rows: u64, error: Option<&String>) {
        let Some(Running { mut e, t, fold }) = r else { return };
        e.us = Some(t.elapsed().as_micros() as u64);
        e.rows = rows;
        if !e.internal {
            self.last = Some(Instant::now());
        }
        if let Some(m) = error {
            // El servidor cita en el mensaje parte de la sentencia
            let m = if e.sql.ends_with(HIDDEN) { m.split(" near ").next().unwrap_or(m) } else { m };
            e.error = Some(clip(m, 4000).into());
        } else if !e.internal && self.stop.as_ref().is_some_and(|s| s.load(Ordering::Relaxed)) {
            e.error = Some("Cancelada.".into());
        } else if fold {
            if let Some(f) = &self.fold {
                e.id = f.id;
                e.at = f.at;
                e.n += f.n;
                e.rows += f.rows;
                e.us = Some(e.us.unwrap_or(0) + f.us.unwrap_or(0));
            }
            self.fold = Some(e.clone());
        }
        push(e);
    }
}

pub fn clip(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut i = max;
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    &s[..i]
}

fn show(c: &Cell) -> String {
    match c {
        Cell::Null => "NULL".into(),
        Cell::Num { n } => n.clone(),
        Cell::Text(s) if s.len() > 200 => format!("'{}…'", clip(s, 200)),
        Cell::Text(s) => format!("'{}'", s.replace('\'', "''")),
        Cell::Blob { len, .. } => format!("({len} bytes)"),
    }
}

/// Parte de la sentencia que comparten las de un mismo lote.
fn shape(sql: &str) -> &str {
    let s = clip(sql, 200);
    let end = ["(", " SET ", " WHERE "].iter().filter_map(|k| s.find(k)).min().unwrap_or(s.len());
    &s[..end]
}

const HIDDEN: &str = "••• (oculto)";

/// Las sentencias que fijan contraseñas se muestran solo hasta donde empieza la contraseña.
pub fn secret(kw: &str, sql: &str) -> Option<String> {
    if !["CREATE", "ALTER", "SET", "GRANT", "CHANGE", "START"].contains(&kw) {
        return None;
    }
    let up = sql.to_ascii_uppercase();
    let at = ["PASSWORD", "IDENTIFIED", "CONNECTION", "OPTIONS"].iter().filter_map(|k| up.find(k).map(|p| p + k.len())).min()?;
    // Una tabla o una vista pueden tener una columna «password»
    const PLAIN: [&str; 16] = ["TABLE", "VIEW", "INDEX", "UNIQUE", "OR", "FUNCTION", "PROCEDURE", "TRIGGER", "DATABASE", "SCHEMA", "TYPE", "TEMPORARY", "TEMP", "MATERIALIZED", "SEQUENCE", "FULLTEXT"];
    let second = up.find(kw).and_then(|p| up[p + kw.len()..].split_whitespace().next()).unwrap_or_default();
    if (kw == "CREATE" || kw == "ALTER") && PLAIN.contains(&second) {
        return None;
    }
    Some(format!("{} {HIDDEN}", clip(&sql[..at], MAX_SQL)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mine(conn: &str) -> Vec<Entry> {
        QUEUE.lock().unwrap().iter().filter(|e| e.conn == conn).cloned().collect()
    }

    #[test]
    fn hides_passwords() {
        for s in ["create user a identified by 's3c'", "ALTER ROLE x WITH PASSWORD 's3c'", "create /* */ user a identified by 's3c'", "SET PASSWORD FOR a = 's3c'", "CREATE USER MAPPING FOR a SERVER b OPTIONS (password 's3c')"] {
            assert!(!secret(&keyword(s), s).unwrap().contains("s3c"), "{s}");
        }
        let s = "create table u(password varchar(9) default 'x')";
        assert_eq!(secret("CREATE", s), None);
    }

    #[test]
    fn folds_bulk_writes() {
        let mut l = Log { conn: "fold".into(), ..Default::default() };
        for i in 0..100 {
            let r = l.start(&format!("INSERT INTO t (a) VALUES ({i})"), &[], false);
            l.end(r, 1, None);
        }
        // Leer lo mismo muchas veces nunca se agrupa
        for _ in 0..30 {
            let r = l.start("SELECT * FROM t", &[], false);
            l.end(r, 5, None);
        }
        let v = mine("fold");
        assert_eq!(v.len() as u64, ONE_BY_ONE + 1 + 30);
        assert_eq!((v[20].n, v[20].rows), (80, 80));
        assert!(v.iter().all(|e| e.us.is_some()));
        assert!(Log::default().start("SELECT 1", &[], false).is_none());
    }
}
