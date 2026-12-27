//! Lectura de archivos hechos por otros programas: codificación, ejecución de .sql por partes y reconocimiento de su origen.
use crate::{
    db::{hex, lost, Conn, Engine, Res},
    io::{io, Imported},
    split,
};
use serde::Serialize;
use std::{
    fs::File,
    io::Read,
    path::Path,
    sync::atomic::Ordering,
};

const CHUNK: usize = 1 << 20;

#[derive(Clone, Copy, PartialEq)]
enum Enc {
    Raw,
    Latin,
    Utf16 { big: bool },
}

/// Lee un archivo y lo entrega en UTF-8 (o tal cual, con `Raw`).
struct Decoder {
    f: File,
    enc: Enc,
    /// Bytes ya leídos del disco sin convertir.
    left: Vec<u8>,
    out: Vec<u8>,
    at: usize,
    /// Bytes leídos del disco.
    seen: u64,
}

impl Decoder {
    /// La marca inicial, o un cero en el primer carácter, delatan UTF-16; el resto se entrega sin tocar.
    fn open(path: &Path) -> Res<Decoder> {
        let mut f = File::open(path).map_err(io)?;
        let mut b = vec![0; 16];
        let mut n = 0;
        while n < b.len() {
            match f.read(&mut b[n..]).map_err(io)? {
                0 => break,
                x => n += x,
            }
        }
        b.truncate(n);
        let (enc, skip) = match b.as_slice() {
            [0xFF, 0xFE, ..] => (Enc::Utf16 { big: false }, 2),
            [0xFE, 0xFF, ..] => (Enc::Utf16 { big: true }, 2),
            [0xEF, 0xBB, 0xBF, ..] => (Enc::Raw, 3),
            [a, 0, ..] if *a != 0 => (Enc::Utf16 { big: false }, 0),
            [0, a, ..] if *a != 0 => (Enc::Utf16 { big: true }, 0),
            _ => (Enc::Raw, 0),
        };
        Ok(Decoder { f, enc, left: b.split_off(skip), out: vec![], at: 0, seen: n as u64 })
    }

    fn fill(&mut self) -> std::io::Result<()> {
        let from = self.left.len();
        self.left.resize(from + (1 << 16), 0);
        let n = self.f.read(&mut self.left[from..])?;
        self.left.truncate(from + n);
        self.seen += n as u64;
        self.at = 0;
        self.out.clear();
        match self.enc {
            Enc::Raw => std::mem::swap(&mut self.out, &mut self.left),
            Enc::Latin => self.out.extend(latin(&std::mem::take(&mut self.left)).bytes()),
            Enc::Utf16 { big } => {
                let mut u: Vec<u16> = self.left.chunks_exact(2).map(|p| if big { u16::from_be_bytes([p[0], p[1]]) } else { u16::from_le_bytes([p[0], p[1]]) }).collect();
                // La primera mitad de un par espera a la siguiente lectura
                if n > 0 && u.last().is_some_and(|x| (0xD800..0xDC00).contains(x)) {
                    u.pop();
                }
                self.left.drain(..u.len() * 2);
                self.out.extend(char::decode_utf16(u).map(|c| c.unwrap_or('\u{FFFD}')).collect::<String>().bytes());
                if n == 0 {
                    self.left.clear();
                } else if self.out.is_empty() {
                    return self.fill();
                }
            }
        }
        Ok(())
    }
}

impl Read for Decoder {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        if self.at == self.out.len() {
            self.fill()?;
        }
        let n = b.len().min(self.out.len() - self.at);
        b[..n].copy_from_slice(&self.out[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// Windows-1252, que contiene a Latin-1.
fn latin(b: &[u8]) -> String {
    const HIGH: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8D}', 'Ž', '\u{8F}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9D}', 'ž', 'Ÿ',
    ];
    b.iter().map(|&x| if (0x80..0xA0).contains(&x) { HIGH[x as usize - 0x80] } else { x as char }).collect()
}

/// Comprueba por partes si los primeros `max` bytes son UTF-8.
fn is_utf8(r: impl Read, max: u64) -> Res<bool> {
    let mut r = r.take(max);
    let (mut b, mut keep) = (vec![0; 1 << 16], 0);
    loop {
        let n = r.read(&mut b[keep..]).map_err(io)?;
        if n == 0 {
            return Ok(keep == 0 || r.limit() == 0);
        }
        let end = keep + n;
        match std::str::from_utf8(&b[..end]) {
            Ok(_) => keep = 0,
            Err(e) if e.error_len().is_some() => return Ok(false),
            Err(e) => {
                b.copy_within(e.valid_up_to()..end, 0);
                keep = end - e.valid_up_to();
            }
        }
    }
}

/// Texto en UTF-8 de un archivo UTF-8, UTF-16 o Windows-1252 (los CSV de Excel en español). `probe`: bytes que se miran para saberlo.
pub fn text_reader(path: &Path, probe: u64) -> Res<impl Read> {
    let latin = !is_utf8(Decoder::open(path)?, probe)?;
    let mut d = Decoder::open(path)?;
    if latin {
        d.enc = Enc::Latin;
    }
    Ok(d)
}

pub fn read_text(path: &Path) -> Res<String> {
    let mut s = String::new();
    text_reader(path, u64::MAX)?.read_to_string(&mut s).map_err(io)?;
    Ok(s)
}

/// El archivo, leído por trozos: solo está en memoria lo que falta por ejecutar.
struct Source {
    d: Decoder,
    total: u64,
    buf: Vec<u8>,
    at: usize,
    eof: bool,
    line: usize,
}

impl Source {
    fn open(path: &Path) -> Res<Source> {
        let total = std::fs::metadata(path).map_err(io)?.len();
        let mut s = Source { d: Decoder::open(path)?, total, buf: vec![], at: 0, eof: false, line: 1 };
        s.more(CHUNK)?;
        let other = match s.rest() {
            b if b.starts_with(b"PGDMP") => "Es un volcado de pg_dump en su formato propio, no texto SQL. Vuelve a generarlo con --format=plain.",
            b if b.starts_with(&[0x1F, 0x8B]) || b.starts_with(b"PK\x03\x04") => "El archivo está comprimido. Descomprímelo y elige el .sql que contiene.",
            b if b.starts_with(b"SQLite format 3\0") => "Es una base de datos SQLite, no un archivo SQL. Ábrela creando una conexión SQLite.",
            _ => return Ok(s),
        };
        Err(other.into())
    }
    fn rest(&self) -> &[u8] {
        &self.buf[self.at..]
    }
    fn skip(&mut self, n: usize) {
        self.line += self.rest()[..n].iter().filter(|&&b| b == b'\n').count();
        self.at += n;
    }
    fn more(&mut self, n: usize) -> Res<()> {
        self.buf.drain(..std::mem::take(&mut self.at));
        let had = self.buf.len();
        self.eof = (&mut self.d).take(n as u64).read_to_end(&mut self.buf).map_err(io)? < n;
        debug_assert!(self.buf.len() >= had);
        Ok(())
    }
    /// Bytes del archivo ya aprovechados.
    fn bytes(&self) -> u64 {
        self.d.seen.saturating_sub((self.rest().len() + self.d.out.len() - self.d.at) as u64).min(self.total)
    }

    /// Siguiente trozo de los datos de un COPY, por líneas enteras. `None` tras la línea `\.`.
    fn copy_data(&mut self, over: &mut bool) -> Res<Option<Vec<u8>>> {
        if *over {
            return Ok(None);
        }
        let mut step = CHUNK;
        while !self.eof && !self.rest().contains(&b'\n') {
            self.more(step)?;
            step *= 2;
        }
        let b = self.rest();
        let mut i = 0;
        while i < b.len() {
            let end = b[i..].iter().position(|&x| x == b'\n').map(|p| i + p + 1);
            let Some(end) = end.or(self.eof.then_some(b.len())) else { break };
            if b[i..end].trim_ascii_end() == b"\\." {
                *over = true;
                let v = b[..i].to_vec();
                self.skip(end);
                return Ok(Some(v));
            }
            i = end;
        }
        let v = b[..i].to_vec();
        self.skip(i);
        *over = v.is_empty();
        Ok((!v.is_empty()).then_some(v))
    }
}

/// Codificación que el propio archivo declara.
enum Charset {
    Utf8,
    Latin,
    Other(String),
}

fn charset(name: &str) -> Charset {
    let n = name.trim_matches(|c| c == '\'' || c == '"').to_ascii_lowercase().replace(['-', '_'], "");
    match n.as_str() {
        "utf8" | "utf8mb4" | "utf8mb3" | "unicode" | "sqlascii" | "binary" | "default" | "ascii" => Charset::Utf8,
        "latin1" | "win1252" | "windows1252" | "iso88591" | "cp1252" => Charset::Latin,
        _ => Charset::Other(name.trim_matches(|c| c == '\'' || c == '"').into()),
    }
}

/// Principio de una sentencia sin comentarios iniciales y con los `/*!40101 … */` de MySQL abiertos.
fn opening(e: Engine, sql: &str) -> String {
    let mut s = sql;
    loop {
        s = s.trim_start();
        s = if s.starts_with("--") || s.starts_with('#') && e == Engine::Mysql {
            s.split_once('\n').map_or("", |x| x.1)
        } else if s.starts_with("/*") && !s.starts_with("/*!") {
            s.split_once("*/").map_or("", |x| x.1)
        } else {
            break;
        }
    }
    let mut s = crate::output::clip(s, 400).to_string();
    while let Some(p) = s.find("/*!") {
        let n = s[p + 3..].bytes().take_while(u8::is_ascii_digit).count();
        s.replace_range(p..p + 3 + n, " ");
        if let Some(q) = s[p..].find("*/") {
            s.replace_range(p + q..p + q + 2, " ");
        }
    }
    s
}

/// Base que la sentencia crea, borra o elige.
fn database(e: Engine, t: &[split::Token]) -> Option<String> {
    let word = |i: usize, l: &[&str]| t.get(i).is_some_and(|x: &split::Token| x.any(l));
    let base: &[&str] = if e == Engine::Mysql { &["DATABASE", "SCHEMA"] } else { &["DATABASE"] };
    let mut i = if e == Engine::Mysql && word(0, &["USE"]) {
        1
    } else if word(0, &["CREATE", "DROP", "ALTER"]) && word(1, base) {
        2
    } else if e == Engine::Postgres && word(0, &["COMMENT"]) && word(2, base) {
        3
    } else {
        return None;
    };
    while word(i, &["IF", "NOT", "EXISTS"]) {
        i += 1;
    }
    t.get(i)?.name()
}

/// Nombre que recibe `\connect`, también en la forma `dbname='x'`.
fn connect_to(arg: &str) -> String {
    let a = arg.split_once("dbname=").map_or(arg, |x| x.1).trim_start();
    match a.chars().next() {
        // Entre comillas el nombre puede llevar espacios, y una comilla propia va doblada
        Some(q @ ('"' | '\'')) => {
            let two = format!("{q}{q}");
            a[1..].replace(&two, "\0").split(q).next().unwrap_or("").replace('\0', &q.to_string())
        }
        _ => a.split_whitespace().next().unwrap_or("").trim_matches(|c| "'\"".contains(c)).into(),
    }
}

/// Pasa a UTF-8 una sentencia de MySQL con bytes sueltos: mysqldump escribe los binarios tal cual dentro de las comillas.
fn mysql_text(b: &[u8], latin1: bool) -> String {
    let text = |b: &[u8]| match std::str::from_utf8(b) {
        Ok(s) if !latin1 => s.to_string(),
        _ => latin(b),
    };
    let (mut out, mut i, mut from) = (String::new(), 0, 0);
    while i < b.len() {
        let to = |p: Option<usize>, n: usize| p.map_or(b.len(), |p| i + p + n);
        i = match b[i] {
            b'`' => split::skip_quoted(b, i, b'`', false),
            b'#' => to(b[i..].iter().position(|&x| x == b'\n'), 1),
            b'-' if b[i..].starts_with(b"-- ") => to(b[i..].iter().position(|&x| x == b'\n'), 1),
            b'/' if b[i..].starts_with(b"/*") && b.get(i + 2) != Some(&b'!') => to(b[i..].windows(2).position(|w| w == b"*/"), 2),
            q @ (b'\'' | b'"') => {
                let end = split::skip_quoted(b, i, q, true).min(b.len());
                let lit = &b[i..end];
                let marked = b[..i].trim_ascii_end().ends_with(b"_binary");
                let odd = || lit.windows(2).any(|w| w == b"\\0") || lit.iter().any(|&x| x < 32 && !b"\t\n\r".contains(&x));
                if !lit.is_ascii() && (marked || std::str::from_utf8(lit).is_err() && odd()) && lit.len() > 2 {
                    out += &text(&b[from..i]);
                    out += "0x";
                    out += &hex(&unescape(&lit[1..lit.len() - 1], q));
                    from = end;
                }
                end
            }
            _ => i + 1,
        };
    }
    out + &text(&b[from..])
}

fn unescape(b: &[u8], q: u8) -> Vec<u8> {
    let (mut v, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        let next = b.get(i + 1).copied();
        match (b[i], next) {
            (b'\\', Some(x)) => {
                v.push(match x {
                    b'0' => 0,
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    b'b' => 8,
                    b'Z' => 26,
                    x => x,
                });
                i += 2;
            }
            (x, Some(y)) if x == q && y == q => {
                v.push(q);
                i += 2;
            }
            (x, _) => {
                v.push(x);
                i += 1;
            }
        }
    }
    v
}

/// Ejecución de un archivo .sql sobre la base elegida.
struct Run<'a> {
    c: &'a mut Conn,
    e: Engine,
    set: Charset,
    /// Base elegida. Vacía: mandan las del archivo.
    db: String,
    /// Base que nombra el archivo y que se sustituye por la elegida.
    own: Option<String>,
    /// pg_dump en Windows cambia cada salto de línea, también los que van dentro de los textos.
    crlf: bool,
    /// El archivo gobierna sus confirmaciones.
    auto: bool,
    /// Escrituras seguidas que se envían juntas, con su línea.
    group: Vec<(usize, String)>,
    size: usize,
    done: usize,
    notes: Vec<String>,
}

type Halt = (usize, String);

impl Run<'_> {
    fn note(&mut self, s: String) {
        if !self.notes.contains(&s) {
            self.notes.push(s);
        }
    }

    fn text(&self, b: &[u8]) -> Res<String> {
        let s = self.decoded(b)?;
        Ok(if self.crlf { s.replace("\r\n", "\n") } else { s })
    }

    fn decoded(&self, b: &[u8]) -> Res<String> {
        match &self.set {
            _ if b.is_ascii() => Ok(String::from_utf8_lossy(b).into_owned()),
            Charset::Other(n) => Err(format!("El archivo está en la codificación «{n}», que no se puede leer. Guárdalo en UTF-8.")),
            set => match std::str::from_utf8(b) {
                Ok(s) if matches!(set, Charset::Utf8) => Ok(s.into()),
                _ if self.e == Engine::Mysql => Ok(mysql_text(b, matches!(set, Charset::Latin))),
                _ => Ok(latin(b)),
            },
        }
    }

    /// Decide si la sentencia se ejecuta: las que cambian de base o de codificación las atiende la importación.
    fn wanted(&mut self, sql: &str) -> Res<bool> {
        let e = self.e;
        let kw = split::keyword(sql);
        if !["", "SET", "CREATE", "DROP", "ALTER", "USE", "COMMENT"].contains(&kw.as_str()) {
            return Ok(true);
        }
        let head = opening(e, sql);
        let t = split::tokens(e, &head);
        let is = |i: usize, w: &str| t.get(i).is_some_and(|x| x.is(w));
        if is(0, "SET") {
            self.auto |= is(1, "AUTOCOMMIT");
            let at = match e {
                Engine::Mysql if is(1, "NAMES") => 2,
                Engine::Mysql if is(1, "CHARACTER_SET_CLIENT") => 3,
                Engine::Mysql if is(1, "CHARACTER") && is(2, "SET") => 3,
                Engine::Postgres if is(1, "CLIENT_ENCODING") => 3,
                _ if e == Engine::Mysql && head.to_ascii_uppercase().contains("GLOBAL.GTID_PURGED") => {
                    self.note("Se omitió GTID_PURGED: cambiaría la replicación de este servidor.".into());
                    return Ok(false);
                }
                _ => return Ok(true),
            };
            let Some(v) = t.get(at) else { return Ok(true) };
            self.set = if v.s == "@" { Charset::Utf8 } else { charset(v.s) };
            // La conexión siempre envía UTF-8: lo que se convierte es el archivo
            return Ok(matches!(self.set, Charset::Utf8) && !v.s.to_ascii_lowercase().contains("binary") && e == Engine::Mysql);
        }
        match database(e, &t) {
            Some(n) => self.base(n),
            None => Ok(true),
        }
    }

    fn base(&mut self, n: String) -> Res<bool> {
        if self.e == Engine::Mysql && (self.db.is_empty() || n == self.db && self.own.is_none()) {
            self.db.clear(); // se eligió la del archivo: se sigue al pie de la letra
            return Ok(true);
        }
        match &self.own {
            Some(o) if *o != n => Err(format!("El archivo contiene varias bases de datos («{o}» y «{n}») y no caben en una sola. {}", if self.e == Engine::Mysql { "Elige «La del archivo» como destino." } else { "Exporta cada una en su propio archivo." })),
            Some(_) => Ok(false),
            None => {
                if n != self.db {
                    self.note(format!("El archivo era de la base de datos «{n}»; se importó en «{}».", self.db));
                }
                self.own = Some(n);
                Ok(false)
            }
        }
    }

    /// Órdenes de psql, que el servidor no entiende.
    fn psql(&mut self, line: &str) -> Res<()> {
        let (cmd, arg) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        match cmd {
            "\\restrict" | "\\unrestrict" | "\\echo" | "\\qecho" | "\\warn" | "\\timing" | "\\pset" | "\\." => {}
            // Solo los ajustes propios de psql (ON_ERROR_STOP, VERBOSITY…); con una variable del archivo faltaría sustituirla
            "\\set" if arg.trim_start().starts_with(|c: char| c.is_ascii_uppercase()) => {}
            "\\encoding" => self.set = charset(arg.trim()),
            "\\connect" | "\\c" => {
                let n = connect_to(arg);
                if !n.is_empty() && n != "-" {
                    self.base(n)?;
                }
            }
            _ => return Err(format!("El archivo usa la orden {cmd} de psql, que solo funciona en ese programa.")),
        }
        Ok(())
    }

    /// Lo que un servidor distinto puede no tener, y sin lo que los datos quedan igual.
    fn forgive(&mut self, sql: &str, m: &str) -> bool {
        if self.e != Engine::Postgres || !m.contains("[42704]") || self.c.in_tx() {
            return false;
        }
        let up = opening(self.e, sql).to_ascii_uppercase();
        match split::keyword(sql).as_str() {
            "SET" => true, // un ajuste de una versión más nueva
            "GRANT" | "REVOKE" => {
                self.note("Se omitieron permisos de usuarios que no existen en este servidor.".into());
                true
            }
            "ALTER" if up.contains(" OWNER TO ") || up.contains("DEFAULT PRIVILEGES") => {
                self.note("Lo importado pertenece a tu usuario: el propietario original no existe en este servidor.".into());
                true
            }
            _ => false,
        }
    }

    async fn one(&mut self, line: usize, raw: &[u8]) -> Result<(), Halt> {
        let at = |m: String| (line, m);
        let sql = self.text(raw).map_err(at)?;
        if self.e == Engine::Postgres && sql.starts_with('\\') {
            self.flush().await?;
            return self.psql(&sql).map_err(at);
        }
        if ["INSERT", "REPLACE", "UPDATE", "DELETE"].contains(&split::keyword(&sql).as_str()) {
            self.size += sql.len();
            self.group.push((line, sql));
            if self.size >= CHUNK || self.group.len() >= 1000 {
                self.flush().await?;
            }
            return Ok(());
        }
        self.flush().await?;
        if self.wanted(&sql).map_err(at)? {
            if let Err(m) = self.c.exec(&sql).await {
                if !self.forgive(&sql, &m) {
                    return Err((line, m));
                }
            }
        }
        self.done += 1;
        Ok(())
    }

    /// Envía el grupo en un viaje. Lo anterior a un fallo se conserva, como si fueran una a una.
    async fn flush(&mut self) -> Result<(), Halt> {
        self.size = 0;
        let (lines, sqls): (Vec<_>, Vec<_>) = std::mem::take(&mut self.group).into_iter().unzip();
        if sqls.is_empty() {
            return Ok(());
        }
        // Confirmar fila a fila es lo que más tarda
        let wrap = sqls.len() > 1 && !self.auto && !self.c.in_tx();
        if wrap {
            self.c.exec("BEGIN").await.map_err(|m| (lines[0], m))?;
        }
        let (mut n, mut r) = self.c.batch(&sqls).await;
        if wrap {
            match &r {
                Err(m) if lost(m) => n = 0,
                Err(_) if self.e == Engine::Postgres => {
                    let _ = self.c.exec("ROLLBACK").await;
                    if n > 0 {
                        n = self.c.batch(&sqls[..n]).await.0;
                    }
                }
                _ => {
                    if let Err(m) = self.c.exec("COMMIT").await {
                        (n, r) = (0, r.and(Err(m)));
                    }
                }
            }
        }
        self.done += n;
        r.map_err(|m| (lines[n.min(lines.len() - 1)], m))
    }

    async fn copy(&mut self, s: &mut Source, line: usize, raw: &[u8], say: &mut impl FnMut(u64, u64, usize)) -> Result<(), Halt> {
        self.flush().await?;
        let sql = self.text(raw).map_err(|m| (line, m))?;
        // Los datos empiezan en la línea siguiente
        while !s.eof && !s.rest().contains(&b'\n') {
            s.more(CHUNK).map_err(|m| (line, m))?;
        }
        let n = s.rest().iter().position(|&b| b == b'\n').map_or(s.rest().len(), |p| p + 1);
        s.skip(n);
        let (mut over, done, me) = (false, self.done, &*self);
        let latin1 = matches!(me.set, Charset::Latin);
        let other = if let Charset::Other(n) = &me.set { Some(n.clone()) } else { None };
        let mut next = || {
            let Some(b) = s.copy_data(&mut over)? else { return Ok(None) };
            say(s.bytes(), s.total, done);
            Ok(Some(match &other {
                _ if b.is_ascii() => b,
                Some(n) => return Err(format!("El archivo está en la codificación «{n}», que no se puede leer. Guárdalo en UTF-8.")),
                None if latin1 || std::str::from_utf8(&b).is_err() => latin(&b).into_bytes(),
                None => b,
            }))
        };
        self.c.copy(&sql, &mut next).await.map_err(|m| (line, m))?;
        self.done += 1;
        Ok(())
    }

    fn stopped(&self) -> bool {
        self.c.log.stop.as_ref().is_some_and(|s| s.load(Ordering::Relaxed))
    }

    async fn all(&mut self, s: &mut Source, say: &mut impl FnMut(u64, u64, usize)) -> Result<(), Halt> {
        let mut delim = b";".to_vec();
        let mut step = CHUNK;
        loop {
            let (st, used) = split::scan(self.e, s.rest(), &mut delim, s.eof, true);
            if used == 0 {
                if s.eof {
                    return self.flush().await;
                }
                // Una sentencia que no cabe: se lee cada vez el doble para no repasarla sin fin
                s.more(step).map_err(|m| (s.line, m))?;
                step *= 2;
                continue;
            }
            step = CHUNK;
            let part = s.rest()[..used].to_vec();
            let (mut line, mut from, start) = (s.line, 0, s.line);
            s.skip(used);
            for (i, &(a, b)) in st.iter().enumerate() {
                line += part[from..a].iter().filter(|&&x| x == b'\n').count();
                from = a;
                if self.stopped() {
                    return Err((line, String::new()));
                }
                if i + 1 == st.len() && self.e == Engine::Postgres && split::is_copy(&part[a..b]) {
                    self.copy(s, line, &part[a..b], say).await?;
                } else {
                    self.one(line, &part[a..b]).await?;
                }
            }
            debug_assert!(line >= start);
            say(s.bytes(), s.total, self.done);
        }
    }
}

/// Ejecuta un archivo .sql y se detiene en el primer error. `say` recibe bytes leídos, bytes totales y sentencias hechas.
pub async fn run(c: &mut Conn, path: &Path, db: &str, mut say: impl FnMut(u64, u64, usize)) -> Res<Imported> {
    let mut s = Source::open(path)?;
    let e = c.engine();
    let top = &s.rest()[..s.rest().len().min(200)];
    let crlf = e == Engine::Postgres && top.windows(2).any(|w| w == b"\r\n") && String::from_utf8_lossy(top).contains("-- PostgreSQL database");
    c.log.batch = true;
    let mut r = Run { c, e, set: Charset::Utf8, db: db.into(), own: None, crlf, auto: false, group: vec![], size: 0, done: 0, notes: vec![] };
    let end = r.all(&mut s, &mut say).await;
    let mut error = end.err().map(|(line, m)| if r.stopped() { format!("La detuviste en la línea {line}.") } else { format!("Línea {line}: {m}") });
    if r.c.in_tx() {
        // Un BEGIN a medias dejaría la conexión inservible
        let _ = r.c.exec("ROLLBACK").await;
        error = error.or_else(|| Some("El archivo termina sin confirmar su última transacción (falta COMMIT), así que esa parte se deshizo.".into()));
    }
    say(if error.is_none() { s.total } else { s.bytes() }, s.total, r.done);
    let (done, notes) = (r.done, r.notes);
    c.log.batch = false;
    Ok(Imported { done, error, notes })
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Info {
    /// Motor para el que se hizo, solo si hay señales claras.
    pub engine: Option<Engine>,
    /// Base que crea o elige.
    pub creates: Option<String>,
    pub bytes: u64,
}

/// Reconoce un .sql por su principio.
pub fn info(path: &Path) -> Res<Info> {
    let s = Source::open(path)?;
    let b = &s.rest()[..s.rest().len().min(1 << 16)];
    let text = String::from_utf8_lossy(b);
    let engine = origin(&text);
    let e = engine.unwrap_or_default();
    let mut creates = None;
    for (x, y) in split::scan(e, b, &mut b";".to_vec(), s.eof && s.rest().len() == b.len(), true).0 {
        let q = String::from_utf8_lossy(&b[x..y]);
        creates = match q.strip_prefix("\\connect ").or(q.strip_prefix("\\c ")) {
            Some(n) if e == Engine::Postgres => Some(connect_to(n)),
            _ => database(e, &split::tokens(e, &opening(e, &q))),
        };
        if creates.is_some() {
            break;
        }
    }
    Ok(Info { engine, creates, bytes: s.total })
}

fn origin(text: &str) -> Option<Engine> {
    use Engine::*;
    // Primero la firma del programa que lo hizo, que está en los comentarios
    let head: String = text.lines().take(40).filter(|l| l.starts_with("--") || l.starts_with("/*")).collect::<Vec<_>>().join("\n");
    const SIGNED: [(&str, Engine); 9] = [
        ("-- MySQL dump", Mysql),
        ("-- MariaDB dump", Mysql),
        ("/*M!999999", Mysql),
        ("-- phpMyAdmin SQL Dump", Mysql),
        ("-- PostgreSQL database", Postgres),
        ("· MySQL", Mysql),
        ("· PostgreSQL", Postgres),
        ("· SQLite", Sqlite),
        ("/*!40101 SET", Mysql),
    ];
    if let Some(x) = SIGNED.iter().find(|x| head.contains(x.0)) {
        return Some(x.1);
    }
    const CLUES: [(&str, Engine); 17] = [
        ("ENGINE=", Mysql),
        ("AUTO_INCREMENT", Mysql),
        ("\nDELIMITER ", Mysql),
        ("/*!40", Mysql),
        ("SET NAMES ", Mysql),
        ("FROM STDIN;", Postgres),
        ("\n\\CONNECT ", Postgres),
        ("SET CLIENT_ENCODING", Postgres),
        ("PG_CATALOG.", Postgres),
        ("LANGUAGE PLPGSQL", Postgres),
        (" BIGSERIAL", Postgres),
        (" SERIAL PRIMARY", Postgres),
        (" JSONB", Postgres),
        ("PRAGMA FOREIGN_KEYS", Sqlite),
        (" AUTOINCREMENT", Sqlite),
        ("SQLITE_SEQUENCE", Sqlite),
        ("WITHOUT ROWID", Sqlite),
    ];
    let up = text.to_ascii_uppercase();
    let mut found: Vec<_> = CLUES.iter().filter(|x| up.contains(x.0)).map(|x| x.1).collect();
    found.dedup();
    if found.len() == 1 { found.pop() } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodings() {
        let f = std::env::temp_dir().join(format!("castorsin-{}.sql", uuid::Uuid::new_v4()));
        let is = |b: &[u8], s: &str| {
            std::fs::write(&f, b).unwrap();
            assert_eq!(read_text(&f).unwrap(), s);
        };
        // Un par sustituto a caballo entre dos lecturas de 64 KB
        let long = "a".repeat(32_759) + "😀ñ";
        for big in [false, true] {
            let b: Vec<u8> = std::iter::once(0xFEFF).chain(long.encode_utf16()).flat_map(|u| if big { u.to_be_bytes() } else { u.to_le_bytes() }).collect();
            is(&b, &long);
        }
        is("\u{feff}ñ".as_bytes(), "ñ");
        is(b"a\xf1o \x80", "año €");
        is(("é".repeat(40_000) + "x").as_bytes(), &("é".repeat(40_000) + "x"));
        is(b"", "");
        let _ = std::fs::remove_file(f);
    }

    #[test]
    fn raw_binaries() {
        // Texto UTF-8 y un binario sin escapar en la misma sentencia
        let b = b"insert into `t` values ('\xc3\xb1',_binary '\\0\xff\\'\\n',\"\xc3\xa9\")";
        assert_eq!(mysql_text(b, false), "insert into `t` values ('ñ',_binary 0x00ff270a,\"é\")");
        assert_eq!(mysql_text(b"values ('\\0\xff')", false), "values (0x00ff)");
        assert_eq!(mysql_text(b"-- it's\n values ('\xf1')", false), "-- it's\n values ('ñ')");
        assert_eq!(mysql_text(b"('\xc3\xb1')", true), "('Ã±')");
    }

    #[test]
    fn recognises() {
        let db = |e, s: &str| database(e, &split::tokens(e, &opening(e, s)));
        assert_eq!(db(Engine::Mysql, "-- x\nCREATE DATABASE /*!32312 IF NOT EXISTS*/ `mi``b` /*!40100 DEFAULT CHARACTER SET utf8 */").unwrap(), "mi`b");
        assert_eq!(db(Engine::Mysql, "/*!40000 DROP DATABASE IF EXISTS `x`*/").unwrap(), "x");
        assert_eq!(db(Engine::Mysql, "use x").unwrap(), "x");
        assert_eq!(db(Engine::Postgres, "create schema x"), None);
        assert_eq!(connect_to("-reuse-previous=on \"dbname='a b'\""), "a b");
        assert_eq!((connect_to("tienda").as_str(), connect_to("\"mi \"\"b\"").as_str(), connect_to("\"dbname=x\"").as_str()), ("tienda", "mi \"b", "x"));
        assert_eq!(origin("create table a(b serial);"), None);
        assert_eq!(origin("CREATE TABLE a (b int) ENGINE=InnoDB;"), Some(Engine::Mysql));
        assert_eq!(origin("PRAGMA foreign_keys=OFF;\nBEGIN TRANSACTION;"), Some(Engine::Sqlite));
        assert_eq!(origin("insert into t values ('usa ENGINE= y WITHOUT ROWID')"), None);
    }
}
