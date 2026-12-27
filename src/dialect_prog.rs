//! Triggers, procedimientos y funciones: segunda parte de `dialect`.
//!
//! Uso, con un `Ctx` que ya conoce las tablas:
//!   `ctx.programs(..)`      vistas, rutinas y triggers de una vez, sabiendo quién usa a quién. Se crean así: rutinas, vistas y triggers
//!   `ctx.routine(..)`       una rutina; al traducirse queda registrada (`Ctx::progs`) y otras cosas la pueden llamar
//!   `ctx.trigger(..)`       un trigger; `Done::stmts` lo crea y `Done::drop` lo quita
//!   `ctx.same_program(..)`  dice si dos definiciones del destino son la misma, salvo espacios, comentarios y forma de la cabecera
//!
//! Los servidores guardan el cuerpo tal como se escribió, así que basta con comparar sus piezas.
//! Por dentro: texto → sentencias (`S`) → `Gen` las escribe para MySQL o PostgreSQL, o las aplana para SQLite, que no tiene IF ni variables.
use super::*;
use crate::{routines::Routine, schema::Trigger};

// ---------------------------------------------------------------- sentencias

type Path = Vec<String>;

#[derive(Clone, Debug)]
enum S {
    Block(Option<String>, Vec<Decl>, Vec<S>),
    Set(Path, X),
    /// SELECT … INTO. `true`: STRICT.
    Into(Query, Vec<Path>, bool),
    If(Vec<(X, Vec<S>)>, Vec<S>),
    /// Bucle con su condición al principio (WHILE) y al final (REPEAT … UNTIL).
    Loop(Option<String>, Option<X>, Option<X>, Vec<S>),
    /// FOR i IN [REVERSE] a..b BY n
    Count { label: Option<String>, var: String, back: bool, lo: X, hi: X, step: i64, body: Vec<S> },
    Each { label: Option<String>, to: Vec<Path>, q: Query, body: Vec<S> },
    /// Salir (`false`) o pasar a la vuelta siguiente (`true`).
    Exit(bool, Option<String>, Option<X>),
    Return(Option<X>),
    Insert(Box<Insert>),
    Update(Target, Vec<(String, X)>, Option<X>),
    Delete(Target, Option<X>),
    Call(Path, Vec<X>),
    /// Error: código y mensaje.
    Raise(String, X),
    /// PERFORM de una consulta.
    Perform(Query),
    Do(X),
    Open(String),
    Fetch(String, Vec<Path>),
    Close(String),
    Nop,
}

#[derive(Clone, Debug)]
struct Target {
    schema: String,
    name: String,
    alias: String,
    /// La sentencia nombra otra vez la misma tabla.
    again: bool,
}

#[derive(Clone, Debug)]
struct Insert {
    into: Target,
    cols: Vec<String>,
    /// `None` es DEFAULT.
    rows: Vec<Vec<Option<X>>>,
    q: Option<Query>,
    on: On,
    /// RETURNING columna INTO variable.
    ret: Option<(String, Path)>,
}

#[derive(Clone, Debug)]
enum On {
    Fail,
    /// ON CONFLICT (columnas) DO NOTHING
    Skip(Vec<String>),
    /// ON CONFLICT (columnas) DO UPDATE. En MySQL, sin columnas.
    Update(Vec<String>, Vec<(String, X)>, Option<X>),
}

#[derive(Clone, Debug)]
enum Decl {
    Var(String, Ty, Option<X>),
    Cursor(String, Query),
    /// Qué hacer cuando una lectura no encuentra filas.
    Handler(Box<S>),
}

#[derive(Clone, Debug)]
enum Ty {
    Plain(String),
    /// tabla.columna%TYPE
    Like(Path),
    /// tabla%ROWTYPE
    Row(Path),
    Record,
}

struct Head {
    kind: String,
    params: Vec<(u8, String, Ty, Option<X>)>,
    ret: Option<Ty>,
    /// Lenguaje, y las demás características en minúsculas.
    lang: String,
    chars: Vec<String>,
    /// Dónde empieza el cuerpo en MySQL; en PostgreSQL, su texto.
    body: usize,
    text: String,
}

struct Trig {
    name: String,
    timing: &'static str,
    events: Vec<String>,
    of: Vec<String>,
    table: (String, String),
    when: Option<X>,
    /// Función y argumentos, en PostgreSQL.
    func: Path,
    args: Vec<String>,
}

// ---------------------------------------------------------------- lectura

impl P {
    fn path(&mut self) -> Res<Path> {
        if let Some(T::Var(v)) = self.at(0) {
            return Err(format!("usa la variable {v}"));
        }
        let mut l = vec![self.name()?];
        while self.eat(".") {
            l.push(self.name()?);
        }
        Ok(l)
    }
    fn paths(&mut self) -> Res<Vec<Path>> {
        let mut l = vec![self.path()?];
        while self.eat(",") {
            l.push(self.path()?);
        }
        Ok(l)
    }
    fn words(&mut self, l: &[&str]) -> bool {
        let y = l.iter().enumerate().all(|(i, w)| self.is_at(i, w));
        self.i += if y { l.len() } else { 0 };
        y
    }
    fn target(&mut self, bare: bool) -> Res<Target> {
        let from = self.i;
        let p = self.path()?;
        if p.len() > 2 {
            return Err(format!("usa el nombre «{}»", p.join(".")));
        }
        let name = p.last().unwrap().clone();
        let alias = if bare && !self.is("AS") { None } else { self.alias()? }.unwrap_or_else(|| name.clone());
        let end = self.finish(from);
        let mut hits = 0;
        for i in from..end {
            let hit = matches!(&self.v[i].t, T::Word(w) | T::Name(w) if w.eq_ignore_ascii_case(&name));
            hits += usize::from(hit && !matches!(self.v.get(i + 1).map(|t| &t.t), Some(T::Op(o)) if o == "."));
        }
        Ok(Target { schema: if p.len() == 2 { p[0].clone() } else { String::new() }, again: hits > 1, name, alias })
    }
    /// Posición del «;» que acaba la sentencia.
    fn finish(&self, from: usize) -> usize {
        let mut depth = 0;
        for i in from..self.v.len() {
            if let T::Op(o) = &self.v[i].t {
                match o.as_str() {
                    "(" | "[" => depth += 1,
                    ")" | "]" => depth -= 1,
                    ";" if depth == 0 => return i,
                    _ => {}
                }
            }
        }
        self.v.len()
    }
    /// Quita el INTO de una sentencia, que puede ir en varios sitios, y devuelve sus variables.
    fn into(&mut self) -> Res<Option<(Vec<Path>, bool)>> {
        let (from, end) = (self.i, self.finish(self.i));
        let mut depth = 0;
        for i in from..end {
            match &self.v[i].t {
                T::Op(o) if o == "(" => depth += 1,
                T::Op(o) if o == ")" => depth -= 1,
                T::Word(w) if depth == 0 && w.eq_ignore_ascii_case("INTO") => {
                    self.i = i + 1;
                    if self.is("OUTFILE") || self.is("DUMPFILE") {
                        return Err("escribe un archivo en el servidor".into());
                    }
                    let strict = self.e == Postgres && self.eat("STRICT");
                    let l = self.paths()?;
                    self.v.drain(i..self.i);
                    self.i = from;
                    return Ok(Some((l, strict)));
                }
                _ => {}
            }
        }
        Ok(None)
    }

    /// Tipo de una variable, un parámetro o un resultado.
    fn ty(&mut self) -> Res<Ty> {
        if self.e == Postgres {
            if self.eat("RECORD") {
                return Ok(Ty::Record);
            }
            let from = self.i;
            if let Ok(p) = self.path() {
                if self.words(&["%", "TYPE"]) {
                    return Ok(Ty::Like(p));
                }
                if self.words(&["%", "ROWTYPE"]) {
                    return Ok(Ty::Row(p));
                }
            }
            self.i = from;
            return self.kind().map(Ty::Plain);
        }
        let mut t = self.name()?.to_lowercase();
        t = match t.as_str() { "bool" | "boolean" => "tinyint(1)".into(), "dec" | "fixed" | "numeric" => "decimal".into(), "integer" => "int".into(), _ => t };
        if ["enum", "set"].contains(&t.as_str()) {
            return Err(format!("declara un {}", t.to_uppercase()));
        }
        self.eat("PRECISION");
        if self.eat("(") {
            let mut l = vec![];
            loop {
                match self.at(0) {
                    Some(T::Num(n)) => l.push(n.clone()),
                    _ => return self.odd(),
                }
                self.i += 1;
                if !self.eat(",") {
                    break;
                }
            }
            self.need(")")?;
            t += &format!("({})", l.join(","));
        }
        loop {
            if self.eat("UNSIGNED") {
                t += " unsigned";
            } else if self.eat("CHARSET") || self.words(&["CHARACTER", "SET"]) {
                let c = self.name()?;
                if !c.to_ascii_lowercase().starts_with("utf8") {
                    return Err(format!("usa el juego de caracteres {c}"));
                }
            } else if self.is("COLLATE") {
                return Err("usa COLLATE para elegir cómo se comparan los textos".into());
            } else if !self.eat("SIGNED") {
                return Ok(Ty::Plain(t));
            }
        }
    }

    fn semi(&mut self) -> Res<()> {
        if self.i == self.v.len() { Ok(()) } else { self.need(";") }
    }

    /// Sentencias hasta una de estas palabras, que no se consume.
    fn body(&mut self, end: &[&str]) -> Res<Vec<S>> {
        self.depth += 1;
        if self.depth > 30 {
            return Err("anida demasiadas partes".into());
        }
        let mut l = vec![];
        while !self.any(end) {
            if self.i == self.v.len() {
                if end.is_empty() {
                    break;
                }
                return self.odd();
            }
            l.push(self.stmt()?);
        }
        self.depth -= 1;
        Ok(l)
    }

    fn sets_of(&mut self) -> Res<Vec<(String, X)>> {
        let mut l = vec![];
        loop {
            if self.is("(") {
                return Err("cambia varias columnas a la vez, como (a, b) = (…)".into());
            }
            let c = self.path()?.pop().unwrap();
            self.need("=")?;
            if self.is("DEFAULT") {
                return Err("pone una columna en DEFAULT con UPDATE".into());
            }
            l.push((c, self.expr(0)?));
            if !self.eat(",") {
                return Ok(l);
            }
        }
    }

    fn stmt(&mut self) -> Res<S> {
        // Etiqueta
        let mut label = None;
        if self.e == Postgres && (self.eat("<<") || self.words(&["<", "<"])) {
            label = Some(self.name()?);
            if !self.eat(">>") {
                self.need(">")?;
                self.need(">")?;
            }
        } else if self.e == Mysql && self.is_at(1, ":") {
            label = Some(self.name()?);
            self.i += 1;
        }
        let s = self.stmt_of(label)?;
        self.semi()?;
        Ok(s)
    }

    /// Cierra un bucle o un bloque: END [LOOP] [etiqueta].
    fn end(&mut self, l: &[&str]) -> Res<()> {
        self.need("END")?;
        l.iter().try_for_each(|w| self.need(w))?;
        if !self.is(";") && self.i < self.v.len() {
            self.name()?;
        }
        Ok(())
    }

    fn declares(&mut self) -> Res<Vec<Decl>> {
        let mut l = vec![];
        let pg = self.e == Postgres;
        while if pg { !self.is("BEGIN") } else { self.eat("DECLARE") } {
            if self.eat("DECLARE") {
                continue; // PostgreSQL deja repetirlo
            }
            if !pg && (self.is("CONTINUE") || self.is("EXIT") || self.is("UNDO")) && self.is_at(1, "HANDLER") {
                if !self.words(&["CONTINUE", "HANDLER", "FOR", "NOT", "FOUND"]) && !(self.words(&["CONTINUE", "HANDLER", "FOR", "SQLSTATE"]) && matches!(self.at(0), Some(T::Str(s)) if s == "02000") && { self.i += 1; true }) {
                    return Err("captura errores con DECLARE … HANDLER".into());
                }
                let s = self.stmt()?;
                let one = match s { S::Block(None, d, mut b) if d.is_empty() && b.len() < 2 => b.pop().unwrap_or(S::Nop), s => s };
                if !matches!(one, S::Set(..) | S::Nop) {
                    return Err("hace más que cambiar una variable en DECLARE … HANDLER FOR NOT FOUND".into());
                }
                l.push(Decl::Handler(Box::new(one)));
                continue;
            }
            let mut names = vec![self.name()?];
            if self.eat("NO") {
                return Err("usa un cursor con opciones".into());
            }
            if self.eat("CURSOR") {
                let _ = self.eat("FOR") || self.eat("IS");
                let q = self.query()?;
                self.need(";")?;
                l.push(Decl::Cursor(names.remove(0), q));
                continue;
            }
            if self.is("CONDITION") || self.is("ALIAS") || self.is("SCROLL") || self.is("REFCURSOR") {
                return Err(format!("usa DECLARE … {}", self.here().to_uppercase()));
            }
            while !pg && self.eat(",") {
                names.push(self.name()?);
            }
            self.eat("CONSTANT");
            let t = self.ty()?;
            if self.is("NOT") || self.is("COLLATE") {
                return Err("declara una variable NOT NULL o con COLLATE".into());
            }
            let d = if self.eat("DEFAULT") || pg && (self.eat(":=") || self.eat("=")) { Some(self.expr(0)?) } else { None };
            self.need(";")?;
            l.extend(names.into_iter().map(|n| Decl::Var(n, t.clone(), d.clone())));
        }
        Ok(l)
    }

    fn if_of(&mut self, last: &[&str]) -> Res<S> {
        let mut l = vec![];
        loop {
            let c = self.expr(0)?;
            self.need("THEN")?;
            l.push((c, self.body(&["ELSEIF", "ELSIF", "ELSE", "END"])?));
            if !self.eat("ELSEIF") && !self.eat("ELSIF") {
                break;
            }
        }
        let other = if self.eat("ELSE") { self.body(&["END"])? } else { vec![] };
        self.need("END")?;
        last.iter().try_for_each(|w| self.need(w))?;
        Ok(S::If(l, other))
    }

    fn stmt_of(&mut self, label: Option<String>) -> Res<S> {
        let pg = self.e == Postgres;
        let word = if let Some(T::Word(w)) = self.at(0) { w.to_ascii_uppercase() } else { String::new() };
        // variable := valor
        let named = if self.is_at(1, ".") { 3 } else { 1 };
        if pg && (self.is_at(named, ":=") || self.is_at(named, "=")) {
            let p = self.path()?;
            self.i += 1;
            return Ok(S::Set(p, self.expr(0)?));
        }
        self.i += 1;
        Ok(match word.as_str() {
            "DECLARE" | "BEGIN" => {
                let decl = if pg && word == "BEGIN" { vec![] } else { self.declares()? };
                if pg && word == "DECLARE" {
                    self.need("BEGIN")?;
                }
                let body = self.body(&["END", "EXCEPTION"])?;
                if self.is("EXCEPTION") {
                    return Err("captura errores con EXCEPTION".into());
                }
                self.end(&[])?;
                S::Block(label, decl, body)
            }
            "SET" if !pg => {
                let mut l = vec![];
                loop {
                    if self.any(&["SESSION", "GLOBAL", "PERSIST", "NAMES", "TRANSACTION"]) {
                        return Err("cambia ajustes del servidor con SET".into());
                    }
                    let p = self.path()?;
                    if !self.eat(":=") {
                        self.need("=")?;
                    }
                    l.push(S::Set(p, self.expr(0)?));
                    if !self.eat(",") {
                        break;
                    }
                }
                if l.len() == 1 { l.remove(0) } else { S::Block(None, vec![], l) }
            }
            "SELECT" | "WITH" => {
                self.i -= 1;
                let into = self.into()?;
                let q = self.query()?;
                match into {
                    Some((to, strict)) => S::Into(q, to, strict),
                    None => S::Perform(q),
                }
            }
            "PERFORM" if pg => {
                self.v[self.i - 1].t = T::Word("SELECT".into());
                self.i -= 1;
                let q = self.query()?;
                match &q.body {
                    Body::Select(s) if s.from.is_none() && s.items.len() == 1 && s.cond.is_none() => S::Do(s.items[0].x.clone()),
                    _ => S::Perform(q),
                }
            }
            "DO" if !pg => S::Do(self.expr(0)?),
            "IF" => self.if_of(&["IF"])?,
            "CASE" => {
                let of = if self.is("WHEN") { None } else { Some(self.expr(0)?) };
                if of.as_ref().is_some_and(|x| !matches!(x, X::Path(_) | X::Str(_))) {
                    return Err("usa la sentencia CASE con un cálculo delante de WHEN".into());
                }
                let mut l = vec![];
                while self.eat("WHEN") {
                    let mut c = self.list()?;
                    self.need("THEN")?;
                    let c = match &of {
                        Some(o) => logic(false, c.into_iter().map(|x| bin("=", o.clone(), x)).collect()),
                        None if c.len() == 1 => c.remove(0),
                        _ => return self.odd(),
                    };
                    l.push((c, self.body(&["WHEN", "ELSE", "END"])?));
                }
                // Los dos motores dan un error si no se cumple ninguna
                let other = if self.eat("ELSE") { self.body(&["END"])? } else { vec![S::Raise("20000".into(), s("Case not found"))] };
                self.need("END")?;
                self.need("CASE")?;
                S::If(l, other)
            }
            "WHILE" => {
                let c = self.expr(0)?;
                self.need(if pg { "LOOP" } else { "DO" })?;
                let l = self.body(&["END"])?;
                self.end(&[if pg { "LOOP" } else { "WHILE" }])?;
                S::Loop(label, Some(c), None, l)
            }
            "LOOP" => {
                let l = self.body(&["END"])?;
                self.end(&["LOOP"])?;
                S::Loop(label, None, None, l)
            }
            "REPEAT" if !pg => {
                let l = self.body(&["UNTIL"])?;
                self.i += 1;
                let c = self.expr(0)?;
                self.end(&["REPEAT"])?;
                S::Loop(label, None, Some(c), l)
            }
            "FOR" if pg => {
                let to = self.paths()?;
                self.need("IN")?;
                if self.is("EXECUTE") {
                    return Err("ejecuta SQL que se arma sobre la marcha (EXECUTE)".into());
                }
                if self.selects(0) || self.is("(") && self.selects(1) {
                    let q = self.query()?;
                    self.need("LOOP")?;
                    let body = self.body(&["END"])?;
                    self.end(&["LOOP"])?;
                    S::Each { label, to, q, body }
                } else {
                    let back = self.eat("REVERSE");
                    let lo = self.expr(0)?;
                    if !self.eat("..") {
                        return Err("recorre un cursor con FOR".into());
                    }
                    let hi = self.expr(0)?;
                    let step = if self.eat("BY") { literal(&self.expr(0)?).filter(|n| *n > 0).ok_or("cuenta con FOR … BY un paso que no es un número fijo")? } else { 1 };
                    self.need("LOOP")?;
                    let body = self.body(&["END"])?;
                    self.end(&["LOOP"])?;
                    let [p] = &to[..] else { return self.odd() };
                    S::Count { label, var: p[0].clone(), back, lo, hi, step, body }
                }
            }
            "EXIT" | "CONTINUE" if pg => {
                let l = if self.is("WHEN") || self.is(";") { None } else { Some(self.name()?) };
                let c = if self.eat("WHEN") { Some(self.expr(0)?) } else { None };
                S::Exit(word == "CONTINUE", l, c)
            }
            "LEAVE" | "ITERATE" if self.e == Mysql => S::Exit(word == "ITERATE", Some(self.name()?), None),
            "RETURN" => {
                if self.any(&["QUERY", "NEXT"]) {
                    return Err("devuelve filas con RETURN QUERY o RETURN NEXT".into());
                }
                S::Return(if self.is(";") || self.i == self.v.len() { None } else { Some(self.expr(0)?) })
            }
            "CALL" => {
                let p = self.path()?;
                let mut l = vec![];
                if self.eat("(") && !self.eat(")") {
                    l = self.list()?;
                    self.need(")")?;
                }
                S::Call(p, l)
            }
            "SIGNAL" if self.e == Mysql => {
                self.need("SQLSTATE")?;
                self.eat("VALUE");
                let Some(T::Str(code)) = self.at(0).cloned() else { return self.odd() };
                self.i += 1;
                if ["00", "01", "02"].iter().any(|c| code.starts_with(c)) {
                    return Err(format!("lanza con SIGNAL un aviso ({code}), no un error"));
                }
                let mut msg = s("Unhandled user-defined exception condition");
                if self.eat("SET") {
                    loop {
                        let k = self.name()?.to_uppercase();
                        self.need("=")?;
                        let x = self.expr(0)?;
                        match k.as_str() {
                            "MESSAGE_TEXT" => msg = x,
                            "MYSQL_ERRNO" => {}
                            _ => return Err(format!("usa SIGNAL con {k}")),
                        }
                        if !self.eat(",") {
                            break;
                        }
                    }
                }
                S::Raise(code, msg)
            }
            "RAISE" if pg => self.raise()?,
            "INSERT" => self.insert()?,
            "UPDATE" => {
                if self.any(&["OR", "IGNORE", "LOW_PRIORITY", "ONLY"]) {
                    return Err(format!("usa UPDATE {}", self.here().to_uppercase()));
                }
                let t = self.target(false)?;
                if !self.eat("SET") {
                    return Err("cambia varias tablas con un solo UPDATE".into());
                }
                let l = self.sets_of()?;
                if self.is("FROM") {
                    return Err("usa UPDATE … FROM".into());
                }
                let c = if self.eat("WHERE") { Some(self.expr(0)?) } else { None };
                self.plain_end("UPDATE")?;
                S::Update(t, l, c)
            }
            "DELETE" => {
                if !self.eat("FROM") {
                    return Err("borra de varias tablas con un solo DELETE".into());
                }
                self.eat("ONLY");
                let t = self.target(false)?;
                if self.is("USING") {
                    return Err("usa DELETE … USING".into());
                }
                let c = if self.eat("WHERE") { Some(self.expr(0)?) } else { None };
                self.plain_end("DELETE")?;
                S::Delete(t, c)
            }
            "OPEN" => S::Open(self.name()?),
            "CLOSE" => S::Close(self.name()?),
            "FETCH" => {
                self.eat("NEXT");
                self.eat("FROM");
                let c = self.name()?;
                self.need("INTO")?;
                S::Fetch(c, self.paths()?)
            }
            "NULL" if pg => S::Nop,
            "EXECUTE" | "PREPARE" => return Err("ejecuta SQL que se arma sobre la marcha".into()),
            "COMMIT" | "ROLLBACK" | "START" | "SAVEPOINT" => return Err(format!("controla transacciones con {word}")),
            "REPLACE" => return Err("usa REPLACE INTO".into()),
            _ => {
                self.i -= 1;
                return Err(format!("usa una sentencia que no se reconoce: «{}»", self.here()));
            }
        })
    }

    fn plain_end(&self, what: &str) -> Res<()> {
        if self.any(&["RETURNING", "ORDER", "LIMIT"]) { Err(format!("usa {what} … {}", self.here().to_uppercase())) } else { Ok(()) }
    }

    fn insert(&mut self) -> Res<S> {
        if self.any(&["OR", "IGNORE", "LOW_PRIORITY", "HIGH_PRIORITY", "DELAYED"]) {
            return Err(format!("usa INSERT {}", self.here().to_uppercase()));
        }
        if !self.eat("INTO") && self.e != Mysql {
            return self.odd();
        }
        let mut into = self.target(true)?;
        let mut cols = vec![];
        if self.is("(") && !self.selects(1) {
            cols = self.names()?;
        }
        let (mut rows, mut q) = (vec![], None);
        if self.eat("SET") {
            let l = self.sets_of()?;
            rows.push(l.iter().map(|x| Some(x.1.clone())).collect());
            cols = l.into_iter().map(|x| x.0).collect();
        } else if self.eat("VALUES") || self.e == Mysql && self.eat("VALUE") {
            loop {
                self.need("(")?;
                let mut l = vec![];
                loop {
                    l.push(if self.eat("DEFAULT") { None } else { Some(self.expr(0)?) });
                    if !self.eat(",") {
                        break;
                    }
                }
                self.need(")")?;
                rows.push(l);
                if !self.eat(",") {
                    break;
                }
            }
        } else if self.selects(0) || self.is("(") {
            q = Some(self.query()?);
        } else {
            return self.odd();
        }
        let mut on = On::Fail;
        // VALUES (…) AS nueva, de MySQL
        if self.eat("AS") {
            into.alias = self.name()?;
        } else {
            into.alias = String::new();
        }
        if self.words(&["ON", "DUPLICATE", "KEY", "UPDATE"]) {
            on = On::Update(vec![], self.sets_of()?, None);
        } else if self.words(&["ON", "CONFLICT"]) {
            let cols = self.names()?;
            if !self.eat("DO") {
                return Err("usa ON CONFLICT con una condición o una restricción por su nombre".into());
            }
            on = if self.eat("NOTHING") {
                On::Skip(cols)
            } else {
                self.need("UPDATE")?;
                self.need("SET")?;
                let l = self.sets_of()?;
                On::Update(cols, l, if self.eat("WHERE") { Some(self.expr(0)?) } else { None })
            };
        }
        let mut ret = None;
        if self.eat("RETURNING") {
            let Some((to, _)) = self.into()? else { return Err("usa RETURNING sin guardar el resultado".into()) };
            let c = self.name()?;
            let [p] = &to[..] else { return Err("usa RETURNING con varias columnas".into()) };
            if !self.is(";") {
                return Err("usa RETURNING con algo que no es una sola columna".into());
            }
            ret = Some((c, p.clone()));
        }
        Ok(S::Insert(Box::new(Insert { into, cols, rows, q, on, ret })))
    }

    fn raise(&mut self) -> Res<S> {
        let level = ["DEBUG", "LOG", "INFO", "NOTICE", "WARNING", "EXCEPTION"].into_iter().find(|w| self.eat(w)).unwrap_or("EXCEPTION");
        let mut msg = None;
        let mut code = "P0001".to_string();
        if let Some(T::Str(f)) = self.at(0).cloned() {
            self.i += 1;
            let mut l = vec![];
            let mut it = f.chars().peekable();
            let mut text = String::new();
            while let Some(c) = it.next() {
                if c != '%' {
                    text.push(c);
                } else if it.peek() == Some(&'%') {
                    it.next();
                    text.push('%');
                } else {
                    self.need(",")?;
                    let x = self.expr(0)?;
                    if !text.is_empty() {
                        l.push(X::Str(std::mem::take(&mut text)));
                    }
                    // Dentro de un mensaje, un NULL sale como <NULL>
                    l.push(if matches!(x, X::Str(_) | X::Num(_)) { call("concat", vec![x]) } else { X::Case(None, vec![(X::Is(b(x.clone()), What::Null), s("<NULL>"))], Some(b(call("concat", vec![x])))) });
                }
            }
            if !text.is_empty() || l.is_empty() {
                l.push(X::Str(text));
            }
            msg = Some(if l.len() == 1 { l.remove(0) } else { concat(l) });
        } else if self.is(";") {
            return Err("vuelve a lanzar un error capturado con RAISE".into());
        }
        if self.eat("USING") {
            loop {
                let k = self.name()?.to_uppercase();
                if !self.eat("=") {
                    self.need(":=")?;
                }
                let x = self.expr(0)?;
                match (k.as_str(), x) {
                    ("MESSAGE", x) => msg = Some(x),
                    ("HINT" | "DETAIL", _) => {}
                    ("ERRCODE", X::Str(c)) => {
                        code = match c.as_str() { "check_violation" => "23514".into(), "unique_violation" => "23505".into(), "foreign_key_violation" => "23503".into(), "not_null_violation" => "23502".into(), "raise_exception" => "P0001".into(), "integrity_constraint_violation" => "23000".into(), _ => c };
                    }
                    _ => return Err(format!("usa RAISE con {k}")),
                }
                if !self.eat(",") {
                    break;
                }
            }
        }
        if level != "EXCEPTION" {
            return Ok(S::Nop); // solo un aviso en pantalla
        }
        if code.len() != 5 || !code.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()) {
            return Err(format!("lanza un error con el código «{code}»"));
        }
        Ok(S::Raise(code, msg.ok_or("lanza un error sin mensaje")?))
    }

    /// Cabecera de CREATE FUNCTION o CREATE PROCEDURE.
    fn head(&mut self) -> Res<Head> {
        let pg = self.e == Postgres;
        self.need("CREATE")?;
        self.words(&["OR", "REPLACE"]);
        if self.eat("DEFINER") {
            while !self.any(&["FUNCTION", "PROCEDURE"]) && self.i < self.v.len() {
                self.i += 1;
            }
        }
        let kind = if self.eat("FUNCTION") { "function" } else if self.eat("PROCEDURE") { "procedure" } else { return self.odd() };
        self.words(&["IF", "NOT", "EXISTS"]);
        self.path()?;
        self.need("(")?;
        let mut params = vec![];
        while !self.eat(")") {
            let mode = if self.words(&["IN", "OUT"]) || self.eat("INOUT") { 2 } else if self.eat("OUT") { 1 } else { self.eat("IN"); 0 };
            if self.is("VARIADIC") {
                return Err("tiene un parámetro VARIADIC".into());
            }
            // En PostgreSQL el nombre se puede omitir
            const LEAD: &str = " int integer bigint smallint numeric decimal real double boolean bool text varchar character char date time timestamp timestamptz uuid json jsonb bytea interval ";
            let bare = pg && matches!(self.at(0), Some(T::Word(w)) if LEAD.contains(&format!(" {} ", w.to_lowercase()))) && [",", ")", "(", "[", "DEFAULT", "=", "PRECISION", "VARYING", "WITH", "WITHOUT"].iter().any(|w| self.is_at(1, w));
            let name = if bare { format!("p{}", params.len() + 1) } else { self.name()? };
            let t = self.ty()?;
            let d = if self.eat("DEFAULT") || self.eat("=") { Some(self.expr(0)?) } else { None };
            params.push((mode, name, t, d));
            if !self.eat(",") && !self.is(")") {
                return self.odd();
            }
        }
        let mut h = Head { kind: kind.into(), params, ret: None, lang: if pg { "sql" } else { "" }.into(), chars: vec![], body: 0, text: String::new() };
        if self.eat("RETURNS") {
            if self.any(&["TABLE", "SETOF"]) {
                return Err("devuelve un conjunto de filas".into());
            }
            h.ret = Some(self.ty()?);
        }
        loop {
            let from = self.i;
            if pg && self.eat("AS") {
                let Some(T::Str(b)) = self.at(0).cloned() else { return self.odd() };
                self.i += 1;
                h.text = b;
                if self.is(",") {
                    return Err("está escrita en C".into());
                }
                continue;
            } else if pg && self.eat("LANGUAGE") {
                h.lang = if let Some(T::Str(s)) = self.at(0).cloned() { self.i += 1; s.to_lowercase() } else { self.name()?.to_lowercase() };
                continue;
            } else if pg && self.eat("SET") {
                let k = self.name()?;
                let _ = self.eat("TO") || self.eat("=");
                while !self.any(&["AS", "LANGUAGE", "SET", "COST"]) && self.i < self.v.len() {
                    self.i += 1;
                }
                if k != "search_path" {
                    return Err(format!("cambia el ajuste {k} mientras se ejecuta"));
                }
            } else if self.eat("COMMENT") || pg && (self.eat("COST") || self.eat("ROWS") || self.eat("PARALLEL")) {
                self.i += 1;
                if pg {
                    continue;
                }
            } else if !(self.eat("DETERMINISTIC") || self.words(&["NOT", "DETERMINISTIC"]) || self.words(&["CONTAINS", "SQL"]) || self.words(&["NO", "SQL"]) || self.words(&["READS", "SQL", "DATA"]) || self.words(&["MODIFIES", "SQL", "DATA"]) || self.words(&["LANGUAGE", "SQL"]) || self.words(&["SQL", "SECURITY", "DEFINER"]) || self.words(&["SQL", "SECURITY", "INVOKER"])
                || pg && (self.eat("IMMUTABLE") || self.eat("STABLE") || self.eat("VOLATILE") || self.eat("STRICT") || self.eat("LEAKPROOF") || self.words(&["SECURITY", "DEFINER"]) || self.words(&["SECURITY", "INVOKER"]) || self.words(&["RETURNS", "NULL", "ON", "NULL", "INPUT"]) || self.words(&["CALLED", "ON", "NULL", "INPUT"])))
            {
                break;
            }
            let w = self.v[from..self.i].iter().map(|t| match &t.t { T::Word(w) => w.to_lowercase(), T::Name(w) | T::Str(w) => w.clone(), t => format!("{t:?}") }).collect::<Vec<_>>().join(" ");
            // Lo que ya es así si no se dice
            if !["not deterministic", "contains sql", "language sql", "sql security definer", "volatile", "security invoker", "called on null input"].contains(&w.as_str()) {
                h.chars.push(if w == "returns null on null input" { "strict".into() } else { w });
            }
        }
        h.chars.sort();
        h.body = self.i;
        if pg && (self.is("BEGIN") || self.is("RETURN")) {
            return Err("tiene el cuerpo escrito con BEGIN ATOMIC o RETURN en vez de entre comillas".into());
        }
        Ok(h)
    }

    /// Cabecera de CREATE TRIGGER.
    fn trig(&mut self) -> Res<Trig> {
        self.need("CREATE")?;
        self.words(&["OR", "REPLACE"]);
        if self.eat("CONSTRAINT") {
            return Err("es un CONSTRAINT TRIGGER, que se puede aplazar al final de la transacción".into());
        }
        if self.eat("DEFINER") {
            while !self.is("TRIGGER") && self.i < self.v.len() {
                self.i += 1;
            }
        }
        let _ = self.eat("TEMP") || self.eat("TEMPORARY");
        self.need("TRIGGER")?;
        self.words(&["IF", "NOT", "EXISTS"]);
        let name = self.path()?.pop().unwrap();
        let timing = if self.eat("AFTER") { "AFTER" } else if self.words(&["INSTEAD", "OF"]) { "INSTEAD OF" } else { self.eat("BEFORE"); "BEFORE" };
        let mut t = Trig { name, timing, events: vec![], of: vec![], table: Default::default(), when: None, func: vec![], args: vec![] };
        loop {
            let e = self.name()?.to_uppercase();
            if e == "TRUNCATE" {
                return Err("se activa con TRUNCATE".into());
            }
            if e == "UPDATE" && self.eat("OF") {
                t.of.push(self.name()?);
                while self.eat(",") {
                    t.of.push(self.name()?);
                }
            }
            t.events.push(e);
            if !self.eat("OR") {
                break;
            }
        }
        self.need("ON")?;
        let mut p = self.path()?;
        t.table.1 = p.pop().unwrap();
        t.table.0 = p.pop().unwrap_or_default();
        if self.is("REFERENCING") {
            return Err("lee las filas de toda la sentencia con REFERENCING".into());
        }
        if self.eat("FOR") {
            self.eat("EACH");
            if self.eat("STATEMENT") {
                return Err("se activa una vez por sentencia y no por fila".into());
            }
            self.need("ROW")?;
        } else if self.e == Postgres {
            return Err("se activa una vez por sentencia y no por fila".into());
        }
        if self.e == Mysql && (self.eat("FOLLOWS") || self.eat("PRECEDES")) {
            self.name()?;
        }
        if self.eat("WHEN") {
            t.when = Some(self.expr(0)?);
        }
        if self.e == Postgres {
            self.need("EXECUTE")?;
            if !self.eat("FUNCTION") {
                self.need("PROCEDURE")?;
            }
            t.func = self.path()?;
            self.need("(")?;
            while !self.eat(")") {
                match self.at(0).cloned() {
                    Some(T::Str(s)) => t.args.push(s),
                    _ => return self.odd(),
                }
                self.i += 1;
                self.eat(",");
            }
        }
        Ok(t)
    }

    /// Cuerpo de un trigger de SQLite.
    fn lite(&mut self) -> Res<Vec<S>> {
        self.need("BEGIN")?;
        if (self.i..self.v.len()).any(|i| is_name(self.v.get(i), "raise") && is_op(self.v.get(i + 1), "(") && is_name(self.v.get(i + 2), "ignore")) {
            return Err("usa RAISE(IGNORE), que solo existe en SQLite".into());
        }
        let mut out = vec![];
        while !self.eat("END") {
            let s = self.stmt()?;
            let S::Perform(q) = s else {
                out.push(s);
                continue;
            };
            let bad = "usa un SELECT que no sirve para lanzar un error";
            let Body::Select(q) = q.body else { return Err(bad.into()) };
            let raise = |x: &X| match x {
                X::Call(c) if c.name == "raise" => match (&c.args[0], c.args.get(1)) {
                    (X::Path(p), Some(m)) if p[0].eq_ignore_ascii_case("ABORT") => Ok(vec![S::Raise("45000".into(), m.clone())]),
                    (X::Path(p), _) => Err(format!("usa RAISE({}), que solo existe en SQLite", p[0].to_uppercase())),
                    _ => Err(bad.into()),
                },
                X::Null => Ok(vec![S::Nop]),
                _ => Err(bad.to_string()),
            };
            let [i] = &q.items[..] else { return Err(bad.into()) };
            if !q.group.is_empty() || q.having.is_some() {
                return Err(bad.into());
            }
            let mut l = match &i.x {
                X::Case(None, l, o) if q.from.is_none() => vec![S::If(l.iter().map(|(c, v)| Ok((c.clone(), raise(v)?))).collect::<Res<_>>()?, o.as_ref().map(|x| raise(x)).transpose()?.unwrap_or_default())],
                x => raise(x)?,
            };
            if q.from.is_some() {
                // Basta con que haya una fila
                let one = Select { items: vec![Item { x: n(1), alias: None, text: "1".into() }], ..*q };
                l = vec![S::If(vec![(X::Exists(Box::new(plain(Body::Select(Box::new(one))))), l)], vec![])];
            } else if let Some(c) = q.cond {
                l = vec![S::If(vec![(c, l)], vec![])];
            }
            out.extend(l);
        }
        self.eat(";");
        if self.i < self.v.len() { self.odd() } else { Ok(out) }
    }
}

/// Condición con lo que ya se sabe sin ejecutarla: en cada copia de un trigger, TG_OP es fijo.
fn settle(x: X) -> X {
    match x {
        X::Bin(o, a, c) => match (settle(*a), settle(*c), o.as_str()) {
            (X::Str(a), X::Str(c), "=") => X::Bool(a == c),
            (X::Str(a), X::Str(c), "<>") => X::Bool(a != c),
            (a, c, _) => X::Bin(o, b(a), b(c)),
        },
        X::In(a, l) => match *a {
            X::Str(a) if l.iter().all(|x| matches!(x, X::Str(_))) => X::Bool(l.contains(&X::Str(a))),
            a => X::In(b(a), l),
        },
        X::Not(a) => match settle(*a) { X::Bool(v) => X::Bool(!v), a => not(a) },
        X::Logic(and, l) => {
            let mut out = vec![];
            for x in l {
                match settle(x) {
                    X::Bool(v) if v == and => {}
                    X::Bool(v) => return X::Bool(v),
                    x => out.push(x),
                }
            }
            match out.len() { 0 => X::Bool(and), 1 => out.remove(0), _ => logic(and, out) }
        }
        x => x,
    }
}

fn settled(l: Vec<S>) -> Vec<S> {
    let mut out = vec![];
    for x in l {
        match x {
            S::If(l, other) => {
                let (mut keep, mut rest) = (vec![], Some(other));
                for (c, body) in l {
                    match settle(c) {
                        X::Bool(false) => {}
                        X::Bool(true) => {
                            rest = Some(body);
                            break;
                        }
                        c => keep.push((c, settled(body))),
                    }
                }
                let rest = settled(rest.take().unwrap_or_default());
                if keep.is_empty() { out.extend(rest) } else { out.push(S::If(keep, rest)) }
            }
            S::Block(n, d, b) => out.push(S::Block(n, d, settled(b))),
            S::Loop(n, c, u, b) => out.push(S::Loop(n, c, u, settled(b))),
            S::Each { label, to, q, body } => out.push(S::Each { label, to, q, body: settled(body) }),
            S::Count { label, var, back, lo, hi, step, body } => out.push(S::Count { label, var, back, lo, hi, step, body: settled(body) }),
            x => out.push(x),
        }
        if matches!(out.last(), Some(S::Return(_))) {
            break;
        }
    }
    out
}

/// Todos los caminos acaban en RETURN o en un error.
fn returns(l: &[S]) -> bool {
    match l.last() {
        Some(S::Return(_) | S::Raise(..)) => true,
        Some(S::Block(None, _, b)) => returns(b),
        Some(S::If(l, o)) => !o.is_empty() && returns(o) && l.iter().all(|x| returns(&x.1)),
        _ => false,
    }
}

/// La consulta da siempre una fila, ni más ni menos.
fn single(q: &Query) -> bool {
    let Body::Select(s) = &q.body else { return false };
    q.limit.is_none() && q.offset.is_none() && s.group.is_empty() && s.having.is_none() && (s.from.is_none() && s.cond.is_none() || s.items.iter().any(|i| has_agg(&i.x)))
}

fn has_query(x: &X) -> bool {
    let mut hit = false;
    walk(x, &mut |x| {
        hit |= matches!(x, X::Sub(_) | X::Exists(_) | X::InQ(..));
        !hit
    });
    hit
}

// ---------------------------------------------------------------- escritura

#[derive(Clone, Debug)]
pub struct Par {
    pub name: String,
    /// 0 IN, 1 OUT, 2 INOUT.
    mode: u8,
    s: Kind,
    t: Kind,
    default: Option<X>,
}

/// Procedimiento o función que se puede llamar desde otra cosa traducida.
#[derive(Clone, Debug)]
pub struct Prog {
    pub kind: String,
    pub from: (String, String),
    pub to: (String, String),
    params: Vec<Par>,
    ret: Option<(Kind, Kind)>,
    writes: Vec<(String, String)>,
}

impl Ctx {
    fn prog(&self, name: &str, args: usize) -> Res<Option<&Prog>> {
        let (d, f) = name.trim_end_matches('*').rsplit_once('.').unwrap_or(("", name.trim_end_matches('*')));
        let home = |p: &Prog| d.is_empty() || p.from.0 == d || self.from == Mysql && d.eq_ignore_ascii_case(&self.dbs.0);
        let fits = |p: &Prog| args <= p.params.len() && p.params[args..].iter().all(|x| x.default.is_some());
        let l: Vec<&Prog> = self.progs.iter().filter(|p| eq(self.from, &p.from.1, f) && home(p) && fits(p)).collect();
        if l.len() > 1 { Err(format!("llama a {f}(), y hay varias con ese nombre")) } else { Ok(l.first().copied()) }
    }
}

impl Tr<'_> {
    /// Llamada a una función del usuario que ya está traducida.
    pub(super) fn own_call(&mut self, c: &Call) -> Res<Option<E>> {
        let Some(p) = self.c.prog(&c.name, c.args.len())?.cloned() else { return Ok(None) };
        let name = c.name.trim_end_matches('*').to_string();
        if c.star || c.distinct || !c.order.is_empty() || c.filter.is_some() || c.over.is_some() {
            return Err(format!("usa {name}() como si resumiera varias filas"));
        }
        let Some((rs, rt)) = p.ret.clone().filter(|_| p.kind == "function") else { return Err(format!("usa {name}() como un valor, y no devuelve ninguno")) };
        let mut args = vec![];
        for (i, par) in p.params.iter().enumerate() {
            let v = match (c.args.get(i), &par.default) { (Some(x), _) => self.x(x)?, (None, Some(d)) => self.x(d)?, _ => unreachable!() };
            args.push(self.put_in(v, &par.s, &par.t, true)?);
        }
        self.uses.push(p.from.clone());
        let (ci, tci) = (self.from == Mysql, self.to == Mysql);
        Ok(Some(E { ci, tci, frac: None, ..e(call(&format!("={}", sql_name(self.to, &p.to.0, &p.to.1)), args), Some(rs), Some(rt)) }))
    }

    /// Valor listo para guardarse en una variable, un campo o un parámetro.
    fn put_in(&mut self, v: E, s: &Kind, t: &Kind, exact: bool) -> R {
        let (want, have) = (cl(&Some(s.clone())), cl(&v.s));
        // Un verdadero/falso de MySQL es un número pequeño que puede guardar un 5
        if self.from == Mysql && *s == Kind::Bool && have == C::Num && !matches!(literal(&v.x), Some(0 | 1)) && !truth(&v.x) {
            return Err("guarda un número cualquiera en una variable o columna de verdadero/falso (TINYINT(1))".into());
        }
        let kind = v.t.clone();
        let loose = self.from != Sqlite;
        let x = match (have, want) {
            (C::Num | C::Bool, C::Text) if loose => self.text(&v)?,
            (C::Date | C::Uuid, C::Text) if loose => self.text(&v)?,
            (C::Moment | C::Zoned, C::Date) if loose => self.day(&v),
            (C::Date, C::Moment) if loose => self.moment(&v),
            _ => {
                if self.to == Sqlite && matches!(s, Kind::Int(_)) && have == C::Num && !is_int(&v.s) {
                    return Err("guarda un número con decimales en uno entero, que SQLite no redondea".into());
                }
                if let (Sqlite, Kind::Dec(Some((_, d))), Some(k)) = (self.to, s, scale(&v.s)) {
                    if k > *d {
                        return Err("guarda un número con más decimales de los que caben, y SQLite no lo redondea".into());
                    }
                }
                self.store(v, s, t)?
            }
        };
        // PostgreSQL elige la función por el tipo exacto de cada valor
        let far = |a: &Option<Kind>| match (a, t) { (Some(Kind::Int(a)), Kind::Int(c)) => a > c, (a, t) => cl(a) == C::Num && a.as_ref() != Some(t) };
        Ok(if exact && self.to == Postgres && far(&kind) { cast(x, &bare(&translate::render(Postgres, t, None))) } else { x })
    }
}

/// Tipo sin longitud, como lo guarda PostgreSQL en los parámetros.
fn bare(t: &str) -> String {
    t.split('(').next().unwrap().trim().into()
}

#[derive(Clone, Copy, PartialEq)]
enum What0 {
    Trigger,
    Function,
    Procedure,
}

/// Filas que se guardan en una variable: su nombre y columnas.
struct Rec {
    name: String,
    of: Option<Path>,
    known: Option<Vec<String>>,
}

struct Label {
    from: Option<String>,
    out: String,
    looped: bool,
    used: bool,
}

struct Gen<'a> {
    c: &'a mut Ctx,
    to: Engine,
    what: What0,
    /// En un trigger: momento, suceso y tabla del destino.
    timing: &'static str,
    event: String,
    table: (String, String),
    home: String,
    ret: Option<(Kind, Kind)>,
    notes: Vec<String>,
    uses: Vec<(String, String)>,
    writes: Vec<(String, String)>,
    labels: Vec<Label>,
    /// Variables que hay que declarar al principio de cada bloque abierto.
    decl: Vec<Vec<String>>,
    recs: Vec<Rec>,
    cursors: Vec<(String, Query, String)>,
    handler: Vec<S>,
    /// Lleva la cuenta de FOUND.
    found: bool,
    /// Hace falta saber si una lectura encontró filas, en MySQL.
    hand: bool,
    /// Lo que se calcula solo se mira, no se guarda.
    look: bool,
    /// Tipo exacto de lo que devuelve, si PostgreSQL no lo recuerda.
    ret_ty: Option<String>,
    /// Parámetros de PostgreSQL que no recuerdan sus decimales.
    loose: Vec<(String, String)>,
    leaves: bool,
    reads: bool,
    impure: bool,
    serial: usize,
    // Solo para SQLite
    guard: Vec<(String, bool, usize)>,
    dirty: Vec<(String, bool, usize)>,
    stop: bool,
    flat: Vec<String>,
}

const AGAIN: &str = "vuelve a leer unas tablas que acaba de cambiar, y en SQLite no se puede guardar antes el resultado en una variable";

impl<'a> Gen<'a> {
    fn new(c: &'a mut Ctx, what: What0) -> Gen<'a> {
        let to = c.to;
        Gen { c, to, what, timing: "", event: String::new(), table: Default::default(), home: String::new(), ret: None, notes: vec![], uses: vec![], writes: vec![], labels: vec![], decl: vec![], recs: vec![], cursors: vec![], handler: vec![], found: false, hand: false, look: false, ret_ty: None, loose: vec![], leaves: false, reads: false, impure: false, serial: 0, guard: vec![], dirty: vec![], stop: false, flat: vec![] }
    }
    fn note(&mut self, s: &str) {
        if !self.notes.iter().any(|x| x == s) {
            self.notes.push(s.into());
        }
    }
    fn tr<A>(&mut self, f: impl FnOnce(&mut Tr<'_>) -> Res<A>) -> Res<A> {
        let mut t = self.c.tr();
        t.store = Some(!self.look && t.c.halts());
        let r = f(&mut t)?;
        let (notes, uses) = (t.notes, t.uses);
        self.impure |= !uses.is_empty() || notes.iter().any(|n| n == NOW);
        notes.iter().for_each(|x| self.note(x));
        uses.iter().for_each(|u| self.inherit(u));
        Ok(r)
    }
    /// Usar una rutina es también cambiar lo que ella cambia.
    fn inherit(&mut self, u: &(String, String)) {
        self.uses.push(u.clone());
        for w in self.c.progs.iter().filter(|p| p.from == *u).flat_map(|p| p.writes.clone()).collect::<Vec<_>>() {
            if !self.writes.contains(&w) {
                self.writes.push(w);
            }
        }
    }
    fn show(&self, x: &X) -> String {
        show(self.to, x)
    }
    fn cond(&mut self, x: &X) -> Res<String> {
        if let X::Raw(x) = x {
            return Ok(x.clone());
        }
        self.reads |= has_query(x);
        self.look = true;
        let x = self.tr(|t| {
            let v = t.x(x)?;
            t.cond(v)
        });
        self.look = false;
        Ok(self.show(&x?))
    }
    fn own(&mut self, k: &str) -> String {
        self.serial += 1;
        format!("_{k}{}", self.serial)
    }
    fn q(&self, n: &str) -> String {
        ident(self.to, n)
    }

    /// Tipo de una variable en los dos lados y cómo se escribe.
    fn ty(&mut self, t: &Ty) -> Res<(Kind, String, Kind)> {
        let s = match t {
            Ty::Plain(t) => {
                let k = translate::parse(self.c.from, t, &self.c.enums.0);
                if matches!(k, Kind::Other | Kind::Interval | Kind::Json | Kind::Bytes) || t.ends_with("[]") {
                    return Err(format!("usa el tipo {}", t.to_uppercase()));
                }
                if self.c.from == Mysql && t.contains("unsigned") {
                    self.note("PostgreSQL no tiene UNSIGNED: no da error si una variable o un parámetro queda negativo.");
                }
                if self.c.from == Mysql && matches!(k, Kind::DateTime | Kind::Zoned) && self.to == Postgres {
                    // DATETIME a secas no guarda decimales de segundo
                    let d = t.split_once('(').map_or("0", |x| x.1.trim_end_matches(')'));
                    let r = format!("timestamp({d}){}", if k == Kind::Zoned { " with time zone" } else { "" });
                    return Ok((k.clone(), r, k));
                }
                k
            }
            Ty::Like(p) => {
                let (d, name, col) = match &p[..] { [t, c] => ("", t, c), [d, t, c] => (&d[..], t, c), _ => return Err(format!("usa {}%TYPE", p.join("."))) };
                let t = self.tr(|t| Ok(t.table_of(d, name)?.cols.clone()))?;
                t.iter().find(|c| c.name == *col).and_then(|c| c.s.clone()).ok_or_else(|| format!("usa {}%TYPE, que no es una columna conocida de los dos lados", p.join(".")))?
            }
            _ => return Err("usa una fila entera donde va un valor".into()),
        };
        let r = translate::render(self.to, &s, None);
        let k = translate::parse(self.to, &r, &Enums::new());
        Ok((s, r, k))
    }

    /// Añade una variable y devuelve su nombre en el destino.
    fn var(&mut self, name: &str, s: Kind, t: Kind) -> Res<String> {
        if self.c.vars.iter().any(|v| v.name.eq_ignore_ascii_case(name)) {
            return Err(format!("declara dos veces «{name}»"));
        }
        if self.to == Postgres && name.len() > 63 {
            return Err(format!("el nombre «{name}» es demasiado largo para PostgreSQL"));
        }
        let out = self.q(name);
        self.c.var(name, &out, s, t);
        Ok(out)
    }
    fn declare(&mut self, name: &str, ty: &str, default: Option<String>) {
        let d = default.map(|d| format!(" DEFAULT {d}")).unwrap_or_default();
        let line = format!("{}{name} {ty}{d};", if self.to == Mysql { "DECLARE " } else { "" });
        self.decl.last_mut().unwrap().push(line);
    }

    fn find_var(&self, p: &Path) -> Res<(String, Kind, Kind)> {
        let bad = || format!("guarda un valor en «{}», que no es una variable conocida", p.join("."));
        if let [v] = &p[..] {
            return self.c.vars.iter().find(|x| eq(self.c.from, &x.name, v)).map(|v| (v.to.clone(), v.s.clone(), v.t.clone())).ok_or_else(bad);
        }
        let [r, f] = &p[..] else { return Err(bad()) };
        if r.eq_ignore_ascii_case("old") {
            return Err("cambia OLD".into());
        }
        let row = self.c.rows.iter().find(|x| x.0.eq_ignore_ascii_case(r)).ok_or_else(bad)?;
        let c = row.2.iter().find(|c| eq(self.c.from, &c.name, f)).ok_or_else(bad)?;
        if r.eq_ignore_ascii_case("new") {
            if self.timing != "BEFORE" {
                return Err(format!("cambia NEW.{f} en un trigger que no es BEFORE"));
            }
            if self.to == Sqlite {
                return Err(format!("cambia NEW.{f} antes de guardar la fila, y SQLite no lo permite"));
            }
        }
        let out = if row.1.is_empty() { self.q(&c.to) } else { format!("{}.{}", row.1, self.q(&c.to)) };
        Ok((out, c.s.clone().ok_or_else(bad)?, c.t.clone().ok_or_else(bad)?))
    }

    /// Valor de una expresión para guardarlo en `p`.
    fn value(&mut self, x: &X, (out, s, t): &(String, Kind, Kind)) -> Res<String> {
        self.reads |= has_query(x);
        let x = self.tr(|tr| {
            let v = tr.x(x)?;
            tr.put_in(v, s, t, false)
        })?;
        Ok(match self.loose.iter().find(|l| l.0 == *out) {
            Some((_, ty)) if x != X::Null => format!("({})::{ty}", self.show(&x)),
            _ => self.show(&x),
        })
    }

    fn assign(&self, to: &str, v: &str) -> String {
        if self.to == Mysql { format!("SET {to} = {v};") } else { format!("{to} := {v};") }
    }

    // ------------------------------------------------ MySQL y PostgreSQL

    fn code(&mut self, l: &[S], ind: usize) -> Res<String> {
        let mut o = String::new();
        for s in l {
            for line in self.one(s, ind)? {
                o += &format!("{}{line}\n", "  ".repeat(ind));
            }
        }
        if o.is_empty() {
            o = format!("{}{}\n", "  ".repeat(ind), if self.to == Mysql { "DO 0;" } else { "NULL;" });
        }
        Ok(o)
    }

    /// Bloque con sus variables. `top`: el del programa entero, que ya tiene abiertas sus declaraciones.
    fn block(&mut self, decl: &[Decl], body: &[S], ind: usize) -> Res<String> {
        let (vars, recs, curs, hands) = (self.c.vars.len(), self.recs.len(), self.cursors.len(), self.handler.len());
        let rows = self.c.rows.len();
        self.decl.push(vec![]);
        let mut late = vec![];
        for d in decl {
            match d {
                Decl::Var(name, Ty::Row(p), None) => self.recs.push(Rec { name: name.clone(), of: Some(p.clone()), known: None }),
                Decl::Var(name, Ty::Record, None) => self.recs.push(Rec { name: name.clone(), of: None, known: None }),
                Decl::Var(name, t, d) => {
                    let (s, r, k) = self.ty(t)?;
                    let v = d.as_ref().map(|x| self.value(x, &(String::new(), s.clone(), k.clone()))).transpose()?;
                    let out = self.var(name, s, k)?;
                    self.declare(&out, &r, v);
                }
                Decl::Cursor(name, q) => {
                    let out = self.q(name);
                    let names: Vec<String> = (1..=self.width(q)?).map(|i| format!("c{i}")).collect();
                    self.reads = true;
                    let sql = self.tr(|t| t.query(q, Some(&names), false, None))?.0;
                    let sql = show_query(self.to, &sql);
                    late.push(if self.to == Mysql { format!("DECLARE {out} CURSOR FOR {sql};") } else { format!("{out} CURSOR FOR {sql};") });
                    self.cursors.push((name.clone(), q.clone(), out));
                }
                Decl::Handler(h) => self.handler.push((**h).clone()),
            }
        }
        let code = self.code(body, ind + 1)?;
        self.c.vars.truncate(vars);
        self.c.rows.truncate(rows);
        self.recs.truncate(recs);
        self.cursors.truncate(curs);
        self.handler.truncate(hands);
        let mut l = self.decl.pop().unwrap();
        l.extend(late);
        if self.decl.is_empty() && self.to == Mysql && (self.found || self.hand) {
            l.insert(0, "DECLARE _found BOOLEAN DEFAULT FALSE;".into());
            l.push("DECLARE CONTINUE HANDLER FOR NOT FOUND SET _found = FALSE;".into());
        }
        let pad = "  ".repeat(ind);
        let decl: String = l.iter().map(|d| format!("{pad}  {d}\n")).collect();
        Ok(match self.to {
            Mysql => format!("BEGIN\n{decl}{code}{pad}END"),
            _ => format!("{}BEGIN\n{code}{pad}END", if decl.is_empty() { String::new() } else { format!("DECLARE\n{decl}{pad}") }),
        })
    }

    /// Cuántas columnas da una consulta.
    fn width(&mut self, q: &Query) -> Res<usize> {
        let mut t = self.c.tr();
        Ok(t.query(q, None, false, None)?.1.len())
    }

    /// Destinos de una lectura. Una variable de fila recibe todas las columnas.
    fn places(&mut self, to: &[Path], cols: &[Col]) -> Res<Vec<(String, Kind, Kind)>> {
        if let [p] = to {
            if let ([name], true) = (&p[..], p.len() == 1 && self.recs.iter().any(|r| r.name == p[0])) {
                return self.record(name, cols);
            }
        }
        if to.len() != cols.len() {
            return Err("guarda una lectura en un número distinto de variables".into());
        }
        to.iter().map(|p| self.find_var(p)).collect()
    }

    fn record(&mut self, name: &str, cols: &[Col]) -> Res<Vec<(String, Kind, Kind)>> {
        let i = self.recs.iter().position(|r| r.name == name).unwrap();
        let mut cols = cols.to_vec();
        if let Some(p) = &self.recs[i].of {
            let (d, t) = if p.len() == 2 { (p[0].clone(), p[1].clone()) } else { (String::new(), p[0].clone()) };
            let own = self.tr(|x| Ok(x.table_of(&d, &t)?.cols.clone()))?;
            if own.len() != cols.len() {
                return Err(format!("guarda en «{name}» una fila con otras columnas"));
            }
            cols = own;
        }
        let names: Vec<String> = cols.iter().map(|c| c.name.clone()).collect();
        match &self.recs[i].known {
            Some(l) if *l == names => {}
            Some(_) => return Err(format!("usa «{name}» para filas con distintas columnas")),
            None => {
                self.recs[i].known = Some(names);
                let row = self.columns(name, &cols)?;
                // Se declara fuera, porque vive tanto como el bloque: basta con el de ahora si nadie más lo usa después
                self.c.rows.push((name.into(), String::new(), row));
            }
        }
        let row = self.c.rows.iter().rev().find(|r| r.0 == name).ok_or_else(|| format!("usa «{name}» fuera del bloque que la llena"))?.2.clone();
        Ok(row.iter().map(|c| (self.q(&c.to), c.s.clone().unwrap(), c.t.clone().unwrap())).collect())
    }

    /// Declara una variable por cada columna de una fila.
    fn columns(&mut self, name: &str, cols: &[Col]) -> Res<Vec<Col>> {
        let mut out = vec![];
        for c in cols {
            let s = c.s.clone().ok_or("guarda en una variable de fila un NULL sin tipo")?;
            if matches!(s, Kind::Other | Kind::Interval | Kind::Json | Kind::Bytes) {
                return Err(format!("guarda en una variable de fila {}", word(cl(&c.s))));
            }
            let s = if let Kind::Enum(_) = s { Kind::Text } else { s };
            let r = translate::render(self.to, &s, None);
            let to = format!("{name}_{}", c.name);
            if self.c.vars.iter().any(|v| v.name.eq_ignore_ascii_case(&to)) || to.chars().count() > 64 {
                return Err(format!("no se puede dar nombre a la variable «{to}»"));
            }
            let q = self.q(&to);
            self.declare(&q, &r, None);
            out.push(Col { name: c.name.clone(), to, t: Some(translate::parse(self.to, &r, &Enums::new())), s: Some(s), null: true, ci: c.ci, tci: self.to == Mysql, frac: None, ..Default::default() });
        }
        Ok(out)
    }

    /// Una consulta cuyas columnas van a parar a variables.
    fn read(&mut self, q: &Query, to: &[Path]) -> Res<(Query, Vec<(String, Kind, Kind)>)> {
        self.reads |= !matches!(&q.body, Body::Select(s) if s.from.is_none());
        let (mut r, cols) = self.tr(|t| t.query(q, None, false, None))?;
        let l = self.places(to, &cols)?;
        for (i, ((_, s, t), c)) in l.iter().zip(&cols).enumerate() {
            let mut bad = None;
            let v = std::cell::RefCell::new(&mut bad);
            let me = std::cell::RefCell::new(&mut *self);
            patch(&mut r, i, &|x| {
                let v0 = E { x, s: c.s.clone(), t: c.t.clone(), nn: !c.null, ci: c.ci, tci: c.tci, frac: c.frac, div: false, lit: None };
                let r = me.borrow_mut().tr(|tr| tr.put_in(v0, s, t, false));
                r.unwrap_or_else(|m| {
                    **v.borrow_mut() = Some(m);
                    X::Null
                })
            });
            if let Some(m) = bad {
                return Err(m);
            }
        }
        if let Body::Select(s) = &mut r.body {
            s.items.iter_mut().for_each(|i| i.alias = None);
        }
        Ok((r, l))
    }

    fn handled(&mut self) -> Res<Vec<String>> {
        match self.handler.last().cloned() {
            Some(s @ S::Set(..)) => self.one(&s, 0),
            _ => Ok(vec![]),
        }
    }

    fn select_into(&mut self, q: &Query, to: &[Path], strict: bool) -> Res<Vec<String>> {
        let from = self.c.from;
        let one = single(q);
        let (mut r, l) = self.read(q, to)?;
        let names = l.iter().map(|v| v.0.clone()).collect::<Vec<_>>().join(", ");
        let new = l.iter().any(|v| v.0.starts_with("NEW."));
        for v in &l {
            if self.loose.iter().any(|x| x.0 == v.0) {
                return Err("lee con SELECT … INTO un parámetro DECIMAL, que PostgreSQL no redondea".into());
            }
        }
        if self.to == Postgres {
            let sql = show_query(self.to, &r);
            if one {
                return Ok(vec![format!("{sql}\nINTO {names};")]);
            }
            // MySQL da un error con varias filas, y sin ninguna deja las variables como estaban
            let h = self.handled()?;
            let mut out = vec!["BEGIN".to_string(), format!("  {sql}\n  INTO STRICT {names};"), "EXCEPTION WHEN no_data_found THEN".into()];
            out.push(format!("  {}", h.first().cloned().unwrap_or("NULL;".into())));
            out.push("END;".into());
            return Ok(out);
        }
        debug_assert!(from == Postgres);
        if strict {
            if new {
                return Err("lee NEW con SELECT … INTO STRICT".into());
            }
            return Ok(vec!["BEGIN".into(), "  DECLARE CONTINUE HANDLER FOR NOT FOUND SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'query returned no rows';".into(), format!("  {}\n  INTO {names};", show_query(self.to, &r)), "END;".into()]);
        }
        if !one && !matches!(&r.limit, Some(X::Num(v)) if v == "0" || v == "1") {
            r.limit = Some(n(1));
        }
        let sql = show_query(self.to, &r);
        if l.len() == 1 && !self.found {
            return Ok(vec![format!("SET {names} = ({sql});")]);
        }
        if one && !self.found && !new {
            return Ok(vec![format!("{sql}\nINTO {names};")]);
        }
        if new {
            return Err("lee varias columnas de NEW con SELECT … INTO".into());
        }
        self.hand = true;
        let nulls = l.iter().map(|v| format!("{} = NULL", v.0)).collect::<Vec<_>>().join(", ");
        let mut out = vec!["SET _found = TRUE;".to_string(), format!("{sql}\nINTO {names};")];
        if !one {
            out.push(format!("IF NOT _found THEN SET {nulls}; END IF;"));
        }
        Ok(out)
    }

    fn label_of(&mut self, from: &Option<String>, looped: bool) -> String {
        let out = match from { Some(l) => l.clone(), None => self.own("bucle") };
        self.labels.push(Label { from: from.clone(), out: out.clone(), looped, used: false });
        out
    }
    /// Escribe la etiqueta delante si alguien la usa.
    fn unlabel(&mut self, text: String, always: bool) -> String {
        let l = self.labels.pop().unwrap();
        let q = self.q(&l.out);
        if !l.used && !always { text } else if self.to == Mysql { format!("{q}: {text}") } else { format!("<<{q}>>\n{text}") }
    }

    fn one(&mut self, s: &S, ind: usize) -> Res<Vec<String>> {
        let my = self.to == Mysql;
        let pad = "  ".repeat(ind);
        Ok(match s {
            S::Block(None, d, l) if d.is_empty() => {
                let mut out = vec![];
                for s in l {
                    out.extend(self.one(s, ind)?);
                }
                out
            }
            S::Block(label, d, l) => {
                self.label_of(label, false);
                let t = self.block(d, l, ind)?;
                vec![self.unlabel(t, false) + ";"]
            }
            S::Set(p, x) => {
                if let [name] = &p[..] {
                    if self.recs.iter().any(|r| r.name == *name) {
                        return Err(format!("copia una fila entera en «{name}»"));
                    }
                }
                let to = self.find_var(p)?;
                let v = self.value(x, &to)?;
                vec![self.assign(&to.0, &v)]
            }
            S::Into(q, to, strict) => self.select_into(q, to, *strict)?,
            S::If(l, other) => {
                let mut o = String::new();
                for (i, (c, body)) in l.iter().enumerate() {
                    let c = self.cond(c)?;
                    o += &format!("{}IF {c} THEN\n{}{pad}", if i == 0 { "" } else if my { "ELSE" } else { "ELS" }, self.code(body, ind + 1)?);
                }
                if !other.is_empty() {
                    o += &format!("ELSE\n{}{pad}", self.code(other, ind + 1)?);
                }
                vec![o + "END IF;"]
            }
            S::Loop(label, cond, until, body) => {
                self.label_of(label, true);
                let c = cond.as_ref().map(|c| self.cond(c)).transpose()?;
                let mut code = self.code(body, ind + 1)?;
                let u = until.as_ref().map(|c| self.cond(c)).transpose()?;
                let t = match (c, u) {
                    (Some(c), _) if my => format!("WHILE {c} DO\n{code}{pad}END WHILE"),
                    (Some(c), _) => format!("WHILE {c} LOOP\n{code}{pad}END LOOP"),
                    (_, Some(u)) => {
                        code += &format!("{pad}  EXIT WHEN {u};\n");
                        format!("LOOP\n{code}{pad}END LOOP")
                    }
                    _ => format!("LOOP\n{code}{pad}END LOOP"),
                };
                vec![self.unlabel(t, false) + ";"]
            }
            S::Count { label, var, back, lo, hi, step, body } => {
                // Solo PostgreSQL → MySQL: los límites se calculan una vez y nada los cambia dentro
                if self.found {
                    return Err("usa FOUND junto con FOR … IN a..b".into());
                }
                let int = (String::new(), Kind::Int(4), Kind::Int(4));
                let (lo, hi) = (self.value(lo, &int)?, self.value(hi, &int)?);
                let (i, end) = (self.own("i"), self.own("fin"));
                let mark = self.c.vars.len();
                let v = self.var(var, Kind::Int(4), Kind::Int(4))?;
                let l = self.label_of(label, true);
                self.decl.push(vec![]);
                let code = self.code(body, ind + 2)?;
                let more: String = self.decl.pop().unwrap().iter().map(|d| format!("{pad}  {d}\n")).collect();
                self.c.vars.truncate(mark);
                let (op, sign) = if *back { ("<", "-") } else { (">", "+") };
                let start = if *back { "+" } else { "-" };
                let q = self.q(&l);
                let t = self.unlabel(format!("LOOP\n{pad}    SET {i} = {i} {sign} {step};\n{pad}    IF {i} {op} {end} THEN LEAVE {q}; END IF;\n{pad}    SET {v} = {i};\n{code}{pad}  END LOOP;"), true);
                vec![format!("BEGIN\n{pad}  DECLARE {v} INT;\n{pad}  DECLARE {i} BIGINT DEFAULT {lo};\n{pad}  DECLARE {end} BIGINT DEFAULT {hi};\n{more}{pad}  IF {i} IS NULL OR {end} IS NULL THEN SIGNAL SQLSTATE '22004' SET MESSAGE_TEXT = 'bound of FOR loop cannot be null'; END IF;\n{pad}  SET {i} = {i} {start} {step};\n{pad}  {t}\n{pad}END;")]
            }
            S::Each { label, to, q, body } => {
                let (done, cur, any) = (self.own("fin"), self.own("cursor"), self.own("alguna"));
                let rows = self.c.rows.len();
                self.decl.push(vec![]);
                self.reads = true;
                let (r, cols) = self.tr(|t| t.query(q, None, false, None))?;
                let whole = matches!(&to[..], [p] if p.len() == 1 && !self.c.vars.iter().any(|v| v.name == p[0]));
                let l: Vec<(String, Kind, Kind)> = if whole {
                    if self.recs.iter().any(|x| x.name == to[0][0] && x.known.is_some()) {
                        return Err(format!("usa «{}» para filas con distintas columnas", to[0][0]));
                    }
                    let row = self.columns(&to[0][0], &cols)?;
                    self.c.rows.push((to[0][0].clone(), String::new(), row.clone()));
                    row.iter().map(|c| (self.q(&c.to), c.s.clone().unwrap(), c.t.clone().unwrap())).collect()
                } else {
                    let l = to.iter().map(|p| self.find_var(p)).collect::<Res<Vec<_>>>()?;
                    if l.len() != cols.len() || l.iter().zip(&cols).any(|(v, c)| cl(&Some(v.1.clone())) != cl(&c.s)) {
                        return Err("recorre una consulta con variables de otro tipo".into());
                    }
                    l
                };
                let names = l.iter().map(|v| v.0.clone()).collect::<Vec<_>>().join(", ");
                let lab = self.label_of(label, true);
                let code = self.code(body, ind + 2)?;
                let more: String = self.decl.pop().unwrap().iter().map(|d| format!("{pad}  {d}\n")).collect();
                self.c.rows.truncate(rows);
                let lab = self.q(&lab);
                let (f1, f2) = if self.found { (format!(", _found = FALSE"), format!("{pad}  SET _found = {any};\n")) } else { Default::default() };
                let t = self.unlabel(format!("LOOP\n{pad}    SET {done} = FALSE;\n{pad}    FETCH {cur} INTO {names};\n{pad}    IF {done} THEN LEAVE {lab}; END IF;\n{pad}    SET {any} = TRUE;\n{code}{pad}  END LOOP;"), true);
                vec![format!("BEGIN\n{pad}  DECLARE {done}, {any} BOOLEAN DEFAULT FALSE;\n{more}{pad}  DECLARE {cur} CURSOR FOR {};\n{pad}  DECLARE CONTINUE HANDLER FOR NOT FOUND SET {done} = TRUE{f1};\n{pad}  OPEN {cur};\n{pad}  {t}\n{pad}  CLOSE {cur};\n{f2}{pad}END;", show_query(self.to, &r))]
            }
            S::Exit(next, label, when) => {
                let c = when.as_ref().map(|c| self.cond(c)).transpose()?;
                let from = self.c.from;
                let i = self.labels.iter().rposition(|l| match label { Some(n) => l.from.as_ref().is_some_and(|f| eq(from, f, n)), None => l.looped });
                let t = match i {
                    // Salir del programa entero
                    Some(0) if !self.labels[0].looped => return Ok(vec![self.guarded(c, |g| g.leave())?]),
                    Some(i) => {
                        self.labels[i].used = true;
                        let l = self.q(&self.labels[i].out);
                        match (my, next) { (true, false) => format!("LEAVE {l};"), (true, _) => format!("ITERATE {l};"), (_, false) => format!("EXIT {l};"), _ => format!("CONTINUE {l};") }
                    }
                    None => return Err("sale de un bucle que no se encuentra".into()),
                };
                vec![self.guarded(c, |_| Ok(t))?]
            }
            S::Return(x) => vec![match (self.what, x) {
                (What0::Function, Some(x)) => {
                    let r = self.ret.clone().ok_or("devuelve un valor sin decir de qué tipo")?;
                    let v = self.value(x, &(String::new(), r.0.clone(), r.1.clone()))?;
                    match &self.ret_ty { Some(t) => format!("RETURN ({v})::{t};"), None => format!("RETURN {v};") }
                }
                (What0::Trigger, Some(x)) => {
                    self.back(x)?;
                    self.leave()?
                }
                (_, None) => self.leave()?,
                _ => return Err("devuelve un valor desde un procedimiento".into()),
            }],
            S::Insert(i) => self.insert(i)?,
            S::Update(t, l, c) => {
                let (name, set, cond) = self.update(t, l, c)?;
                let cond = cond.map(|c| format!(" WHERE {c}")).unwrap_or_default();
                let mut out = vec![];
                if self.found && my {
                    // MySQL solo cuenta las filas que cambian de valor, así que se mira antes
                    out.push(format!("SET _found = EXISTS (SELECT 1 FROM {name}{cond});"));
                }
                out.push(format!("UPDATE {name} SET {set}{cond};"));
                out
            }
            S::Delete(t, c) => {
                let (name, cond) = self.delete(t, c)?;
                self.after(vec![format!("DELETE FROM {name}{};", cond.map(|c| format!(" WHERE {c}")).unwrap_or_default())])
            }
            S::Call(p, l) => vec![self.call(p, l)?],
            S::Do(x) => {
                // Una función de PostgreSQL que no devuelve nada es un procedimiento en MySQL
                if let X::Call(c) = x {
                    if self.c.prog(&c.name, c.args.len())?.is_some_and(|p| p.ret.is_none()) {
                        let p: Path = c.name.split('.').map(Into::into).collect();
                        return Ok(vec![self.call(&p, &c.args)?]);
                    }
                }
                if self.found {
                    return Err("usa PERFORM con un valor junto con FOUND".into());
                }
                let v = self.tr(|t| t.x(x))?;
                self.reads |= has_query(x);
                vec![if my { format!("DO {};", self.show(&v.x)) } else { format!("PERFORM {};", self.show(&v.x)) }]
            }
            S::Perform(q) => {
                if self.c.from != Postgres {
                    return Err("devuelve las filas de un SELECT, y un procedimiento de PostgreSQL no puede".into());
                }
                self.reads = true;
                let x = self.cond(&X::Exists(Box::new(q.clone())))?;
                let mut calls = false;
                walk_query(q, &mut |x| {
                    calls |= matches!(x, X::Call(c) if self.c.progs.iter().any(|p| p.from.1 == c.name));
                    true
                });
                if calls {
                    return Err("llama a funciones con PERFORM sobre una consulta".into());
                }
                if self.found { vec![format!("SET _found = {x};")] } else { vec![] }
            }
            S::Raise(code, msg) => {
                let code = if my { if code == "P0001" { "45000" } else { code } } else { code };
                if let X::Str(m) = msg {
                    vec![if my {
                        if m.chars().count() > 128 {
                            self.note("MySQL corta los mensajes de error a 128 letras.");
                        }
                        format!("SIGNAL SQLSTATE '{code}' SET MESSAGE_TEXT = {};", lit(self.to, &m.chars().take(128).collect::<String>()))
                    } else {
                        format!("RAISE EXCEPTION USING ERRCODE = '{code}', MESSAGE = {};", lit(self.to, m))
                    }]
                } else {
                    let v = self.value(msg, &(String::new(), Kind::Text, Kind::Text))?;
                    if my {
                        let m = self.own("mensaje");
                        self.declare(&m, "VARCHAR(128)", None);
                        vec![format!("SET {m} = LEFT({v}, 128);"), format!("SIGNAL SQLSTATE '{code}' SET MESSAGE_TEXT = {m};")]
                    } else {
                        vec![format!("RAISE EXCEPTION USING ERRCODE = '{code}', MESSAGE = {v};")]
                    }
                }
            }
            S::Open(c) | S::Close(c) => {
                let out = self.cursor(c)?.1;
                vec![format!("{} {out};", if matches!(s, S::Open(_)) { "OPEN" } else { "CLOSE" })]
            }
            S::Fetch(c, to) => {
                let (q, out) = self.cursor(c)?;
                let (_, cols) = self.tr(|t| t.query(&q, None, false, None))?;
                let l = self.places(to, &cols)?;
                if l.iter().zip(&cols).any(|(v, c)| cl(&Some(v.1.clone())) != cl(&c.s) && cl(&c.s) != C::Nil || self.loose.iter().any(|x| x.0 == v.0)) {
                    return Err(format!("lee el cursor «{c}» en variables de otro tipo"));
                }
                let names = l.iter().map(|v| v.0.clone()).collect::<Vec<_>>();
                if my {
                    self.hand = true;
                    vec!["SET _found = TRUE;".into(), format!("FETCH {out} INTO {};", names.join(", ")), format!("IF NOT _found THEN SET {}; END IF;", names.iter().map(|n| format!("{n} = NULL")).collect::<Vec<_>>().join(", "))]
                } else {
                    // MySQL no toca las variables cuando ya no quedan filas
                    let r = self.own("fila");
                    self.declare(&r, "record", None);
                    let h = match self.handler.is_empty() { true => vec!["RAISE EXCEPTION USING ERRCODE = '02000', MESSAGE = 'No data - zero rows fetched, selected, or processed';".into()], _ => self.handled()? };
                    let set = names.iter().enumerate().map(|(i, n)| format!("{n} := {r}.c{};", i + 1)).collect::<Vec<_>>().join(" ");
                    vec![format!("FETCH {out} INTO {r};"), format!("IF FOUND THEN {set}{} END IF;", h.first().map(|h| format!(" ELSE {h}")).unwrap_or_default())]
                }
            }
            S::Nop => vec![],
        })
    }

    fn cursor(&self, name: &str) -> Res<(Query, String)> {
        self.cursors.iter().rev().find(|c| eq(self.c.from, &c.0, name)).map(|c| (c.1.clone(), c.2.clone())).ok_or_else(|| format!("usa el cursor «{name}», que no está declarado"))
    }

    fn guarded(&mut self, cond: Option<String>, f: impl FnOnce(&mut Self) -> Res<String>) -> Res<String> {
        let t = f(self)?;
        Ok(match cond { Some(c) => format!("IF {c} THEN {t} END IF;"), None => t })
    }

    /// Acaba el programa antes de tiempo.
    fn leave(&mut self) -> Res<String> {
        Ok(match (self.to, self.what) {
            (_, What0::Function) => return Err("sale de una función sin devolver nada".into()),
            (Mysql, _) => {
                self.leaves = true;
                "LEAVE `_todo`;".into()
            }
            (_, What0::Trigger) => format!("RETURN {};", self.row_back()),
            _ => "RETURN;".into(),
        })
    }
    fn row_back(&self) -> &'static str {
        match (self.timing, self.event.as_str()) { ("AFTER", _) => "NULL", (_, "DELETE") => "OLD", _ => "NEW" }
    }

    /// Lo que devuelve un trigger de PostgreSQL decide si la fila se guarda.
    fn back(&self, x: &X) -> Res<()> {
        if self.timing == "AFTER" {
            return Ok(());
        }
        let mut x = x;
        if let X::Call(c) = x {
            if c.name == "coalesce" {
                x = c.args.iter().find(|x| **x != X::Null).unwrap_or(&X::Null);
            }
        }
        let want = if self.event == "DELETE" { "old" } else { "new" };
        match x {
            X::Path(p) if p.len() == 1 && p[0] == want => Ok(()),
            X::Null if self.timing == "INSTEAD OF" => Ok(()),
            X::Null => Err("cancela el cambio de la fila sin dar un error (RETURN NULL en un trigger BEFORE)".into()),
            _ => Err("devuelve una fila distinta de NEW (o de OLD al borrar)".into()),
        }
    }

    fn call(&mut self, p: &Path, l: &[X]) -> Res<String> {
        let name = p.join(".");
        let f = self.c.prog(&name, l.len())?.cloned().ok_or_else(|| format!("llama a {name}(), que no se ha podido traducir"))?;
        if f.ret.is_some() {
            return Err(format!("llama con CALL a la función {name}()"));
        }
        if !self.handler.is_empty() || self.found && self.to == Mysql {
            return Err(format!("llama a {name}() mientras vigila si una lectura no encuentra filas"));
        }
        let mut args = vec![];
        for (i, par) in f.params.iter().enumerate() {
            let x = l.get(i).or(par.default.as_ref()).unwrap();
            if par.mode == 0 {
                self.reads |= has_query(x);
                let x = self.tr(|t| {
                    let v = t.x(x)?;
                    t.put_in(v, &par.s, &par.t, true)
                })?;
                args.push(self.show(&x));
                continue;
            }
            let X::Path(p) = x else { return Err(format!("llama a {name}() con un valor donde va una variable de salida")) };
            let v = self.find_var(p)?;
            if v.1 != par.s && !(cl(&Some(v.1.clone())) == C::Text && cl(&Some(par.s.clone())) == C::Text) || self.loose.iter().any(|x| x.0 == v.0) {
                return Err(format!("llama a {name}() con una variable de salida de otro tipo"));
            }
            args.push(v.0);
        }
        self.inherit(&f.from);
        self.impure = true;
        Ok(format!("CALL {}({});", sql_name(self.to, &f.to.0, &f.to.1), args.join(", ")))
    }

    // ------------------------------------------------ cambios de datos

    fn table_to(&mut self, t: &Target) -> Res<Obj> {
        let o = self.tr(|tr| tr.table_of(&t.schema, &t.name).cloned())?;
        if o.cols.is_empty() {
            return Err(format!("cambia «{}», que no tiene columnas en común con el destino", t.name));
        }
        Ok(o)
    }
    fn wrote(&mut self, o: &Obj, event: &str) -> Res<()> {
        let same = |a: &str, c: &str| if self.to == Postgres { a == c } else { a.eq_ignore_ascii_case(c) };
        if self.what == What0::Trigger && o.to.0 == self.table.0 && same(&o.to.1, &self.table.1) {
            if self.to == Mysql {
                return Err(format!("cambia «{}», la misma tabla que lo activa, y MySQL no lo permite", o.to.1));
            }
            if event == self.event {
                return Err("vuelve a activarse a sí mismo, y cada motor corta esa repetición de otra forma".into());
            }
        }
        let w = (o.to.1.clone(), event.to_string());
        if !self.writes.contains(&w) {
            self.writes.push(w);
        }
        Ok(())
    }
    /// Actualiza FOUND tras cambiar datos.
    fn after(&self, mut l: Vec<String>) -> Vec<String> {
        if self.found && self.to == Mysql {
            l.push("SET _found = ROW_COUNT() > 0;".into());
        }
        l
    }

    /// Columnas y valores de SET. En MySQL cada uno ve ya cambiados los anteriores.
    fn sets(&mut self, o: &Obj, l: &[(String, X)], with: Option<Src>, src: Src) -> Res<Vec<(String, String)>> {
        let from = self.c.from;
        let mut out: Vec<(String, String)> = vec![];
        for (i, (name, x)) in l.iter().enumerate() {
            let c = o.cols.iter().find(|c| eq(from, &c.name, name)).ok_or_else(|| format!("cambia la columna «{name}», que no está en los dos lados"))?;
            if from == Mysql || self.to == Mysql {
                walk_all(x, &mut |p| {
                    if l[..i].iter().any(|b| p.last().is_some_and(|c| c.eq_ignore_ascii_case(&b.0))) && !matches!(p.first().map(|p| p.to_lowercase()).as_deref(), Some("new" | "old") if p.len() == 2) { Err(format!("usa en un UPDATE la columna «{}» después de cambiarla: MySQL ve el valor nuevo y los demás el viejo", p.last().unwrap())) } else { Ok(()) }
                })?;
            }
            let (s, t) = (c.s.clone().unwrap_or(Kind::Other), c.t.clone().unwrap_or(Kind::Other));
            let v = self.tr(|tr| {
                tr.scopes.push(Scope { srcs: std::iter::once(src.clone()).chain(with.clone()).collect(), ..Default::default() });
                let v = tr.x(x)?;
                tr.put_in(v, &s, &t, false)
            })?;
            self.reads |= has_query(x);
            if v == X::Null && matches!(s, Kind::Other) {
                return Err(format!("cambia «{name}», de un tipo propio del motor"));
            }
            out.push((c.to.clone(), self.show(&v)));
        }
        Ok(out)
    }

    fn src(&mut self, t: &Target, o: &Obj) -> Res<(String, Src)> {
        let name = sql_name(self.to, &o.to.0, &o.to.1);
        let plain = eq(self.c.from, &t.alias, &t.name);
        if t.again && self.to == Mysql {
            return Err(format!("lee «{}» en la misma sentencia que la cambia, y MySQL no lo permite", t.name));
        }
        if !plain && t.again && self.to == Sqlite {
            return Err(format!("usa «{}» con dos nombres en la misma sentencia, y dentro de un trigger de SQLite no se puede", t.name));
        }
        // Un trigger de SQLite no admite un alias en la tabla que cambia
        let out = if plain || self.to == Sqlite { o.to.1.clone() } else { t.alias.clone() };
        let text = if out == o.to.1 { name } else { format!("{name} AS {}", self.q(&out)) };
        Ok((text, Src { name: t.alias.clone(), out, cols: o.cols.clone(), raw: false, table: true }))
    }

    fn scoped(&mut self, src: Src, x: &Option<X>) -> Res<Option<String>> {
        let Some(x) = x else { return Ok(None) };
        self.reads |= has_query(x);
        let x = self.tr(|t| {
            t.scopes.push(Scope { srcs: vec![src], ..Default::default() });
            let v = t.x(x)?;
            t.cond(v)
        })?;
        Ok(Some(if level(self.to, &x) < 3 { format!("({})", self.show(&x)) } else { self.show(&x) }))
    }

    fn update(&mut self, t: &Target, l: &[(String, X)], c: &Option<X>) -> Res<(String, String, Option<String>)> {
        let o = self.table_to(t)?;
        self.wrote(&o, "UPDATE")?;
        let (name, src) = self.src(t, &o)?;
        let set = self.sets(&o, l, None, src.clone())?;
        let cond = self.scoped(src, c)?;
        Ok((name, set.iter().map(|(c, v)| format!("{} = {v}", self.q(c))).collect::<Vec<_>>().join(", "), cond))
    }
    fn delete(&mut self, t: &Target, c: &Option<X>) -> Res<(String, Option<String>)> {
        let o = self.table_to(t)?;
        self.wrote(&o, "DELETE")?;
        let (name, src) = self.src(t, &o)?;
        let cond = self.scoped(src, c)?;
        Ok((name, cond))
    }

    /// Partes de un INSERT: tabla y columnas, filas ya escritas o consulta, y qué hacer si choca.
    #[allow(clippy::type_complexity)]
    fn insert_parts(&mut self, i: &Insert) -> Res<(Obj, String, Vec<Vec<String>>, Option<String>, String)> {
        let from = self.c.from;
        let o = self.table_to(&i.into)?;
        self.wrote(&o, "INSERT")?;
        if self.to == Mysql && i.into.again && i.q.is_none() {
            return Err(format!("lee «{}» en la misma sentencia que la cambia, y MySQL no lo permite", i.into.name));
        }
        let names: Vec<String> = if i.cols.is_empty() {
            if !o.whole {
                return Err(format!("inserta en «{}» sin decir las columnas, y no son las mismas en los dos lados", i.into.name));
            }
            o.cols.iter().map(|c| c.name.clone()).collect()
        } else {
            i.cols.clone()
        };
        let mut cols = names.iter().map(|n| o.cols.iter().find(|c| eq(from, &c.name, n)).cloned().ok_or_else(|| format!("inserta en la columna «{n}», que no está en los dos lados"))).collect::<Res<Vec<Col>>>()?;
        let (mut rows, mut query) = (vec![], None);
        if let Some(q) = &i.q {
            self.reads = true;
            let (mut r, got) = self.tr(|t| t.query(q, None, false, None))?;
            if got.len() != cols.len() {
                return Err("inserta un número distinto de columnas".into());
            }
            if self.to == Sqlite && !r.with.is_empty() {
                return Err("usa WITH dentro de un trigger, y SQLite no lo permite".into());
            }
            for (k, (c, g)) in cols.iter().zip(&got).enumerate() {
                if c.auto && g.null && self.to == Postgres {
                    return Err(format!("puede insertar un NULL en «{}» para que se numere sola", c.name));
                }
                let bad = std::cell::RefCell::new(None);
                let me = std::cell::RefCell::new(&mut *self);
                patch(&mut r, k, &|x| {
                    let v = E { x, s: g.s.clone(), t: g.t.clone(), nn: !g.null, ci: g.ci, tci: g.tci, frac: g.frac, div: false, lit: None };
                    me.borrow_mut().tr(|tr| tr.put_in(v, c.s.as_ref().unwrap_or(&Kind::Other), c.t.as_ref().unwrap_or(&Kind::Other), false)).unwrap_or_else(|m| {
                        *bad.borrow_mut() = Some(m);
                        X::Null
                    })
                });
                if let Some(m) = bad.into_inner() {
                    return Err(m);
                }
            }
            if let Body::Select(s) = &mut r.body {
                s.items.iter_mut().for_each(|i| i.alias = None);
            }
            query = Some(show_query(self.to, &r));
        } else {
            if i.rows.iter().any(|r| r.len() != cols.len()) {
                return Err("inserta un número distinto de valores que de columnas".into());
            }
            // DEFAULT, o NULL en una columna que se numera sola, es lo mismo que no nombrarla
            let skip = |x: &Option<X>, c: &Col| match x { None => true, Some(X::Null) => c.auto && from != Postgres, _ => false };
            let gone: Vec<bool> = (0..cols.len()).map(|k| i.rows.iter().any(|r| skip(&r[k], &cols[k]))).collect();
            if i.rows.iter().any(|r| r.iter().zip(&gone).zip(&cols).any(|((x, g), c)| *g && !skip(x, c))) {
                return Err("mezcla DEFAULT con valores en la misma columna".into());
            }
            for r in &i.rows {
                let mut l = vec![];
                for ((x, c), _) in r.iter().zip(&cols).zip(&gone).filter(|x| !x.1) {
                    let x = x.as_ref().unwrap();
                    self.reads |= has_query(x);
                    let (s, t) = (c.s.clone().unwrap_or(Kind::Other), c.t.clone().unwrap_or(Kind::Other));
                    let v = self.tr(|tr| {
                        let v = tr.x(x)?;
                        if c.auto && !v.nn && from != Postgres {
                            return Err(format!("puede insertar un NULL en «{}» para que se numere sola", c.name));
                        }
                        tr.put_in(v, &s, &t, false)
                    })?;
                    l.push(self.show(&v));
                }
                rows.push(l);
            }
            let mut g = gone.iter();
            cols.retain(|_| !g.next().unwrap());
            if cols.is_empty() {
                return Err("inserta una fila sin decir ningún valor".into());
            }
        }
        let head = format!("INSERT INTO {} ({})", sql_name(self.to, &o.to.0, &o.to.1), cols.iter().map(|c| self.q(&c.to)).collect::<Vec<_>>().join(", "));
        let on = self.conflict(i, &o)?;
        Ok((o, head, rows, query, on))
    }

    fn conflict(&mut self, i: &Insert, o: &Obj) -> Res<String> {
        let from = self.c.from;
        let ids = |g: &Self, l: &[String]| -> Res<String> {
            if self_named(&g.c.vars, l) && g.to == Postgres {
                return Err("usa ON CONFLICT con una columna que se llama como una variable".into());
            }
            l.iter().map(|n| o.cols.iter().find(|c| eq(from, &c.name, n)).map(|c| g.q(&c.to)).ok_or_else(|| format!("usa ON CONFLICT con «{n}», que no está en los dos lados"))).collect::<Res<Vec<_>>>().map(|l| l.join(", "))
        };
        let (cols, l, cond) = match &i.on {
            On::Fail => return Ok(String::new()),
            On::Skip(_) if self.to == Mysql => return Err("usa ON CONFLICT DO NOTHING: INSERT IGNORE de MySQL se calla además otros errores".into()),
            On::Skip(c) => return Ok(if c.is_empty() { "\nON CONFLICT DO NOTHING".into() } else { format!("\nON CONFLICT ({}) DO NOTHING", ids(self, c)?) }),
            On::Update(c, l, w) => (c.clone(), l, w),
        };
        self.wrote(o, "UPDATE")?;
        let keys = self.c.keys.get(&o.from.1).cloned();
        if (from == Mysql) != (self.to == Mysql) {
            // ON DUPLICATE KEY mira todas las claves; ON CONFLICT, solo la que se nombra
            let Some([k]) = keys.as_deref() else { return Err("usa ON DUPLICATE KEY o ON CONFLICT en una tabla que no tiene exactamente una clave única".into()) };
            let set = |l: &[String]| l.iter().map(|c| c.to_lowercase()).collect::<std::collections::BTreeSet<_>>();
            if from != Mysql && set(k) != set(&cols) {
                return Err("usa ON CONFLICT con unas columnas que no son la clave única de la tabla".into());
            }
            if i.rows.len() != 1 {
                return Err("usa ON DUPLICATE KEY o ON CONFLICT con varias filas a la vez".into());
            }
            if cond.is_some() {
                return Err("usa ON CONFLICT … DO UPDATE … WHERE, que MySQL no tiene".into());
            }
        }
        let target = if from == Mysql { keys.unwrap().remove(0) } else { cols };
        // Los valores que se querían insertar
        let l: Vec<(String, X)> = l.iter().map(|(c, x)| (c.clone(), if from == Mysql { values(x.clone()) } else { x.clone() })).collect();
        let new = Src { name: if i.into.alias.is_empty() { "excluded".into() } else { i.into.alias.clone() }, out: if self.to == Mysql { "_nueva".into() } else { "excluded".into() }, cols: o.cols.clone(), raw: false, table: false };
        let row = Src { name: i.into.name.clone(), out: o.to.1.clone(), cols: o.cols.clone(), raw: false, table: true };
        // Un nombre solo es la fila que ya estaba
        let l: Vec<(String, X)> = l.into_iter().map(|(c, x)| (c, owned(x, &i.into.name, &self.c.vars, &o.cols, from))).collect();
        let set = self.sets(o, &l, Some(new.clone()), row.clone())?;
        let set = set.iter().map(|(c, v)| format!("{} = {v}", self.q(c))).collect::<Vec<_>>().join(", ");
        if self.to == Mysql {
            return Ok(format!(" AS `_nueva`\nON DUPLICATE KEY UPDATE {set}"));
        }
        let cond = match cond {
            Some(x) => {
                let x = owned(x.clone(), &i.into.name, &self.c.vars, &o.cols, from);
                let x = self.tr(|t| {
                    t.scopes.push(Scope { srcs: vec![row, new], ..Default::default() });
                    let v = t.x(&x)?;
                    t.cond(v)
                })?;
                format!(" WHERE {}", self.show(&x))
            }
            None => String::new(),
        };
        Ok(format!("\nON CONFLICT ({}) DO UPDATE SET {set}{cond}", ids(self, &target)?))
    }

    fn insert(&mut self, i: &Insert) -> Res<Vec<String>> {
        let (o, head, rows, q, on) = self.insert_parts(i)?;
        let what = q.unwrap_or_else(|| format!("VALUES {}", rows.iter().map(|r| format!("({})", r.join(", "))).collect::<Vec<_>>().join(", ")));
        let mut sql = format!("{head}\n{what}{on}");
        let mut more = vec![];
        if let Some((c, p)) = &i.ret {
            let c = o.cols.iter().find(|x| eq(self.c.from, &x.name, c)).filter(|c| c.auto).ok_or("usa RETURNING con una columna que no se numera sola")?;
            if i.rows.len() != 1 || !on.is_empty() || i.cols.is_empty() || i.cols.iter().any(|x| eq(self.c.from, x, &c.name)) {
                return Err("usa RETURNING en un INSERT que no crea una sola fila con número nuevo".into());
            }
            let v = self.find_var(p)?;
            if cl(&Some(v.1.clone())) != C::Num || self.loose.iter().any(|x| x.0 == v.0) {
                return Err("guarda el número de una fila nueva en algo que no es un número".into());
            }
            if self.to == Mysql {
                more.push(format!("SET {} = LAST_INSERT_ID();", v.0));
            } else {
                sql += &format!("\nRETURNING {}.{} INTO {}", self.q(&o.to.1), self.q(&c.to), v.0);
            }
        }
        if self.found && !more.is_empty() {
            return Err("usa FOUND junto con RETURNING".into());
        }
        let l = self.after(vec![sql + ";"]);
        Ok(l.into_iter().chain(more).collect())
    }

    // ------------------------------------------------ SQLite: sin IF ni variables

    /// Una expresión con lo que hay que saber para poder repetirla más tarde.
    fn stamp(&self, x: &X) -> (bool, usize) {
        let mut hit = (has_query(x), self.writes_n());
        let _ = walk_all(x, &mut |p| {
            if let [v] = p {
                if let Some(d) = self.dirty.iter().rev().find(|d| eq(self.c.from, &d.0, v)) {
                    hit = (hit.0 || d.1, hit.1.min(d.2));
                }
            }
            Ok(())
        });
        hit
    }
    fn writes_n(&self) -> usize {
        self.flat.len()
    }
    fn fresh(&self, x: &X) -> Res<()> {
        let mut bad = false;
        walk_all(x, &mut |p| {
            if let [v] = p {
                bad |= self.dirty.iter().rev().find(|d| eq(self.c.from, &d.0, v)).is_some_and(|d| d.1 && d.2 < self.writes_n());
            }
            Ok(())
        })?;
        if bad { Err(AGAIN.into()) } else { Ok(()) }
    }
    /// Condición de todo lo que rodea a la sentencia.
    fn guards(&self) -> Res<String> {
        if self.guard.iter().any(|g| g.1 && g.2 < self.writes_n()) {
            return Err(AGAIN.into());
        }
        Ok(self.guard.iter().map(|g| g.0.clone()).collect::<Vec<_>>().join(" AND "))
    }

    fn set_flat(&mut self, name: &str, x: &X, sub: Option<X>) -> Res<()> {
        self.fresh(x)?;
        let (mut q, mut at) = self.stamp(x);
        q |= sub.is_some();
        let g = self.guards()?;
        let i = self.c.vars.iter().position(|v| eq(self.c.from, &v.name, name)).ok_or_else(|| format!("guarda un valor en «{name}», que no es una variable conocida"))?;
        let s = self.c.vars[i].s.clone();
        let v = self.tr(|t| {
            let v = t.x(sub.as_ref().unwrap_or(x))?;
            let kind = v.t.clone();
            Ok((t.put_in(v, &s, &s, false)?, kind))
        })?;
        let mut text = format!("({})", self.show(&v.0));
        if !g.is_empty() {
            let old = self.dirty.iter().rev().find(|d| d.0 == self.c.vars[i].name).cloned();
            text = format!("(CASE WHEN {g} THEN {text} ELSE {} END)", self.c.vars[i].to);
            for (a, c) in old.iter().map(|d| (d.1, d.2)).chain(self.guard.iter().map(|g| (g.1, g.2))) {
                q |= a;
                at = at.min(c);
            }
        }
        if text.len() > 20_000 {
            return Err("encadena demasiadas variables para escribirlo en SQLite".into());
        }
        let v0 = &mut self.c.vars[i];
        v0.to = text;
        if let Some(k) = v.1 {
            v0.t = k;
        }
        let name = v0.name.clone();
        self.dirty.push((name, q, at));
        Ok(())
    }

    fn flatten(&mut self, l: &[S]) -> Res<()> {
        for s in l {
            if self.stop {
                return Ok(());
            }
            match s {
                S::Block(_, d, l) => {
                    let mark = self.c.vars.len();
                    for d in d {
                        let Decl::Var(name, t, x) = d else { return Err("usa cursores, que SQLite no tiene".into()) };
                        if matches!(t, Ty::Row(_) | Ty::Record) {
                            return Err("guarda filas enteras en una variable, y SQLite no tiene variables".into());
                        }
                        let (s, _, k) = self.ty(t)?;
                        self.var(name, s, k)?;
                        self.c.vars.last_mut().unwrap().to = "NULL".into();
                        if let Some(x) = x {
                            let g = std::mem::take(&mut self.guard);
                            let r = self.set_flat(name, x, None);
                            self.guard = g;
                            r?;
                        }
                    }
                    self.flatten(l)?;
                    self.c.vars.truncate(mark);
                }
                S::Set(p, x) => match &p[..] {
                    [name] => self.set_flat(name, x, None)?,
                    _ => {
                        self.find_var(p)?;
                        return Err("cambia una variable que SQLite no tiene".into());
                    }
                },
                S::Into(q, to, strict) => {
                    let my = self.c.from == Mysql;
                    if *strict || my && !single(q) && !self.unique(q) {
                        return Err("lee con SELECT … INTO algo que podría dar varias filas, y SQLite no daría el error".into());
                    }
                    let Body::Select(sel) = &q.body else { return Err("lee con SELECT … INTO una unión".into()) };
                    let wild = |i: &Item| matches!(&i.x, X::Path(p) if p.last().is_some_and(|x| x == "*"));
                    if sel.items.len() != to.len() || sel.items.iter().any(wild) {
                        return Err("guarda una lectura en un número distinto de variables".into());
                    }
                    let mut later = vec![];
                    for (i, p) in to.iter().enumerate() {
                        let [name] = &p[..] else { return Err(format!("cambia «{}», y SQLite no lo permite", p.join("."))) };
                        // Sin filas, MySQL deja la variable como estaba
                        if my && !single(q) && !self.c.vars.iter().any(|v| eq(Mysql, &v.name, name) && v.to == "NULL") {
                            return Err(format!("lee con SELECT … INTO la variable «{name}», que ya tenía un valor"));
                        }
                        let mut one = q.clone();
                        if let Body::Select(s) = &mut one.body {
                            s.items = vec![s.items[i].clone()];
                        }
                        if !single(q) && one.limit.is_none() {
                            one.limit = Some(n(1));
                        }
                        later.push((name.clone(), one));
                    }
                    for (i, (name, _)) in later.iter().enumerate() {
                        let mut hit = false;
                        later[i + 1..].iter().for_each(|(_, q)| walk_query(q, &mut |x| { hit |= matches!(x, X::Path(p) if p.len() == 1 && eq(self.c.from, &p[0], name)); true }));
                        if hit {
                            return Err("lee con SELECT … INTO variables que la propia consulta usa".into());
                        }
                    }
                    for (name, one) in later {
                        let x = X::Sub(Box::new(one));
                        self.set_flat(&name, &x, Some(x.clone()))?;
                    }
                }
                S::If(l, other) => {
                    let mark = self.guard.len();
                    let mut ends = vec![];
                    for (c, body) in l {
                        self.fresh(c)?;
                        let (q, at) = self.stamp(c);
                        let c = self.cond(c)?;
                        self.guard.push((format!("({c})"), q, at));
                        let more = self.branch(body)?;
                        self.guard.truncate(self.guard.len() - 1);
                        ends.extend(more);
                        self.guard.push((format!("({c}) IS NOT TRUE"), q, at));
                    }
                    ends.extend(self.branch(other)?);
                    self.guard.truncate(mark);
                    // Lo que sigue a un RETURN dentro de un IF solo pasa si no se entró ahí
                    self.guard.extend(ends);
                }
                S::Return(x) => {
                    if let Some(x) = x {
                        self.back(x)?;
                    }
                    self.stop = true;
                }
                S::Exit(false, Some(n), None) if self.labels.first().is_some_and(|l| l.from.as_ref().is_some_and(|f| eq(self.c.from, f, n))) => self.stop = true,
                S::Raise(_, m) => {
                    self.fresh(m)?;
                    let m = self.value(m, &(String::new(), Kind::Text, Kind::Text))?;
                    let g = self.guards()?;
                    self.flat.push(format!("SELECT RAISE(ABORT, {m}){};", if g.is_empty() { g } else { format!(" WHERE {g}") }));
                    if self.guard.is_empty() {
                        self.stop = true;
                    }
                }
                S::Insert(i) => {
                    if i.ret.is_some() {
                        return Err("guarda en una variable el número de la fila nueva, y SQLite no tiene variables".into());
                    }
                    i.rows.iter().flatten().flatten().try_for_each(|x| self.fresh(x))?;
                    if let Some(q) = &i.q {
                        self.fresh(&X::Sub(Box::new(q.clone())))?;
                    }
                    let g = self.guards()?;
                    let (_, head, rows, q, on) = self.insert_parts(i)?;
                    let w = if g.is_empty() { "WHERE TRUE".into() } else { format!("WHERE {g}") };
                    let mut l = vec![];
                    match q {
                        Some(q) if g.is_empty() && on.is_empty() => l.push(format!("{head}\n{q};")),
                        Some(q) => l.push(format!("{head}\nSELECT * FROM ({q}) {w}{on};")),
                        None if g.is_empty() => l.push(format!("{head}\nVALUES {}{on};", rows.iter().map(|r| format!("({})", r.join(", "))).collect::<Vec<_>>().join(", "))),
                        None if rows.len() == 1 => l.push(format!("{head}\nSELECT {} {w}{on};", rows[0].join(", "))),
                        None => return Err("inserta varias filas dentro de un IF".into()),
                    }
                    self.flat.extend(l);
                }
                S::Update(t, l, c) => {
                    l.iter().map(|x| &x.1).chain(c).try_for_each(|x| self.fresh(x))?;
                    let g = self.guards()?;
                    let (name, set, cond) = self.update(t, l, c)?;
                    let w = [Some(g).filter(|g| !g.is_empty()), cond].into_iter().flatten().collect::<Vec<_>>().join(" AND ");
                    self.flat.push(format!("UPDATE {name} SET {set}{};", if w.is_empty() { w } else { format!(" WHERE {w}") }));
                }
                S::Delete(t, c) => {
                    c.iter().try_for_each(|x| self.fresh(x))?;
                    let g = self.guards()?;
                    let (name, cond) = self.delete(t, c)?;
                    let w = [Some(g).filter(|g| !g.is_empty()), cond].into_iter().flatten().collect::<Vec<_>>().join(" AND ");
                    self.flat.push(format!("DELETE FROM {name}{};", if w.is_empty() { w } else { format!(" WHERE {w}") }));
                }
                S::Nop => {}
                S::Perform(_) | S::Do(_) => return Err("ejecuta un SELECT o PERFORM suelto".into()),
                S::Loop(..) | S::Count { .. } | S::Each { .. } | S::Exit(..) => return Err("usa bucles, que SQLite no tiene".into()),
                S::Call(..) => return Err("llama a un procedimiento, que SQLite no tiene".into()),
                S::Open(_) | S::Fetch(..) | S::Close(_) => return Err("usa cursores, que SQLite no tiene".into()),
            }
        }
        Ok(())
    }

    /// Una rama de un IF. Si puede acabar el trigger, devuelve lo que no debe cumplirse para seguir.
    fn branch(&mut self, l: &[S]) -> Res<Vec<(String, bool, usize)>> {
        let mark = self.guard.len();
        self.flatten(l)?;
        let mut out = self.guard.split_off(mark);
        if self.stop {
            self.stop = false;
            out.clear();
            let (q, at) = self.guard.iter().fold((false, usize::MAX), |a, g| (a.0 || g.1, a.1.min(g.2)));
            out.push((format!("({}) IS NOT TRUE", self.guard.iter().map(|g| g.0.clone()).collect::<Vec<_>>().join(" AND ")), q, at));
        } else if !out.is_empty() {
            // Se salió más adentro: fuera de esta rama eso no se cumple y no estorba
            let all = self.guard[..mark].iter().map(|g| g.0.clone()).collect::<Vec<_>>().join(" AND ");
            out = out.into_iter().map(|g| (format!("(({all}) IS NOT TRUE OR {})", g.0), g.1 || self.guard.iter().any(|g| g.1), self.guard.iter().map(|g| g.2).min().unwrap_or(g.2).min(g.2))).collect();
        }
        Ok(out)
    }

    /// La consulta busca por la clave primaria de una sola tabla, así que da una fila como mucho.
    fn unique(&self, q: &Query) -> bool {
        let Body::Select(s) = &q.body else { return false };
        if matches!(&q.limit, Some(X::Num(n)) if n == "1") {
            return true;
        }
        let (Some(From::Table(d, t, a)), Some(c)) = (&s.from, &s.cond) else { return false };
        let tr = self.c.tr();
        let Ok(o) = tr.table_of(d, t) else { return false };
        let l = match c { X::Logic(true, l) => l.clone(), x => vec![x.clone()] };
        let is = |x: &X, k: &Col| matches!(x, X::Path(p) if p.last().is_some_and(|c| eq(self.c.from, c, &k.name)) && (p.len() == 1 || p.len() == 2 && eq(self.c.from, &p[0], a)));
        let fixed = |x: &X| match x { X::Num(_) | X::Str(_) => true, X::Path(p) => p.len() == 2 && ["new", "old"].contains(&&*p[0].to_lowercase()) || p.len() == 1 && self.c.vars.iter().any(|v| eq(self.c.from, &v.name, &p[0])), _ => false };
        let mut keys = o.cols.iter().filter(|c| c.pk).peekable();
        o.whole && keys.peek().is_some() && keys.all(|k| l.iter().any(|x| matches!(x, X::Bin(o, a, c) if o == "=" && (is(a, k) && fixed(c) || is(c, k) && fixed(a)))))
    }
}

fn self_named(vars: &[Var], l: &[String]) -> bool {
    vars.iter().any(|v| l.iter().any(|c| c.eq_ignore_ascii_case(&v.name)))
}

/// `VALUES(col)` de MySQL es la columna de la fila que se quería insertar.
fn values(x: X) -> X {
    remake(x, &|x| match x {
        X::Call(c) if c.name == "values" && c.args.len() == 1 => match &c.args[0] { X::Path(p) => Some(X::Path(vec!["excluded".into(), p.last().unwrap().clone()])), _ => None },
        _ => None,
    })
}
fn owned(x: X, table: &str, vars: &[Var], cols: &[Col], from: Engine) -> X {
    remake(x, &|x| match x {
        X::Path(p) if p.len() == 1 && cols.iter().any(|c| eq(from, &c.name, &p[0])) && !vars.iter().any(|v| eq(from, &v.name, &p[0])) => Some(X::Path(vec![table.into(), p[0].clone()])),
        _ => None,
    })
}
/// Cambia partes de una expresión sin consultas dentro.
fn remake(x: X, f: &dyn Fn(&X) -> Option<X>) -> X {
    if let Some(x) = f(&x) {
        return x;
    }
    let g = |x: X| remake(x, f);
    let one = |x: Box<X>| b(remake(*x, f));
    match x {
        X::Neg(a) => X::Neg(one(a)),
        X::Not(a) => X::Not(one(a)),
        X::Is(a, w) => X::Is(one(a), w),
        X::Cast(a, t) => X::Cast(one(a), t),
        X::Logic(a, l) => X::Logic(a, l.into_iter().map(g).collect()),
        X::Concat(l) => X::Concat(l.into_iter().map(g).collect()),
        X::Bin(o, a, c) => X::Bin(o, one(a), one(c)),
        X::Between(a, c, d) => X::Between(one(a), one(c), one(d)),
        X::In(a, l) => X::In(one(a), l.into_iter().map(g).collect()),
        X::Interval(a, u) => X::Interval(one(a), u),
        X::Case(a, l, o) => X::Case(a.map(one), l.into_iter().map(|(a, c)| (g(a), g(c))).collect(), o.map(one)),
        X::Call(mut c) => {
            c.args = std::mem::take(&mut c.args).into_iter().map(g).collect();
            X::Call(c)
        }
        x => x,
    }
}
fn walk_all(x: &X, f: &mut dyn FnMut(&[String]) -> Res<()>) -> Res<()> {
    let mut r = Ok(());
    walk(x, &mut |x| {
        if let (X::Path(p), Ok(())) = (x, &r) {
            r = f(p);
        }
        r.is_ok()
    });
    r
}

// ---------------------------------------------------------------- programas enteros

/// Sentencias en orden de creación, con la posición de cada cosa en su lista.
#[derive(Debug, Default)]
pub struct Programs {
    pub routines: Vec<(usize, Res<Done>)>,
    pub views: Vec<(usize, Res<Done>)>,
    pub triggers: Vec<(usize, Res<Done>)>,
}

const CLASH: &str = "#variable_conflict use_variable\n";
/// El modo normal de MySQL 8.
const MODE: &str = "SET SESSION sql_mode = 'ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION'";
const RIGHTS: &str = "MySQL ejecuta los triggers y rutinas con los permisos de quien los creó, y PostgreSQL con los de quien los usa.";

/// Cuerpo de una rutina o un trigger, con lo que hay que saber de sus nombres.
struct Text {
    decl: Vec<Decl>,
    label: Option<String>,
    body: Vec<S>,
    found: bool,
    /// Usa LAST_INSERT_ID().
    last: bool,
}

fn is_name(t: Option<&Tok>, w: &str) -> bool {
    matches!(t.map(|t| &t.t), Some(T::Word(x) | T::Name(x)) if x.eq_ignore_ascii_case(w))
}
fn is_op(t: Option<&Tok>, w: &str) -> bool {
    matches!(t.map(|t| &t.t), Some(T::Op(x)) if x == w)
}

/// Sentencias que quedan por leer, desde donde está `p`.
fn text(p: &mut P, kind: &str) -> Res<Text> {
    if is_op(p.v.get(p.i), "#") {
        if !p.words(&["#", "variable_conflict", "error"]) {
            return Err("usa una opción # de PL/pgSQL".into());
        }
    }
    let found = p.e == Postgres && p.v.iter().enumerate().any(|(i, t)| is_name(Some(t), "found") && !is_op(p.v.get(i.wrapping_sub(1)), "."));
    let last = p.v.iter().any(|t| is_name(Some(t), "last_insert_id"));
    let l = match kind {
        "lite" => p.lite()?,
        "sql" => p.body(&[])?,
        _ => vec![p.stmt()?],
    };
    if p.i < p.v.len() {
        return p.odd();
    }
    let mut l = l;
    let (label, decl, body) = if l.len() == 1 && matches!(l[0], S::Block(..)) {
        let S::Block(n, d, b) = l.remove(0) else { unreachable!() };
        (n, d, b)
    } else {
        (None, vec![], l)
    };
    Ok(Text { decl, label, body, found, last })
}

/// Quita los RETURN del final: el programa acaba ahí de todas formas.
fn trim(g: &Gen<'_>, l: &mut Vec<S>) -> Res<()> {
    match l.last_mut() {
        Some(S::Return(x)) => {
            if let Some(x) = x {
                g.back(x)?;
            }
            l.pop();
            trim(g, l)
        }
        Some(S::If(k, o)) => {
            k.iter_mut().try_for_each(|x| trim(g, &mut x.1))?;
            trim(g, o)
        }
        Some(S::Block(_, _, b)) => trim(g, b),
        _ => Ok(()),
    }
}

/// Encierra un cuerpo de PostgreSQL entre dólares que no aparezcan dentro.
fn quoted(body: &str) -> String {
    let mut tag = "$$".to_string();
    let mut i = 0;
    while body.contains(&tag) {
        i += 1;
        tag = format!("$c{i}$");
    }
    format!("{tag}\n{body}\n{tag}")
}

impl Gen<'_> {
    /// El programa entero, desde BEGIN o DECLARE hasta END.
    fn program(&mut self, t: Text) -> Res<String> {
        if t.found && self.to == Mysql {
            self.found = true;
            self.c.var("found", "_found", Kind::Bool, Kind::Bool);
        }
        self.labels.push(Label { from: t.label.clone(), out: "_todo".into(), looped: false, used: false });
        let mut out = self.block(&t.decl, &t.body, 0)?;
        let used = self.labels.pop().unwrap().used;
        if self.leaves && self.to == Mysql {
            out = format!("`_todo`: {out} `_todo`");
        }
        if used && self.to == Postgres {
            out = format!("<<_todo>>\n{out}");
        }
        if self.to == Postgres && self.c.vars_clash(&out) {
            // Las columnas van siempre con su tabla delante, así que un nombre solo es una variable
            out = CLASH.to_string() + &out;
        }
        Ok(out)
    }
}

impl Ctx {
    /// Alguna variable de este texto se llama como una columna.
    fn vars_clash(&self, sql: &str) -> bool {
        self.objs.iter().flat_map(|o| &o.cols).any(|c| {
            let q = ident(self.to, &c.to);
            sql.match_indices(&q).any(|(i, _)| {
                let after = sql[i + q.len()..].trim_start();
                !sql[..i].ends_with('.') && (after.starts_with(":=") || self.vars.iter().any(|v| v.to == q) || self.declared(&q, sql))
            })
        })
    }
    fn declared(&self, q: &str, sql: &str) -> bool {
        sql.lines().any(|l| l.trim_start().strip_prefix(q).is_some_and(|r| r.starts_with(' ') && r.ends_with(';') && !r.starts_with(" =")))
    }

    fn apart<A>(&mut self, f: impl FnOnce(&mut Ctx) -> Res<A>) -> Res<A> {
        let (vars, rows) = (std::mem::take(&mut self.vars), std::mem::take(&mut self.rows));
        let out = f(self);
        (self.vars, self.rows) = (vars, rows);
        out
    }

    /// LAST_INSERT_ID() de MySQL detrás de un INSERT de una fila: en PostgreSQL, el número que devolvió ese INSERT.
    fn last_id(&self, t: &mut Text) {
        if self.from == Mysql && self.to == Postgres && t.last && self.last_ids(&mut t.body, &mut false) {
            t.decl.insert(0, Decl::Var("_ultimo".into(), Ty::Plain("bigint".into()), None));
        }
    }
    /// `have`: ya se sabe qué fila fue la última. Lo que no se cambie se rechazará después.
    fn last_ids(&self, l: &mut [S], have: &mut bool) -> bool {
        let mut used = false;
        for s in l {
            let mut fix = |x: &mut X| {
                let y = remake(x.clone(), &|x| matches!(x, X::Call(c) if c.name == "last_insert_id" && c.args.is_empty()).then(|| X::Path(vec!["_ultimo".into()])));
                used |= *have && y != *x;
                if *have {
                    *x = y;
                }
            };
            match s {
                S::Set(_, x) | S::Return(Some(x)) | S::Raise(_, x) => fix(x),
                S::Update(_, l, c) => l.iter_mut().map(|x| &mut x.1).chain(c).for_each(fix),
                S::Delete(_, Some(x)) => fix(x),
                S::Insert(i) => {
                    i.rows.iter_mut().flatten().flatten().for_each(fix);
                    let o = self.tr().table_of(&i.into.schema, &i.into.name).ok().and_then(|o| o.cols.iter().find(|c| c.auto).cloned());
                    let Some(c) = o else {
                        *have = false;
                        continue;
                    };
                    if i.cols.iter().any(|x| x.eq_ignore_ascii_case(&c.name)) || i.cols.is_empty() || i.rows.len() != 1 || !matches!(i.on, On::Fail) {
                        *have = false;
                    } else {
                        i.ret = Some((c.name, vec!["_ultimo".into()]));
                        *have = true;
                        used = true;
                    }
                }
                S::If(l, o) => {
                    let mut all = true;
                    for x in l.iter_mut().map(|x| &mut x.1).chain([o]) {
                        let mut h = *have;
                        used |= self.last_ids(x, &mut h);
                        all &= h;
                    }
                    *have = all;
                }
                S::Block(_, _, b) => used |= self.last_ids(b, have),
                S::Loop(.., b) => {
                    let mut h = false;
                    used |= self.last_ids(b, &mut h);
                    *have = false;
                }
                S::Call(..) => *have = false,
                _ => {}
            }
        }
        used
    }

    /// Guardar una división entre cero da un error en el origen, si es MySQL. Sin saber su modo, se supone el normal.
    fn halts(&self) -> bool {
        self.from != Mysql || self.mode.is_empty() || self.mode.contains("ERROR_FOR_DIVISION_BY_ZERO") || self.mode.contains("TRADITIONAL")
    }

    // ------------------------------------------------ rutinas

    /// Traduce un procedimiento o una función y lo deja registrado para lo que lo use.
    pub fn routine(&mut self, r: &Routine) -> Res<Done> {
        if !["procedure", "function"].contains(&r.kind.as_str()) {
            return Err(match r.kind.as_str() { "event" => "es un evento programado, que solo existe en MySQL", "sequence" => "es una secuencia suelta", _ => "solo existe en su motor" }.into());
        }
        if r.create.is_empty() {
            return Err("no se puede leer su código".into());
        }
        if self.to == Sqlite {
            return Err("SQLite no tiene procedimientos ni funciones".into());
        }
        let mode = self.mode.clone();
        if let Some(m) = r.before.iter().find(|b| b.contains("sql_mode")) {
            self.mode = m.clone();
        }
        let out = self.apart(|c| c.routine_in(r));
        let loose = self.from == Mysql && !self.mode.is_empty() && !self.mode.contains("STRICT") && !self.mode.contains("TRADITIONAL");
        self.mode = mode;
        let (mut done, p) = out?;
        if loose {
            done.notes.push("Se escribió con un modo SQL no estricto: MySQL recorta los valores que no caben y el destino da un error.".into());
        }
        self.progs.retain(|x| x.from != p.from || x.params.iter().map(|p| &p.s).ne(p.params.iter().map(|p| &p.s)));
        self.progs.push(p);
        Ok(done)
    }

    fn routine_in(&mut self, r: &Routine) -> Res<(Done, Prog)> {
        let (from, to) = (self.from, self.to);
        let mut p = P::new(from, &self.mode, &r.create)?;
        let h = p.head()?;
        let kind = if from == Mysql {
            p.i = h.body;
            ""
        } else {
            if !["sql", "plpgsql"].contains(&h.lang.as_str()) {
                return Err(format!("está escrita en {}", h.lang));
            }
            p = P::new(Postgres, "", &h.text)?;
            for t in &mut p.v {
                // $1 es el primer parámetro
                if let T::Var(v) = &t.t {
                    let i = v[1..].parse::<usize>().ok().and_then(|i| h.params.get(i.wrapping_sub(1))).ok_or_else(|| format!("usa el parámetro {v}, que no existe"))?;
                    t.t = T::Name(i.1.clone());
                }
            }
            if h.lang == "sql" { "sql" } else { "" }
        };
        let void = matches!(&h.ret, Some(Ty::Plain(t)) if t == "void");
        if matches!(&h.ret, Some(Ty::Plain(t)) if t == "trigger") {
            return Err("es la función de un trigger y se traduce con él".into());
        }
        let func = h.kind == "function" && !void;
        if h.kind == "function" && h.params.iter().any(|p| p.0 > 0) {
            return Err("es una función que devuelve valores en parámetros de salida".into());
        }
        if func && h.ret.is_none() {
            return Err("es una función que no dice qué devuelve".into());
        }
        let mut t = text(&mut p, kind)?;
        if kind == "sql" && func {
            // Devuelve la primera fila de su última consulta
            let Some(S::Perform(mut q)) = t.body.pop() else { return Err("es una función SQL que no acaba en un SELECT".into()) };
            let x = match &q.body {
                Body::Select(s) if s.from.is_none() && s.cond.is_none() && s.items.len() == 1 && s.group.is_empty() && s.having.is_none() && q.limit.is_none() && q.offset.is_none() && q.with.is_empty() => s.items[0].x.clone(),
                _ => {
                    if !single(&q) && q.limit.is_none() {
                        q.limit = Some(n(1));
                    }
                    X::Sub(Box::new(q))
                }
            };
            t.body.push(S::Return(Some(x)));
        }
        let has = |w: &str| h.chars.iter().any(|c| c == w);
        let what = if func { What0::Function } else { What0::Procedure };
        self.last_id(&mut t);
        let mut g = Gen::new(self, what);
        let (mut params, mut head, mut first) = (vec![], vec![], vec![]);
        for (mode, name, ty, default) in &h.params {
            let (s, mut out_ty, mut k) = g.ty(ty)?;
            if to == Postgres && k == Kind::Int(2) {
                // f(1) no encuentra una función que pida smallint
                (out_ty, k) = ("integer".into(), Kind::Int(4));
            }
            if to == Postgres && k == Kind::Bool {
                g.note("Los parámetros TINYINT(1) pasan a BOOLEAN: al llamar hay que dar TRUE o FALSE, no 1 o 0.");
            }
            let out = g.var(name, s.clone(), k.clone())?;
            if to == Mysql {
                head.push(format!("{}{out} {out_ty}", if func { "" } else { ["IN ", "OUT ", "INOUT "][*mode as usize] }));
                if default.is_some() {
                    g.note("MySQL no tiene valores por defecto en los parámetros: quien llame tiene que darlos todos.");
                }
            } else {
                head.push(format!("{}{out} {}", ["", "OUT ", "INOUT "][*mode as usize], strip(&out_ty)));
                if out_ty.contains('(') {
                    if matches!(s, Kind::Var(_) | Kind::Char(_)) {
                        g.note("PostgreSQL no limita el largo de los textos en los parámetros.");
                    } else {
                        // PostgreSQL no recuerda los decimales de un parámetro
                        if *mode != 1 {
                            first.push(format!("{out} := {out}::{out_ty};"));
                        }
                        g.loose.push((out.clone(), out_ty.clone()));
                    }
                }
            }
            params.push(Par { name: name.clone(), mode: *mode, s, t: k, default: default.clone() });
        }
        let mut returns = String::new();
        if func {
            let (s, ty, k) = g.ty(h.ret.as_ref().unwrap())?;
            if to == Postgres && ty.contains('(') {
                if matches!(s, Kind::Var(_) | Kind::Char(_)) {
                    g.note("PostgreSQL no limita el largo del texto que devuelve una función.");
                } else {
                    g.ret_ty = Some(ty.clone());
                }
            }
            returns = format!(" RETURNS {}", if to == Postgres { strip(&ty) } else { ty });
            g.ret = Some((s, k));
        } else {
            trim(&g, &mut t.body)?;
        }
        if has("strict") && !params.is_empty() {
            let any = logic(false, h.params.iter().map(|p| X::Is(b(X::Path(vec![p.1.clone()])), What::Null)).collect());
            t.body.insert(0, S::If(vec![(any, vec![S::Return(func.then_some(X::Null))])], vec![]));
        }
        let mut body = g.program(t)?;
        if !first.is_empty() {
            // Antes que nada, también que los valores iniciales de las variables
            let (pragma, rest) = body.strip_prefix(CLASH).map_or(("", &*body), |r| (CLASH, r));
            let first = first.join("\n  ");
            body = match rest.strip_prefix("BEGIN\n") {
                Some(r) => format!("{pragma}BEGIN\n  {first}\n{r}"),
                None => format!("{pragma}BEGIN\n  {first}\n{rest};\nEND"),
            };
        }
        let invoker = if from == Mysql { has("sql security invoker") } else { !has("security definer") };
        let kind = if func || to == Postgres && h.kind == "function" { "function" } else { "procedure" };
        if void && kind == "procedure" {
            g.note("En MySQL pasa a ser un procedimiento: se llama con CALL.");
        }
        let name = (if to == Postgres { "public".to_string() } else { String::new() }, r.name.clone());
        if r.name.len() > 63 && to == Postgres {
            return Err("su nombre es demasiado largo para PostgreSQL".into());
        }
        let full = sql_name(to, &name.0, &name.1);
        let args = head.join(", ");
        let up = kind.to_uppercase();
        let (sql, drop) = if to == Mysql {
            let mut l = String::new();
            if func {
                l += if !g.writes.is_empty() {
                    g.note("Es una función que cambia datos: si el servidor MySQL guarda el registro binario, solo deja crearla con log_bin_trust_function_creators activado.");
                    "\nMODIFIES SQL DATA"
                } else if g.reads || g.impure {
                    "\nREADS SQL DATA"
                } else {
                    "\nDETERMINISTIC\nNO SQL"
                };
            }
            if invoker {
                l += "\nSQL SECURITY INVOKER";
            }
            (format!("CREATE {up} {full}({args}){returns}{l}\n{body}"), format!("DROP {up} IF EXISTS {full}"))
        } else {
            if !invoker {
                g.note(RIGHTS);
            }
            let pure = func && has("deterministic") && !g.reads && !g.impure && g.writes.is_empty();
            let types = head.iter().zip(&params).filter(|x| x.1.mode != 1).map(|(h, p)| h.rsplit_once(&g.q(&p.name)).map_or("", |x| x.1).trim().to_string()).collect::<Vec<_>>().join(", ");
            (format!("CREATE {up} {full}({args}){returns}\nLANGUAGE plpgsql{}\nAS {}", if pure { " IMMUTABLE" } else { "" }, quoted(&body)), format!("DROP {up} IF EXISTS {full}({types})"))
        };
        let (ret, notes, uses, writes) = (g.ret.take(), std::mem::take(&mut g.notes), std::mem::take(&mut g.uses), std::mem::take(&mut g.writes));
        let twice = self.progs.iter().any(|p| p.to.1.eq_ignore_ascii_case(&r.name) && p.from != (r.schema.clone(), r.name.clone())) || self.progs.iter().any(|p| p.from.1 == r.name && p.from.0 == r.schema && p.params.iter().map(|x| &x.s).ne(params.iter().map(|x| &x.s)));
        if twice && to == Mysql {
            return Err("hay varias con el mismo nombre, y MySQL no lo permite".into());
        }
        let done = Done { sql: sql.clone(), stmts: vec![sql], drop: vec![drop], before: if to == Mysql { vec![MODE.into()] } else { vec![] }, notes, uses, writes: writes.clone(), to: name.clone(), ..Default::default() };
        Ok((done, Prog { kind: kind.into(), from: (r.schema.clone(), r.name.clone()), to: name, params, ret, writes }))
    }

    // ------------------------------------------------ triggers

    /// Traduce un trigger. En PostgreSQL son una función y un trigger; uno con varios sucesos son varios en los demás.
    pub fn trigger(&mut self, t: &Trigger) -> Res<Done> {
        self.apart(|c| c.trigger_in(t)).map(|x| x.0)
    }

    /// Además, la tabla del destino y los sucesos que lo activan.
    #[allow(clippy::type_complexity)]
    fn trigger_in(&mut self, t: &Trigger) -> Res<(Done, (String, Vec<String>))> {
        let (from, to) = (self.from, self.to);
        let mut p = P::new(from, &self.mode, t.create.last().ok_or("no se puede leer su código")?)?;
        let o = self.tr().table_of(&t.schema, &t.table)?.clone();
        if from == Postgres {
            whole_rows(&mut p, &o);
        }
        let h = p.trig()?;
        let mut code = None;
        if from == Postgres {
            let mut f = P::new(Postgres, "", t.create.first().filter(|_| t.create.len() > 1).ok_or("no se conoce su función")?)?;
            let f = f.head()?;
            if f.lang != "plpgsql" {
                return Err(format!("su función está escrita en {}", f.lang));
            }
            code = Some(P::new(Postgres, "", &f.text)?);
        }
        if h.timing == "INSTEAD OF" && to == Mysql {
            return Err("es INSTEAD OF, sobre una vista, y MySQL no lo tiene".into());
        }
        let toks = code.as_ref().map_or(&p.v, |c| &c.v);
        // Lo que NEW aún no tiene antes de guardar la fila
        if h.timing == "BEFORE" {
            for (i, _) in toks.iter().enumerate().filter(|(i, t)| is_name(Some(t), "new") && is_op(toks.get(i + 1), ".")) {
                let Some(T::Word(c) | T::Name(c)) = toks.get(i + 2).map(|t| &t.t) else { continue };
                let Some(c) = o.cols.iter().find(|x| x.name.eq_ignore_ascii_case(c)) else { continue };
                if c.auto && h.events.iter().any(|e| e == "INSERT") {
                    return Err(format!("usa NEW.{} antes de guardar la fila, y cada motor le da su número en un momento distinto", c.name));
                }
                if c.gen {
                    return Err(format!("usa NEW.{} antes de guardar la fila, y es una columna que calcula el motor", c.name));
                }
            }
        }
        let mut notes: Vec<String> = vec![];
        if h.timing == "AFTER" && (from == Postgres) != (to == Postgres) {
            let skip = if from == Postgres { 0 } else { p.i };
            let again = toks.iter().enumerate().skip(skip).any(|(i, t)| is_name(Some(t), &o.from.1) && !is_op(toks.get(i + 1), "."));
            if again {
                notes.push("PostgreSQL ejecuta los triggers AFTER al acabar la sentencia y los demás tras cada fila: si se cambian varias a la vez, lo que este lee de su propia tabla puede variar a mitad de camino.".into());
            }
        }
        if from == Mysql && to == Postgres || from == Postgres && to == Mysql {
            notes.push(RIGHTS.into());
        }
        let mut base = t.name.clone();
        if self.repeated.contains(&base) {
            base = format!("{}_{base}", t.table);
        }
        let table = sql_name(to, &o.to.0, &o.to.1);
        let mut done = Done { to: (if to == Postgres { "public".into() } else { String::new() }, base.clone()), ..Default::default() };
        let start = p.i;
        for ev in &h.events {
            self.vars.clear();
            self.rows.clear();
            if ev != "DELETE" {
                self.row("new", "NEW", (&o.from.0, &o.from.1))?;
            }
            if ev != "INSERT" {
                self.row("old", "OLD", (&o.from.0, &o.from.1))?;
            }
            let mut p = match &code {
                Some(c) => P { e: Postgres, pipes: true, sql: c.sql.clone(), v: known_words(&c.v, ev, &h, t), i: 0, depth: 0 },
                None => {
                    let mut q = P::new(from, &self.mode, t.create.last().unwrap())?;
                    q.i = start;
                    q
                }
            };
            if from == Postgres {
                whole_rows(&mut p, &o);
            }
            let mut x = text(&mut p, if from == Sqlite { "lite" } else { "" })?;
            x.body = settled(std::mem::take(&mut x.body));
            if from == Postgres && !returns(&x.body) {
                return Err("puede acabar sin RETURN, y PostgreSQL da entonces un error".into());
            }
            if x.found && to == Sqlite {
                return Err("mira con FOUND si la última sentencia encontró filas, y SQLite no lo sabe".into());
            }
            self.last_id(&mut x);
            let of: Vec<String> = if ev != "UPDATE" { vec![] } else { h.of.iter().map(|c| o.cols.iter().find(|x| eq(from, &x.name, c)).map(|x| x.to.clone()).ok_or_else(|| format!("vigila la columna «{c}», que no está en los dos lados"))).collect::<Res<_>>()? };
            let mut g = Gen::new(self, What0::Trigger);
            (g.timing, g.event, g.table) = (h.timing, ev.clone(), o.to.clone());
            trim(&g, &mut x.body)?;
            let name = if h.events.len() > 1 && to != Postgres { format!("{base}_{}", ev.to_lowercase()) } else { base.clone() };
            if to == Postgres && name.len() > 60 || name.chars().count() > 64 && to == Mysql {
                return Err("su nombre es demasiado largo para el destino".into());
            }
            let on = format!("{} {ev}{} ON {table}\nFOR EACH ROW", h.timing, if of.is_empty() || to == Mysql { String::new() } else { format!(" OF {}", of.iter().map(|c| ident(to, c)).collect::<Vec<_>>().join(", ")) });
            if to == Sqlite {
                let when = h.when.as_ref().map(|w| g.cond(w)).transpose()?;
                g.labels.push(Label { from: x.label.clone(), out: String::new(), looped: false, used: false });
                g.flatten(&[S::Block(None, x.decl, x.body)])?;
                if g.flat.is_empty() {
                    g.flat.push("SELECT NULL;".into());
                }
                if g.flat.iter().any(|l| l.starts_with("SELECT RAISE(ABORT, ") && !l.starts_with("SELECT RAISE(ABORT, '") || l.contains("RAISE(ABORT, '") && l.contains(" || ")) {
                    g.note("Arma el mensaje del error con un cálculo: hace falta SQLite 3.47 o posterior para abrir el archivo.");
                }
                let code = g.flat.iter().map(|l| format!("  {}\n", l.replace('\n', "\n  "))).collect::<String>();
                done.stmts.push(format!("CREATE TRIGGER {} {on}{}\nBEGIN\n{code}END", ident(to, &name), when.map(|w| format!("\nWHEN {w}")).unwrap_or_default()));
                done.drop.push(format!("DROP TRIGGER IF EXISTS {}", ident(to, &name)));
            } else {
                let mut conds = vec![];
                if to == Mysql && !of.is_empty() {
                    g.note("MySQL no sabe qué columnas nombra un UPDATE: el trigger actúa cuando su valor cambia, no solo por nombrarlas.");
                    let l = of.iter().map(|c| {
                        let k = o.cols.iter().find(|x| x.to == *c).unwrap();
                        let c = ident(to, c);
                        // Con mayúsculas distintas también es un cambio
                        if cl(&k.t) == C::Text { format!("NOT (CAST(OLD.{c} AS BINARY) <=> CAST(NEW.{c} AS BINARY))") } else { format!("NOT (OLD.{c} <=> NEW.{c})") }
                    });
                    conds.push(l.collect::<Vec<_>>().join(" OR "));
                }
                if let Some(w) = &h.when {
                    conds.push(g.cond(w)?);
                }
                if !conds.is_empty() {
                    let c = if conds.len() == 1 { conds.remove(0) } else { format!("({}) AND ({})", conds[0], conds[1]) };
                    let body = std::mem::take(&mut x.body);
                    let inner = if x.decl.is_empty() { body } else { vec![S::Block(x.label.take(), std::mem::take(&mut x.decl), body)] };
                    x.body = vec![S::If(vec![(X::Raw(c), inner)], vec![])];
                }
                let end = !matches!(x.body.last(), Some(S::Raise(..)));
                let mut body = g.program(x)?;
                if to == Mysql {
                    done.stmts.push(format!("CREATE TRIGGER {} {on}\n{body}", ident(to, &name)));
                    done.drop.push(format!("DROP TRIGGER IF EXISTS {}", ident(to, &name)));
                } else {
                    if end {
                        body = format!("{}  RETURN {};\nEND", body.strip_suffix("END").unwrap(), g.row_back());
                    }
                    let f = sql_name(to, "public", &format!("{name}_tg"));
                    done.stmts.push(format!("CREATE FUNCTION {f}() RETURNS trigger\nLANGUAGE plpgsql\nAS {}", quoted(&body)));
                    done.stmts.push(format!("CREATE TRIGGER {} {on}\nEXECUTE FUNCTION {f}()", ident(to, &name)));
                    done.drop.push(format!("DROP TRIGGER IF EXISTS {} ON {table}", ident(to, &name)));
                    done.drop.push(format!("DROP FUNCTION IF EXISTS {f}()"));
                }
            }
            if to == Mysql && g.writes.iter().any(|w| w.0.eq_ignore_ascii_case(&o.to.1)) {
                return Err(format!("cambia «{}», la misma tabla que lo activa, a través de una rutina, y MySQL no lo permite", o.to.1));
            }
            notes.extend(std::mem::take(&mut g.notes));
            done.uses.append(&mut g.uses);
            done.writes.append(&mut g.writes);
            done.names.push(name);
        }
        for x in notes {
            if !done.notes.contains(&x) {
                done.notes.push(x);
            }
        }
        done.before = if to == Mysql { vec![MODE.into()] } else { vec![] };
        done.sql = done.stmts.join(";\n");
        Ok((done, (o.to.1, h.events)))
    }

    // ------------------------------------------------ todo junto

    /// Traduce vistas (esquema, nombre, CREATE VIEW), rutinas y triggers, sabiendo quién usa a quién.
    /// Se crean en este orden: `routines`, `views` y `triggers`, cada lista en el suyo.
    pub fn programs(&mut self, views: &[(String, String, String)], routines: &[Routine], triggers: &[Trigger]) -> Programs {
        let mut out = Programs::default();
        let (mut lv, mut lr): (Vec<usize>, Vec<usize>) = ((0..views.len()).collect(), (0..routines.len()).collect());
        // Las funciones de los triggers van con ellos
        lr.retain(|i| !(self.from == Postgres && P::new(Postgres, "", &routines[*i].create).and_then(|mut p| p.head()).is_ok_and(|h| matches!(h.ret, Some(Ty::Plain(t)) if t == "trigger"))));
        if self.from == Postgres && self.to == Mysql {
            // Ninguna: una llamada podría acabar en la otra
            let twin = |i: usize| routines.iter().enumerate().any(|(j, r)| j != i && r.kind == routines[i].kind && r.name.eq_ignore_ascii_case(&routines[i].name));
            lr.retain(|i| {
                if twin(*i) {
                    out.routines.push((*i, Err("hay varias con el mismo nombre, y MySQL no lo permite".into())));
                }
                !twin(*i)
            });
        }
        loop {
            let before = lv.len() + lr.len();
            let (mut fr, mut fv) = (vec![], vec![]);
            for i in lr {
                match self.routine(&routines[i]) { Ok(d) => out.routines.push((i, Ok(d))), Err(m) => fr.push((i, m)) }
            }
            for i in lv {
                match self.view(&views[i].0, &views[i].1, &views[i].2) { Ok(d) => out.views.push((i, Ok(d))), Err(m) => fv.push((i, m)) }
            }
            if fr.len() + fv.len() == before || fr.is_empty() && fv.is_empty() {
                out.routines.extend(fr.into_iter().map(|(i, m)| (i, Err(m))));
                out.views.extend(fv.into_iter().map(|(i, m)| (i, Err(m))));
                break;
            }
            (lr, lv) = (fr.into_iter().map(|x| x.0).collect(), fv.into_iter().map(|x| x.0).collect());
        }
        let mut order: Vec<usize> = (0..triggers.len()).collect();
        if self.from == Postgres {
            self.repeated = triggers.iter().enumerate().filter(|(i, t)| triggers[..*i].iter().any(|o| o.name.eq_ignore_ascii_case(&t.name))).map(|x| x.1.name.clone()).collect();
            // PostgreSQL los ejecuta por orden alfabético y MySQL por el de creación
            order.sort_by(|a, c| triggers[*a].name.cmp(&triggers[*c].name));
        }
        let mut on: Vec<(usize, String, Vec<String>)> = vec![];
        for i in order {
            let r = self.apart(|c| c.trigger_in(&triggers[i]));
            out.triggers.push((i, r.map(|(d, (t, ev))| {
                on.push((i, t, ev));
                d
            })));
        }
        self.cycles(&mut out.triggers, &on);
        // Varios triggers para lo mismo: en MySQL quedan en su orden; en los demás no siempre
        for (i, t, ev) in &on {
            let peers: Vec<usize> = on.iter().filter(|o| o.1 == *t && o.2.iter().any(|e| ev.contains(e))).map(|o| o.0).collect();
            let sorted = peers.windows(2).all(|w| triggers[w[0]].name < triggers[w[1]].name);
            let kept = match (self.from, self.to) { (Postgres, Mysql) => true, (Mysql, Postgres) => sorted, _ => false };
            if peers.len() > 1 && !kept {
                if let Some((_, Ok(d))) = out.triggers.iter_mut().find(|x| x.0 == *i) {
                    d.notes.push("La tabla tiene varios triggers para lo mismo, y en el destino pueden ejecutarse en otro orden.".into());
                }
            }
        }
        out
    }

    /// Un trigger que, a través de otros, vuelve a donde empezó: MySQL da un error, SQLite corta la vuelta y PostgreSQL sigue.
    fn cycles(&self, l: &mut [(usize, Res<Done>)], on: &[(usize, String, Vec<String>)]) {
        let same = |a: &str, c: &str| if self.to == Postgres { a == c } else { a.eq_ignore_ascii_case(c) };
        let writes = |i: usize| l.iter().find(|x| x.0 == i).and_then(|x| x.1.as_ref().ok()).map(|d| d.writes.clone()).unwrap_or_default();
        let mut bad = vec![];
        for (i, t, ev) in on {
            let mut seen = writes(*i);
            let mut k = 0;
            while k < seen.len() {
                let (table, event) = seen[k].clone();
                for (j, _, _) in on.iter().filter(|o| same(&o.1, &table) && o.2.contains(&event)) {
                    for w in writes(*j) {
                        if !seen.contains(&w) {
                            seen.push(w);
                        }
                    }
                }
                k += 1;
            }
            if seen.iter().any(|w| same(&w.0, t) && (self.to == Mysql || ev.contains(&w.1))) {
                bad.push(*i);
            }
        }
        for x in l.iter_mut().filter(|x| bad.contains(&x.0) && x.1.is_ok()) {
            x.1 = Err(if self.to == Mysql { "acaba cambiando otra vez su propia tabla a través de otros triggers, y MySQL no lo permite".into() } else { "acaba activándose otra vez a través de otros triggers, y cada motor corta esa vuelta de otra forma".into() });
        }
    }

    // ------------------------------------------------ comparar

    /// Forma normal de las sentencias que crean una rutina o uno o varios triggers en el destino.
    pub fn canon_program(&self, l: &[String]) -> Vec<String> {
        let e = self.to;
        let raw = |s: &String| format!("tal cual {}", s.trim());
        let mut funcs: Vec<(String, String, &String, bool)> = vec![];
        let mut out = vec![];
        for s in l {
            let head = P::new(e, "", s).and_then(|mut p| {
                let trigger = p.v.iter().take_while(|t| !matches!(&t.t, T::Op(o) if o == "(")).any(|t| matches!(&t.t, T::Word(w) if w.eq_ignore_ascii_case("TRIGGER")));
                if trigger { self.canon_trigger(&mut p, &funcs) } else { self.canon_routine(&mut p) }
            });
            match head {
                Ok((name, text, true)) => funcs.push((name, text, s, false)),
                Ok((name, text, false)) => {
                    if let Some(f) = funcs.iter_mut().find(|f| f.0 == name) {
                        f.3 = true;
                    }
                    out.push(text);
                }
                Err(_) => out.push(raw(s)),
            }
        }
        // La función de un trigger sola no es un trigger
        out.extend(funcs.iter().filter(|f| !f.3).map(|f| raw(f.2)));
        out.sort();
        out
    }

    /// Dice si dos definiciones del destino son la misma. Solo perdona espacios, comentarios, mayúsculas de palabras sueltas, cómo escribe la cabecera cada servidor y lo que iguala `tidy`.
    pub fn same_program(&self, a: &[String], b: &[String]) -> bool {
        !a.is_empty() && !b.is_empty() && (a == b || self.canon_program(a) == self.canon_program(b))
    }

    /// La tabla está en `public` y ningún otro esquema tiene una que se llame igual.
    fn ours(&self, t: &str) -> bool {
        let mut l = self.objs.iter().filter(|o| o.to.1 == t).peekable();
        l.peek().is_some() && l.all(|o| o.to.0 == "public")
    }

    fn canon_type(&self, t: &Ty) -> String {
        match t {
            Ty::Plain(t) if self.to == Postgres => strip(t),
            // El ancho de un entero no cambia nada
            Ty::Plain(t) if t.contains("int(") && !t.starts_with("tinyint(1)") => t.split('(').next().unwrap().to_string() + t.split_once(')').map_or("", |x| x.1),
            t => format!("{t:?}"),
        }
    }

    /// Su nombre, su forma y si es la función de un trigger.
    fn canon_routine(&self, p: &mut P) -> Res<(String, String, bool)> {
        let e = p.e;
        let h = p.head()?;
        // Nombre: lo que hay justo antes del primer paréntesis
        let k = p.v.iter().position(|t| matches!(&t.t, T::Op(o) if o == "(")).ok_or("sin parámetros")?;
        let word = |t: Option<&Tok>| match t.map(|t| &t.t) { Some(T::Word(w)) if e == Postgres => w.to_lowercase(), Some(T::Word(w) | T::Name(w)) => w.clone(), _ => String::new() };
        let schema = if is_op(p.v.get(k.wrapping_sub(2)), ".") { word(p.v.get(k.wrapping_sub(3))) } else { String::new() };
        let schema = if schema == "public" || e == Mysql && schema.eq_ignore_ascii_case(&self.dbs.1) { String::new() } else { schema };
        let name = word(k.checked_sub(1).and_then(|k| p.v.get(k)));
        let full = format!("{schema}.{}", if e == Mysql { name.to_lowercase() } else { name.clone() });
        let vars: Vec<String> = h.params.iter().map(|p| p.1.clone()).chain([name.clone()]).collect();
        // Con otro `search_path`, una tabla sin esquema puede no ser la de `public`
        let path = h.chars.iter().any(|c| c.contains("search_path"));
        let body = match e {
            Postgres => tidy(e, pieces(e, &P::new(e, "", &h.text)?.v), &vars, &|t| !path && self.ours(t)),
            _ => tidy(e, pieces(e, &p.v[h.body..]), &vars, &|_| false),
        };
        if matches!(&h.ret, Some(Ty::Plain(t)) if t == "trigger") {
            return Ok((full, format!("{} {:?} {body}", h.lang, h.chars), true));
        }
        let params: Vec<String> = h.params.iter().map(|(m, n, t, d)| {
            let d = d.as_ref().map(|d| {
                let x = if let X::Cast(x, _) = d { if matches!(**x, X::Str(_) | X::Num(_) | X::Null) { x } else { d } } else { d };
                show(e, x)
            });
            format!("{m} {} {} {d:?}", if e == Mysql { n.to_lowercase() } else { n.clone() }, self.canon_type(t))
        }).collect();
        Ok((full.clone(), format!("{} {full} {params:?} {:?} {} {:?} {body}", h.kind, h.ret.as_ref().map(|t| self.canon_type(t)), h.lang, h.chars), false))
    }

    fn canon_trigger(&self, p: &mut P, funcs: &[(String, String, &String, bool)]) -> Res<(String, String, bool)> {
        let e = p.e;
        let mut h = p.trig()?;
        h.events.sort();
        h.of.sort();
        if h.table.0 == "public" || e != Postgres && h.table.0.eq_ignore_ascii_case(&self.dbs.1) || e == Sqlite && h.table.0 == "main" {
            h.table.0.clear();
        }
        let mut f = String::new();
        let body = if e == Postgres {
            let last = h.func.last().cloned().unwrap_or_default();
            f = format!("{}.{last}", h.func.first().filter(|s| h.func.len() > 1 && *s != "public").cloned().unwrap_or_default());
            let body = funcs.iter().find(|x| x.0 == f).ok_or("falta su función")?.1.clone();
            // Lo que devuelve un AFTER no se usa
            if h.timing == "AFTER" { ["new", "old"].iter().fold(body, |b, w| b.replace(&format!(" return {w} Op(\";\")"), " return null Op(\";\")")) } else { body }
        } else {
            tidy(e, pieces(e, &p.v[p.i..]), &[], &|_| false)
        };
        let when = h.when.as_ref().map(|w| show(e, w));
        Ok((f, format!("trigger {} {} {:?} {:?} {:?} {when:?} {:?} {body}", h.name, h.timing, h.events, h.of, h.table, h.args), false))
    }
}

/// Tipo sin su longitud, que PostgreSQL no guarda en parámetros ni resultados.
fn strip(t: &str) -> String {
    match (t.find('('), t.find(')')) { (Some(a), Some(z)) if a < z => format!("{}{}", &t[..a], &t[z + 1..]), _ => t.into() }
}

const SPECIAL: &str = " current_date current_time current_timestamp current_user current_role current_schema current_catalog session_user user localtime localtimestamp utc_date utc_time utc_timestamp true false null default distinct all found new old ";

/// Las piezas de un cuerpo. Un nombre entre comillas es el mismo sin ellas, salvo que sin ellas sea otra cosa.
fn pieces(e: Engine, v: &[Tok]) -> Vec<String> {
    let v = if is_op(v.last(), ";") { &v[..v.len() - 1] } else { v };
    let one = |t: &Tok| match &t.t {
        T::Word(w) => w.to_lowercase(),
        T::Name(w) => {
            let l = w.to_lowercase();
            let plain = w.chars().all(|c| c.is_alphanumeric() || c == '_') && (e != Postgres || l == *w) && !SPECIAL.contains(&format!(" {l} ")) && !STOP.contains(&format!(" {} ", w.to_uppercase()));
            if plain { l } else { format!("{:?}", T::Name(w.clone())) }
        }
        t => format!("{t:?}"),
    };
    v.iter().map(one).collect()
}

/// Trozos separados por comas, sin contar las que van entre paréntesis.
fn commas(v: &[String]) -> Vec<&[String]> {
    let mut depth = 0;
    v.split(|t| {
        depth += i32::from(t == "Op(\"(\")") - i32::from(t == "Op(\")\")");
        depth == 0 && t == "Op(\",\")"
    }).collect()
}

/// Deja igual lo que se escribe de varias formas y es lo mismo, que es lo que cambia al traducir de ida y vuelta.
/// `vars` son los parámetros y el nombre de la rutina; `ours`, si una tabla de `public` no se confunde con otra.
fn tidy(e: Engine, mut v: Vec<String>, vars: &[String], ours: &dyn Fn(&str) -> bool) -> String {
    let [open, close, comma, dot, eq, end] = ["Op(\"(\")", "Op(\")\")", "Op(\",\")", "Op(\".\")", "Op(\"=\")", "Op(\";\")"];
    let is = |t: Option<&String>, l: &[&str]| t.is_some_and(|t| l.contains(&t.as_str()));
    let word = |t: &str| !t.contains('(');
    // BEGIN … END sin declaraciones ni etiqueta es lo que lleva dentro
    if e == Mysql && is(v.first(), &["begin"]) && !is(v.get(1), &["declare"]) && is(v.last(), &["end"]) {
        v = v[1..v.len() - 1].to_vec();
        if is(v.last(), &[end]) {
            v.pop();
        }
    }
    let mut i = 0;
    while i < v.len() {
        if e != Postgres && v[i] == "ifnull" && is(v.get(i + 1), &[open]) {
            v[i] = "coalesce".into();
        }
        // `public.tabla`, donde solo puede ir una tabla
        if e == Postgres && is(v.get(i), &["from", "into", "update", "join"]) && is(v.get(i + 1), &["public"]) && is(v.get(i + 2), &[dot]) && v.get(i + 3).is_some_and(|t| ours(t)) {
            v.drain(i + 1..i + 3);
        }
        // Paréntesis alrededor de toda la condición
        if is(v.get(i), &["where", "if", "when", "while"]) && is(v.get(i + 1), &[open]) {
            let mut depth = 0;
            let z = (i + 1..v.len()).find(|k| {
                depth += i32::from(v[*k] == open) - i32::from(v[*k] == close);
                depth == 0
            });
            let after: &[&str] = match v[i].as_str() { "where" => &[end, close], "while" => &["do", "loop"], _ => &["then"] };
            if let Some(z) = z.filter(|z| if *z + 1 == v.len() { v[i] == "where" } else { is(v.get(z + 1), after) }) {
                v.remove(z);
                v.remove(i + 1);
                continue;
            }
        }
        i += 1;
    }
    // Nombres que pueden ser variables: todo lo que hay en las declaraciones, por si acaso
    let mut known: Vec<String> = vars.iter().map(|n| n.to_lowercase()).collect();
    let mut inside = false;
    for (i, t) in v.iter().enumerate() {
        inside = (inside || t == "declare") && t != if e == Postgres { "begin" } else { end };
        if inside || i > 0 && ["for", "Op(\"<<\")"].contains(&v[i - 1].as_str()) {
            known.push(t.clone());
        }
    }
    let first = |s: &[String], w: &str| (0..s.len()).find(|i| s[*i] == w && (*i == 0 || ["then", "else", "do", "begin", "loop", "repeat"].contains(&s[i - 1].as_str())));
    let each = |s: &[String]| -> Vec<String> {
        let mut s = s.to_vec();
        // `tabla.columna` cuando la sentencia no nombra otra tabla y la columna no puede ser una variable
        let tables: Vec<usize> = (1..s.len()).filter(|i| ["from", "join", "straight_join", "using", "into"].contains(&s[i - 1].as_str()) || s[i - 1] == "update" && !is(s.get(i.wrapping_sub(2)), &["key"]) && s[*i] != "set").collect();
        let has = |w: &str| s.iter().any(|t| t == w);
        // En estas la columna sola sería ambigua
        let twice = e == Postgres && has("conflict") || has("duplicate") && has("as");
        if let ([k], false) = (&tables[..], twice) {
            let t = s[*k].clone();
            let list = commas(s[k + 1..].split(|t| ["where", "set", "order", "group", "limit"].contains(&t.as_str())).next().unwrap_or(&[])).len() > 1;
            let mut i = k + 1;
            while word(&t) && !list && !known.contains(&t) && i + 2 < s.len() {
                let c = &s[i + 2];
                let plain = word(c) && !known.contains(c) && !c.starts_with("tg_") && !SPECIAL.contains(&format!(" {c} ")) && !STOP.contains(&format!(" {} ", c.to_uppercase()));
                if s[i] == t && s[i + 1] == dot && plain && s[i - 1] != dot && !is(s.get(i + 3), &[open, dot]) {
                    s.drain(i..i + 2);
                }
                i += 1;
            }
        }
        if e != Mysql {
            return s;
        }
        // INSERT … SET a = 1 es INSERT … (a) VALUES (1)
        if let Some(i) = first(&s, "insert").filter(|_| !s.iter().any(|t| t == "duplicate")) {
            if let Some(k) = (i + 2..s.len().min(i + 5)).find(|k| s[*k] == "set" && s[i..*k].iter().all(|t| word(t))) {
                let l = commas(&s[k + 1..]);
                if l.iter().all(|p| p.len() > 2 && word(&p[0]) && p[1] == eq) {
                    let join = |f: &dyn Fn(&[String]) -> Vec<String>| l.iter().map(|p| f(p)).collect::<Vec<_>>().join(&comma.to_string());
                    let (cols, vals) = (join(&|p| p[..1].to_vec()), join(&|p| p[2..].to_vec()));
                    let one = |t: &str| vec![t.to_string()];
                    return [s[..k].to_vec(), one(open), cols, one(close), one("values"), one(open), vals, one(close)].concat();
                }
            }
        }
        // SET a = 1, b = 2 son dos SET
        if let Some(k) = first(&s, "set") {
            let l = commas(&s[k + 1..]);
            if l.iter().all(|p| p.len() > 2 && word(&p[0]) && [eq, dot].contains(&p[1].as_str())) {
                return [s[..k].to_vec(), l.iter().map(|p| [&["set".to_string()], *p].concat()).collect::<Vec<_>>().join(&end.to_string())].concat();
            }
        }
        s
    };
    v.split(|t| t == end).map(|s| each(s).join(" ")).collect::<Vec<_>>().join(&format!(" {end} "))
}

/// `old.* IS DISTINCT FROM new.*` es comparar todas las columnas.
fn whole_rows(p: &mut P, o: &Obj) {
    let (e, v) = (p.e, &p.v);
    let row = |i: usize| -> Option<(&str, usize)> {
        let w = ["old", "new"].into_iter().find(|w| is_name(v.get(i), w))?;
        Some((w, if is_op(v.get(i + 1), ".") && is_op(v.get(i + 2), "*") { 3 } else if is_op(v.get(i + 1), ".") { return None } else { 1 }))
    };
    let hit = (0..v.len()).find_map(|i| {
        let (a, n) = row(i)?;
        let not = is_name(v.get(i + n + 1), "not");
        let k = i + n + 1 + usize::from(not);
        let (c, m) = row(k + 2).filter(|_| is_name(v.get(i + n), "is") && is_name(v.get(k), "distinct") && is_name(v.get(k + 1), "from"))?;
        (a != c).then_some((i, k + 2 + m, not))
    });
    let Some((i, z, not)) = hit.filter(|_| o.whole && !o.cols.is_empty()) else { return };
    let l: Vec<String> = o.cols.iter().map(|c| format!("OLD.{0} IS {1}DISTINCT FROM NEW.{0}", ident(e, &c.name), if not { "NOT " } else { "" })).collect();
    // Las piezas apuntan a su texto, que se añade al final
    let (text, at) = (format!("({})", l.join(if not { " AND " } else { " OR " })), p.sql.len());
    let Ok(mut t) = lex(e, &text) else { return };
    t.iter_mut().for_each(|t| (t.at, t.end) = (t.at + at, t.end + at));
    p.sql += &text;
    p.v.splice(i..z, t);
    whole_rows(p, o);
}

/// Pone el valor de TG_OP y compañía, que en cada copia del trigger es fijo.
fn known_words(v: &[Tok], ev: &str, h: &Trig, t: &Trigger) -> Vec<Tok> {
    let mut out: Vec<Tok> = vec![];
    let mut i = 0;
    while i < v.len() {
        let mut k = v[i].clone();
        if let (T::Word(w), false) = (&v[i].t, is_op(i.checked_sub(1).and_then(|i| v.get(i)), ".")) {
            let s = match w.to_ascii_uppercase().as_str() {
                "TG_OP" => Some(ev.to_string()),
                "TG_WHEN" => Some(h.timing.into()),
                "TG_LEVEL" => Some("ROW".into()),
                "TG_NAME" => Some(t.name.clone()),
                "TG_TABLE_NAME" | "TG_RELNAME" => Some(t.table.clone()),
                "TG_TABLE_SCHEMA" => Some(if t.schema.is_empty() { "public".into() } else { t.schema.clone() }),
                "TG_NARGS" => {
                    k.t = T::Num(h.args.len().to_string());
                    None
                }
                "TG_ARGV" => match (v.get(i + 2).map(|t| &t.t), is_op(v.get(i + 1), "["), is_op(v.get(i + 3), "]")) {
                    (Some(T::Num(n)), true, true) => n.parse::<usize>().ok().and_then(|n| h.args.get(n)).cloned().inspect(|_| i += 3),
                    _ => None,
                },
                _ => None,
            };
            if let Some(s) = s {
                k.t = T::Str(s);
            }
        }
        out.push(k);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        compare::{model, Model, Side},
        db::Conn,
        dialect::tests::{alike, clean, context, fresh},
        
    };

    fn base(k: &str) -> Vec<&'static str> {
        match k {
            "my" => vec![
                "create table item (id int primary key auto_increment, nombre varchar(40) not null, precio decimal(10,2), cant int, activo tinyint(1) not null default 1, alta datetime, nota text)",
                "create table bit (id int primary key auto_increment, que varchar(20), item_id int, texto varchar(200), n int, valor decimal(12,2))",
                "create table total (id int primary key, n int, suma decimal(14,2))",
                "create view caros as select id, nombre, precio from item where precio > 5",
            ],
            "pg" => vec![
                "create table item (id serial primary key, nombre varchar(40) not null, precio numeric(10,2), cant int, activo boolean not null default true, alta timestamp, nota text)",
                "create table bit (id serial primary key, que varchar(20), item_id int, texto varchar(200), n int, valor numeric(12,2))",
                "create table total (id int primary key, n int, suma numeric(14,2))",
                "create view caros as select id, nombre, precio from item where precio > 5",
            ],
            _ => vec![
                "create table item (id integer primary key autoincrement, nombre varchar(40) not null, precio decimal(10,2), cant int, activo boolean not null default 1, alta datetime, nota text)",
                "create table bit (id integer primary key autoincrement, que varchar(20), item_id int, texto varchar(200), n int, valor decimal(12,2))",
                "create table total (id integer primary key, n int, suma decimal(14,2))",
                "create view caros as select id, nombre, precio from item where precio > 5",
            ],
        }
    }

    /// Cambios que se repiten igual en los dos lados.
    const OPS: &[&str] = &[
        "insert into item (nombre, precio, cant, nota) values ('uno', 10.50, 3, 'x')",
        "insert into item (nombre, precio, cant) values ('dos', 2.25, 0), ('TRES', null, null), ('cuatro', 100, 7)",
        "insert into item (nombre, precio, cant) values ('malo', -1, 1)",
        "insert into item (nombre, precio, cant) values ('Ñu''s', 5, -4)",
        "insert into item (nombre, precio, cant, activo) values ('', 6.66, 6, false)",
        "update item set precio = precio * 2 where id = 1",
        "update item set cant = cant + 1",
        "update item set nota = null, nombre = 'uno bis' where id = 1",
        "update item set nota = 'igual' where id = 2",
        "update item set precio = -5 where id = 2",
        "update item set activo = false, cant = 50 where id = 4",
        "delete from item where id = 1",
        "delete from item where cant > 1000",
        "delete from item where nombre in ('dos', 'DOS')",
        "delete from item",
    ];

    /// Qué debe rechazarse («li=bucles;my=…»), sentencias que lo crean y qué se ejecuta después. Sin nada, `OPS`.
    type Case = (&'static str, &'static [&'static str], &'static [&'static str]);

    fn cases(k: &str) -> Vec<Case> {
        match k {
            "my" => vec![
                ("", &["create trigger t1 after insert on item for each row insert into bit (que, item_id, texto, valor) values ('alta', new.id, concat('nuevo ', new.nombre), new.precio)"], &[]),
                ("", &["create trigger t2 after update on item for each row begin if not (old.precio <=> new.precio) then insert into bit (que, item_id, valor, n) values ('precio', new.id, new.precio - old.precio, old.cant); elseif new.cant > old.cant then insert into bit (que, item_id, n) values ('mas', new.id, new.cant - old.cant); else insert into bit (que, item_id) values ('otro', new.id); end if; end", "create trigger t3 before delete on item for each row insert into bit set que = 'baja', item_id = old.id, texto = old.nombre"], &[]),
                ("li=antes de guardar", &["create trigger t4 before insert on item for each row begin set new.nombre = upper(trim(new.nombre)), new.cant = ifnull(new.cant, 0) + 1; if new.precio is null then set new.precio = 9.995; end if; end"], &[]),
                ("", &["create trigger t5 before insert on item for each row begin if new.precio < 0 then signal sqlstate '45000' set message_text = 'precio malo'; end if; end", "create trigger t6 before update on item for each row begin declare m varchar(80); if new.precio < 0 then set m = concat('no: ', new.nombre); signal sqlstate '45000' set message_text = m, mysql_errno = 1644; end if; end"], &[]),
                ("li=antes de guardar", &["create trigger t7 before update on item for each row set new.alta = now(), new.nota = concat_ws('-', new.nota, old.nombre)", "create trigger t7b after update on item for each row insert into bit (que, n) values ('con fecha', new.alta is not null)"], &["insert into item (nombre, precio, cant) values ('a', 1, 1), ('b', 2, 2)", "update item set cant = 5 where id = 1"]),
                ("li=vuelve a leer", &["create trigger t8 after insert on item for each row begin declare c int default 0; declare s decimal(12,2); select count(*), sum(precio) into c, s from item; delete from total where id = 1; insert into total (id, n, suma) values (1, c, s); end"], &[]),
                ("", &["create trigger t9 after insert on item for each row insert into total (id, n, suma) values (7, 1, new.precio) on duplicate key update n = n + 1, suma = ifnull(suma, 0) + ifnull(values(suma), 0)"], &[]),
                ("", &["create trigger t10 after delete on item for each row salir: begin if old.cant is null then leave salir; end if; if old.cant > 5 then insert into bit (que, n) values ('muchos', old.cant); leave salir; end if; insert into bit (que, n) values ('pocos', old.cant); end"], &[]),
                ("", &["create trigger t11 after update on item for each row begin update total set n = n + 1, suma = new.precio where id = new.id; delete from total where id = old.id + 1 and n is null; end"], &["insert into total values (1, 0, null), (2, null, null), (3, 5, 1.5)", "insert into item (nombre, precio) values ('a', 1), ('b', 2)", "update item set precio = precio + 1", "update item set precio = null where id = 1"]),
                ("", &["create trigger t12 after insert on item for each row begin case when new.cant > 5 then insert into bit (que) values ('alto'); when new.cant > 0 then insert into bit (que) values ('medio'); else begin end; end case; insert into bit (que, texto) select 'copia', nombre from item where id = new.id and precio > 3; end"], &[]),
                ("li=bucles", &["create trigger t13 after insert on item for each row begin declare i int default 0; while i < least(ifnull(new.cant, 0), 3) do set i = i + 1; if i <> 2 then insert into bit (que, n) values ('vuelta', i); end if; end while; end"], &[]),
                // Rutinas
                ("li=SQLite", &["create function f1(p decimal(10,2), q int) returns decimal(12,2) deterministic no sql begin declare r decimal(12,2) default 0; if q is null or q < 0 then return null; end if; set r = p * q; if r > 100 then set r = r * 0.9; end if; return r; end"], &["select f1(10.55, 3)", "select f1(99.99, 7)", "select f1(1, null)", "select f1(1, -1)", "select f1(1.005, 1)"]),
                ("li=SQLite", &["create procedure p1(in n int) begin declare i int default 0; bucle: loop set i = i + 1; if i > n then leave bucle; end if; if i % 2 = 0 then iterate bucle; end if; insert into bit (que, n) values ('impar', i); end loop; repeat set i = i - 1; insert into bit (que, n) values ('baja', i); until i <= 1 end repeat; end"], &["call p1(5)", "call p1(0)"]),
                ("li=SQLite", &["create procedure p2(in a int, out b int, inout c int) begin set b = a * 2; set c = c + b; end", "create procedure p3() begin declare x, y int default 5; call p2(4, x, y); insert into bit (que, n, item_id) values ('salida', x, y); end"], &["call p3()"]),
                ("li=SQLite", &["create procedure p4() begin declare fin int default 0; declare v_id int; declare v_nom varchar(40); declare c cursor for select id, nombre from item where precio > 1 order by id; declare continue handler for not found set fin = 1; open c; r: loop fetch c into v_id, v_nom; if fin then leave r; end if; insert into bit (que, item_id, texto) values ('fila', v_id, v_nom); end loop; close c; insert into bit (que, item_id, texto) values ('fin', v_id, v_nom); end"], &["call p4()", "insert into item (nombre, precio) values ('a', 1), ('b', 2), ('c', 3.5)", "call p4()"]),
                ("li=SQLite", &["create procedure p5(id int) begin declare n varchar(40) default 'nada'; select nombre into n from item where item.id = id; insert into bit (que, texto) values ('leido', n); update item set cant = 1 where item.id = id; delete from total where total.id = id; end"], &["insert into item (nombre) values ('a'), ('b')", "insert into total values (1, 1, 1), (2, 2, 2)", "call p5(1)", "call p5(99)"]),
                ("li=SQLite", &["create procedure p6(in nom varchar(40)) begin insert into item (nombre, precio) values (nom, 1); insert into bit (que, item_id) values ('ultimo', last_insert_id()); end"], &["call p6('a')", "call p6('b')"]),
                ("li=SQLite", &["create function g1(x int) returns int deterministic return x * 2", "create function g2(x int) returns varchar(50) reads sql data begin declare r varchar(50); select concat(nombre, ':', g1(cant)) into r from item where id = x; return r; end", "create view vg as select id, g1(cant) as doble from item"], &["insert into item (nombre, cant) values ('a', 4), ('b', null)", "select g2(1)", "select g2(2)", "select g2(3)", "select id, doble from vg order by id"]),
                ("li=SQLite", &["create function g3(n int) returns varchar(20) deterministic begin case n when 1 then return 'uno'; when 2 then return 'dos'; else return 'otro'; end case; end"], &["select g3(1)", "select g3(2)", "select g3(null)"]),
                ("li=SQLite", &["create function g4(d date, n int) returns date deterministic return date_add(last_day(d), interval n day)"], &["select g4('2024-02-10', 1)", "select g4('2023-12-31', 0)"]),
                // Lo que no
                ("pg=devuelve las filas;li=SQLite", &["create procedure n1() begin select * from item; end"], &[]),
                ("pg=sobre la marcha;li=SQLite", &["create procedure n2() begin prepare s from 'select 1'; execute s; end"], &[]),
                ("pg=captura errores;li=SQLite", &["create procedure n3() begin declare exit handler for sqlexception begin end; insert into total values (1, 1, 1); end"], &[]),
                ("pg=controla transacciones;li=SQLite", &["create procedure n4() begin start transaction; insert into total values (1, 1, 1); commit; end"], &[]),
                ("pg=en un momento distinto;li=en un momento distinto", &["create trigger n5 before insert on item for each row insert into bit (item_id) values (new.id)"], &[]),
                ("pg=INSERT IGNORE;li=INSERT IGNORE", &["create trigger n6 after insert on item for each row insert ignore into total values (1, 1, 1)"], &[]),
            ],
            "pg" => vec![
                ("", &["create function ft1() returns trigger language plpgsql as $$ begin insert into bit (que, item_id, texto, valor) values ('alta', new.id, 'nuevo ' || new.nombre, new.precio); return null; end $$", "create trigger t1 after insert on item for each row execute function ft1()"], &[]),
                ("", &["create function ft2() returns trigger language plpgsql as $$ begin if tg_op = 'DELETE' then insert into bit (que, item_id) values (tg_op, old.id); return old; elsif tg_op = 'UPDATE' then if new.precio is distinct from old.precio then insert into bit (que, item_id, valor) values (tg_op, new.id, old.precio); end if; return new; end if; insert into bit (que, texto) values (tg_table_name, tg_name); return new; end $$", "create trigger t2 after insert or update or delete on item for each row execute function ft2()"], &[]),
                ("li=antes de guardar", &["create function ft3() returns trigger language plpgsql as $$ begin new.nombre := upper(trim(new.nombre)); new.cant := coalesce(new.cant, 0) + 1; if new.precio is null then new.precio := 9.995; end if; return new; end $$", "create trigger t3 before insert or update on item for each row execute function ft3()"], &[]),
                ("", &["create function ft4() returns trigger language plpgsql as $$ begin if new.precio < 0 then raise exception 'precio malo: % (100%%)', new.nombre using errcode = '23514'; end if; return new; end $$", "create trigger t4 before insert or update of precio on item for each row execute function ft4()"], &[]),
                ("", &["create function ft5() returns trigger language plpgsql as $$ begin insert into bit (que, n) values (tg_argv[0], new.cant); return new; end $$", "create trigger t5 after update on item for each row when (new.cant > 5 and old.cant is distinct from new.cant) execute function ft5('sube')", "create trigger t5b after update on item for each row when (new.cant <= 5) execute function ft5('poco')"], &[]),
                ("", &["create function ft6() returns trigger language plpgsql as $$ declare c int := 0; s numeric(12,2); begin select count(*), sum(valor) into c, s from bit; if c > 2 then raise notice 'hay %', c; return new; end if; insert into bit (que, n, valor) values ('cuenta', c, s); return new; end $$", "create trigger t6 after insert on item for each row execute function ft6()"], &[]),
                ("", &["create function ft7() returns trigger language plpgsql as $$ begin insert into total (id, n, suma) values (7, 1, new.precio) on conflict (id) do update set n = total.n + 1, suma = coalesce(total.suma, 0) + coalesce(excluded.suma, 0); return new; end $$", "create trigger t7 after insert on item for each row execute function ft7()"], &[]),
                ("my=la misma tabla", &["create function ft8() returns trigger language plpgsql as $$ begin update item set cant = 99 where id = new.id; return new; end $$", "create trigger t8 after insert on item for each row execute function ft8()"], &[]),
                ("li=FOUND", &["create function ft9() returns trigger language plpgsql as $$ begin perform 1 from total where id = new.id; if not found then insert into total (id, n) values (new.id, 1); else delete from total where id = new.id; if found then insert into bit (que) values ('borrado'); end if; end if; return null; end $$", "create trigger t9 after insert on item for each row execute function ft9()"], &["insert into total values (2, 5, 5)", "insert into item (nombre) values ('a'), ('b')"]),
                ("my=INSTEAD OF", &["create function ft10() returns trigger language plpgsql as $$ begin insert into item (nombre, precio) values (new.nombre, new.precio); return new; end $$", "create trigger t10 instead of insert on caros for each row execute function ft10()"], &["insert into caros (nombre, precio) values ('v', 8), ('w', 1)"]),
                ("", &["create function ft11() returns trigger language plpgsql as $$ begin insert into bit (que) values ('x'); return null; end $$", "create trigger igual after insert on item for each row execute function ft11()", "create trigger igual after delete on total for each row execute function ft11()"], &["insert into item (nombre) values ('a')", "insert into total values (1, 1, 1)", "delete from total"]),
                // Rutinas
                ("li=SQLite", &["create function f1(p numeric, q int default 2) returns numeric language plpgsql immutable as $$ declare r numeric(12,2) := 0; begin if q is null or q < 0 then return null; end if; r := p * q; if r > 100 then r := r * 0.9; end if; return r; end $$"], &["select f1(10.55, 3)", "select f1(99.99, 7)", "select f1(1, null)", "select f1(1.005, 1)"]),
                ("li=SQLite", &["create procedure p1(n int) language plpgsql as $$ begin for i in 1..n loop continue when i % 2 = 0; insert into bit (que, n) values ('impar', i); end loop; for i in reverse 6..1 by 2 loop insert into bit (que, n) values ('baja', i); exit when i < 3; end loop; <<fuera>> for i in 1..3 loop for j in 1..3 loop exit fuera when i * j = 4; insert into bit (que, n, item_id) values ('par', i, j); end loop; end loop; end $$"], &["call p1(5)", "call p1(0)", "call p1(null)"]),
                ("li=SQLite", &["create procedure p2() language plpgsql as $$ declare r record; t int := 0; begin for r in select id, nombre, cant from item where cant > 0 order by id loop t := t + r.cant; if r.nombre = 'salta' then continue; end if; insert into bit (que, item_id, texto, n) values ('fila', r.id, r.nombre, t); end loop; insert into bit (que, n) values ('suma', t); end $$"], &["call p2()", "insert into item (nombre, cant) values ('a', 1), ('salta', 2), ('c', 3), ('d', 0)", "call p2()"]),
                ("li=SQLite", &["create procedure p3(a int, inout c int) language plpgsql as $$ begin c := c + a * 2; end $$", "create procedure p4() language plpgsql as $$ declare y int := 5; begin call p3(4, y); insert into bit (que, item_id) values ('salida', y); end $$"], &["call p4()"]),
                ("li=SQLite", &["create procedure p5(p_id int) language plpgsql as $$ declare v item%rowtype; n item.nombre%type := 'nada'; begin select * into v from item where id = p_id; select nombre into n from item where id = p_id; insert into bit (que, texto, n, item_id) values ('leido', coalesce(n, 'nulo'), v.cant, v.id); update item set cant = 1 where id = p_id; end $$"], &["insert into item (nombre, cant) values ('a', 4), ('b', 5)", "call p5(1)", "call p5(99)"]),
                ("li=SQLite", &["create procedure p6(nom text) language plpgsql as $$ declare k int; begin insert into item (nombre, precio) values (nom, 1) returning id into k; insert into bit (que, item_id) values ('ultimo', k); end $$"], &["call p6('a')", "call p6('b')"]),
                ("li=SQLite", &["create function g1(x int) returns int language sql immutable as 'select x * 2'", "create function g2(int) returns text language sql stable as $$ select nombre || ':' || g1(cant) from item where id = $1 $$", "create view vg as select id, g1(cant) as doble from item"], &["insert into item (nombre, cant) values ('a', 4), ('b', null)", "select g2(1)", "select g2(2)", "select g2(3)", "select id, doble from vg order by id"]),
                ("li=SQLite", &["create function g3(a int, b int) returns int language plpgsql strict as $$ begin return a + coalesce(b, 100); end $$"], &["select g3(1, 2)", "select g3(1, null)"]),
                ("li=SQLite", &["create function v1(a int) returns void language plpgsql as $$ begin insert into bit (que, n) values ('nada', a); end $$", "create procedure v2() language plpgsql as $$ begin perform v1(3); end $$"], &["call v2()"]),
                ("li=SQLite", &["create procedure p7() language plpgsql as $$ declare c cursor for select id, nombre from item order by id; a int; b text; begin open c; loop fetch c into a, b; exit when not found; insert into bit (que, item_id, texto) values ('cursor', a, b); end loop; close c; insert into bit (que, item_id) values ('fin', a); end $$"], &["insert into item (nombre) values ('a'), ('b')", "call p7()"]),
                // Lo que no
                ("my=cancela el cambio;li=cancela el cambio", &["create function nf1() returns trigger language plpgsql as $$ begin if new.cant < 0 then return null; end if; return new; end $$", "create trigger n1 before insert on item for each row execute function nf1()"], &[]),
                ("my=una vez por sentencia;li=una vez por sentencia", &["create function nf2() returns trigger language plpgsql as $$ begin insert into bit (que) values ('x'); return null; end $$", "create trigger n2 after insert on item for each statement execute function nf2()"], &[]),
                ("my=conjunto de filas;li=SQLite", &["create function n3() returns setof item language sql as 'select * from item'"], &[]),
                ("my=sobre la marcha;li=SQLite", &["create procedure n4(t text) language plpgsql as $$ begin execute 'delete from ' || t; end $$"], &[]),
                ("my=captura errores;li=SQLite", &["create procedure n5() language plpgsql as $$ begin insert into total values (1, 1, 1); exception when unique_violation then null; end $$"], &[]),
            ],
            _ => vec![
                ("", &["create trigger t1 after insert on item begin insert into bit (que, item_id, texto, valor) values ('alta', new.id, 'nuevo ' || new.nombre, new.precio); end"], &[]),
                ("", &["create trigger t2 after update of precio, nota on item for each row when old.precio is not new.precio begin insert into bit (que, item_id, valor) values ('precio', new.id, new.precio); update total set n = n + 1 where id = new.id; end", "create trigger t3 before delete on item begin insert into bit (que, texto) values ('baja', old.nombre); delete from total where id = old.id; end"], &[]),
                ("", &["create trigger t4 before insert on item begin select case when new.precio < 0 then raise(abort, 'precio malo') when new.nombre = '' then raise(abort, 'sin nombre') end; end", "create trigger t5 before update on item when new.precio < 0 begin select raise(abort, 'no'); end"], &[]),
                ("", &["create trigger t6 after insert on item begin select raise(abort, 'hay muchos') where (select count(*) from total) > 2; insert into total (id, n) select new.id, 1 where new.cant > 0; end"], &[]),
                ("", &["create trigger t7 after insert on item begin insert into total (id, n, suma) values (7, 1, new.precio) on conflict (id) do update set n = n + 1, suma = ifnull(suma, 0) + ifnull(excluded.suma, 0); end"], &[]),
                ("my=la misma tabla", &["create trigger t8 after insert on item begin update item set cant = 99 where id = new.id; end"], &[]),
                ("my=INSTEAD OF", &["create trigger t9 instead of insert on caros begin insert into item (nombre, precio) values (new.nombre, new.precio); end"], &["insert into caros (nombre, precio) values ('v', 8), ('w', 1)"]),
                ("my=la misma tabla;pg=activa", &["create trigger n1 after update on item begin update item set nota = 'x' where id = new.id; end"], &[]),
                ("my=RAISE(IGNORE);pg=RAISE(IGNORE)", &["create trigger n2 before insert on item when new.cant < 0 begin select raise(ignore); end"], &[]),
                ("my=vuelta|propia;pg=vuelta", &["create trigger n3 after insert on item begin insert into total (id, n) values (new.id, 1); end", "create trigger n4 after insert on total begin insert into item (nombre) values ('otra'); end"], &[]),
            ],
        }
    }

    /// Trampas: cada una se rechaza o hace lo mismo; nunca otra cosa sin avisar.
    fn traps(k: &str) -> Vec<Case> {
        match k {
            "my" => vec![
                ("", &["create function a1(a int, b int) returns int deterministic begin declare r int; set r = a / b; return r; end"], &["select a1(7, 2)", "select a1(5, 2)", "select a1(-5, 2)", "select a1(1, 0)", "select a1(1, 3)"]),
                ("", &["create function a2(a int, b int) returns decimal(10,3) deterministic return a / b + 0.0005"], &["select a2(7, 2)", "select a2(1, 3)", "select a2(1, 0)"]),
                ("", &["create function a3(x varchar(10)) returns int deterministic begin if x = 'UNO' then return 1; elseif x like 'd%' then return 2; end if; return 0; end"], &["select a3('UNO')", "select a3('dos')", "select a3(null)"]),
                ("", &["create function a4(p int) returns varchar(40) reads sql data begin declare v varchar(40) default 'antes'; select nombre into v from item where id = p; return v; end"], &["insert into item (nombre) values ('a')", "select a4(1)", "select a4(9)"]),
                ("", &["create function a5(p int) returns varchar(40) reads sql data begin declare v varchar(40) default 'antes'; select nombre into v from item where id >= p; return v; end"], &["insert into item (nombre) values ('a'), ('b')", "select a5(1)", "select a5(2)"]),
                ("", &["create function a6(p int) returns varchar(40) reads sql data begin declare v varchar(40) default 'antes'; declare f int default 0; declare continue handler for not found set f = 1; select nombre into v from item where id = p; if f = 1 then return concat('sin ', v); end if; return v; end"], &["insert into item (nombre) values ('a')", "select a6(1)", "select a6(9)"]),
                ("", &["create function a7(p int) returns int reads sql data begin declare v int default 5; select max(id) into v from item where id > p; return v; end"], &["insert into item (nombre) values ('a')", "select a7(0)", "select a7(9)"]),
                ("", &["create procedure b1() begin declare V_Total int default 1; set v_total = V_TOTAL + 1; insert into bit (que, n) values ('n', v_Total); end"], &["call b1()"]),
                ("", &["create procedure b2(`user` int, `order` int) begin declare `end` int default `user` + `order`; insert into bit (que, n) values ('n', `end`); end"], &["call b2(1, 2)"]),
                ("", &["create procedure b3() begin declare i int default 0; a: repeat set i = i + 1; if i = 3 then iterate a; end if; insert into bit (n) values (i); until i >= 3 end repeat; end"], &["call b3()"]),
                ("", &["create procedure b4() begin declare i, j int default 0; a: while i < 3 do set i = i + 1; set j = 0; b: loop set j = j + 1; if j > i then iterate a; end if; if j = 2 and i = 3 then leave a; end if; insert into bit (n, item_id) values (i, j); end loop b; end while a; end"], &["call b4()"]),
                ("", &["create function a8(a int, b int) returns tinyint(1) deterministic return a > b"], &["select a8(1, 2)", "select a8(2, 1)", "select a8(null, 1)"]),
                ("", &["create function a9(a varchar(10)) returns int deterministic begin declare v int; set v = a + 1; return v; end"], &["select a9('5')"]),
                ("", &["create procedure b5(x int) begin if x then insert into bit (que) values ('si'); end if; if not x then insert into bit (que) values ('no'); end if; if x is null then insert into bit (que) values ('nulo'); end if; end"], &["call b5(5)", "call b5(0)", "call b5(null)"]),
                ("", &["create procedure b6() insert into bit values (null, 'todo', 1, 'x', 2, 3.5)"], &["call b6()", "call b6()"]),
                ("", &["create procedure b7(x bigint) begin declare i int; set i = x; insert into bit (n) values (i); end"], &["call b7(5)", "call b7(3000000000)"]),
                ("", &["create procedure b8(x varchar(50)) begin declare v varchar(3); set v = x; insert into bit (texto) values (v); end"], &["call b8('abc')", "call b8('abcd')"]),
                ("", &["create procedure b9(x varchar(50)) begin declare v char(5); set v = x; insert into bit (texto) values (concat('[', v, ']')); end"], &["call b9('abc')", "call b9('ab ')"]),
                ("", &["create procedure c1() begin update item set cant = cant + 1, precio = cant where id = 1; end"], &["insert into item (nombre, cant) values ('a', 1)", "call c1()"]),
                ("", &["create procedure c2() begin update item i set i.cant = (select count(*) from total t where t.id >= i.id) where i.id < 3; delete from total where id in (select id from item where cant = 1); end"], &["insert into item (nombre, cant) values ('a', 1), ('b', 1)", "insert into total values (1, 1, 1), (2, 2, 2)", "call c2()"]),
                ("", &["create trigger d1 before insert on item for each row set new.cant = 2.5, new.activo = new.precio > 3"], &["insert into item (nombre, precio) values ('a', 1)", "insert into item (nombre, precio) values ('a', 9)"]),
                ("", &["create trigger d2 before insert on item for each row set new.activo = 5"], &["insert into item (nombre, precio) values ('a', 1)"]),
                ("", &["create trigger d3 before insert on item for each row set new.nota = new.cant, new.alta = curdate()"], &["insert into item (nombre, cant) values ('a', 12)"]),
                ("", &["create trigger d4 before insert on item for each row set new.nota = new.precio"], &["insert into item (nombre, precio) values ('a', 12.5)"]),
                ("", &["create trigger d5 after insert on item for each row begin if exists (select 1 from total where id = new.id) then update total set n = ifnull(n, 0) + 1 where id = new.id; else insert into total (id, n) values (new.id, 0); end if; end"], &["insert into total values (1, 1, 1)", "insert into item (nombre) values ('a'), ('b')"]),
                ("", &["create trigger d6 after insert on item for each row begin declare x int default 1; set x = x + new.cant; if x > 3 then set x = x * 10; end if; if x > 3 then set x = x + 1; insert into bit (n) values (x); end if; insert into bit (n, que) values (x, 'fin'); end"], &["insert into item (nombre, cant) values ('a', 1)", "insert into item (nombre, cant) values ('a', 5)", "insert into item (nombre) values ('a')"]),
                ("", &["create trigger d7 after insert on item for each row f: begin if new.cant > 1 then if new.cant > 5 then insert into bit (que) values ('6+'); leave f; end if; insert into bit (que) values ('2-5'); end if; insert into bit (que) values ('fin'); end"], &["insert into item (nombre, cant) values ('a', 1)", "insert into item (nombre, cant) values ('a', 3)", "insert into item (nombre, cant) values ('a', 9)", "insert into item (nombre) values ('a')"]),
                ("", &["create trigger d8 after insert on item for each row begin declare c int; select count(*) into c from bit; insert into bit (n) values (c); insert into bit (n) values (c); end"], &["insert into item (nombre) values ('a')", "insert into item (nombre) values ('b')"]),
                ("", &["create trigger d9 after insert on item for each row begin if (select count(*) from bit) = 0 then insert into bit (que) values ('primera'); insert into bit (que) values ('segunda'); end if; end"], &["insert into item (nombre) values ('a')", "insert into item (nombre) values ('b')"]),
                ("", &["create procedure e1() begin declare a int; declare b varchar(40); declare fin bool default false; declare c cursor for select id, nombre from item order by id; declare continue handler for not found set fin = true; open c; fetch c into a, b; while not fin do insert into bit (n, texto) values (a, b); select n into a from total where id = 99; fetch c into a, b; end while; close c; end"], &["insert into item (nombre) values ('a'), ('b')", "call e1()"]),
                ("", &["create procedure e2() begin declare a int; declare c cursor for select id from item order by id; open c; fetch c into a; fetch c into a; insert into bit (n) values (a); end"], &["insert into item (nombre) values ('a')", "call e2()", "insert into item (nombre) values ('b')", "call e2()"]),
                ("", &["create procedure e3(n int) begin declare v int default 1; begin declare v int default 2; insert into bit (n) values (v); end; insert into bit (n) values (v + n); end"], &["call e3(3)"]),
                ("", &["create procedure e4() begin insert into total (id, n) values (1, 1) on duplicate key update n = 5; insert into total (id, n) select id, cant from item on duplicate key update n = 6; end"], &["insert into item (nombre, cant) values ('a', 3)", "call e4()", "call e4()"]),
                ("", &["create procedure e5() begin insert into item (nombre) values ('a'), ('b'); insert into bit (n) values (last_insert_id()); end"], &["call e5()"]),
                ("", &["create procedure e6(x int) begin if x > 0 then insert into item (nombre) values ('a'); end if; insert into bit (n) values (last_insert_id()); end"], &["call e6(1)"]),
                ("", &["create procedure e7() begin declare k int; insert into item (nombre) values ('a'); set k = last_insert_id(); insert into bit (n) values (k); insert into total (id, n) values (last_insert_id(), k); end"], &["insert into item (nombre) values ('z')", "call e7()"]),
                ("", &["create function h1(d datetime) returns varchar(30) deterministic return date_format(d, '%d/%m/%Y')", "create function h2(d datetime) returns datetime deterministic return d + interval 1 day"], &["select h1('2024-01-31 10:00:00')", "select h2('2024-01-31 10:00:00')", "select h2('2024-01-31 10:00:00.7')"]),
                ("", &["create function h3(n int) returns varchar(20) deterministic begin declare s varchar(20) default ''; while n > 0 do set s = concat(n % 2, s); set n = n div 2; end while; return s; end"], &["select h3(5)", "select h3(0)"]),
                ("", &["create function h4(n double) returns double deterministic return round(n, 1) * 2"], &["select h4(1.24)", "select h4(0.25)"]),
                ("", &["create function h5(a decimal(10,2)) returns decimal(5,1) deterministic return a"], &["select h5(1.25)", "select h5(1.249)", "select h5(99999.99)"]),
                ("", &["create function h6() returns int deterministic begin update total set n = n + 1 where id = 1; return row_count(); end"], &["select h6()"]),
                ("", &["create procedure i1() begin select 'x', 3 into @p, @q; insert into bit (n) values (@q); end"], &["call i1()"]),
                ("", &["create procedure i2() begin delete from item order by id limit 1; end"], &["call i2()"]),
                ("", &["create procedure i3() begin update item, total set item.cant = total.n where item.id = total.id; end"], &["call i3()"]),
                ("", &["create procedure i4() begin truncate table bit; end"], &["call i4()"]),
                ("", &["create procedure i5() begin declare continue handler for 1062 begin end; insert into total values (1, 1, 1); end"], &["call i5()"]),
                ("", &["create function i6(n int) returns int deterministic no sql begin /* nota */ -- otra\n if n = 1 then return 10; # y otra\n end if; return ifnull(n, -1) ; end"], &["select i6(1)", "select i6(null)"]),
                ("", &["create procedure i7(x datetime) begin declare d date; declare t time; set d = x; insert into bit (texto) values (d); end"], &["call i7('2024-02-29 10:11:12')"]),
                ("", &["create procedure i8() begin declare x int unsigned default 5; declare y tinyint default 3; set y = y - x; insert into bit (n) values (y); end"], &["call i8()"]),
                ("", &["create trigger j1 before update on item for each row begin if new.nombre <> old.nombre then set new.nota = 'cambio'; end if; if new.precio > 10 and new.cant = 0 or new.nota is null then set new.cant = -1; end if; end"], &["insert into item (nombre, precio, cant) values ('a', 1, 1)", "update item set nombre = 'b'", "update item set precio = 11, cant = 0"]),
                ("", &["create trigger j2 after insert on item for each row insert into bit (texto) select concat(i.nombre, '/', new.nombre) from item i where i.id < new.id order by i.id limit 1"], &["insert into item (nombre) values ('a')", "insert into item (nombre) values ('b')"]),
                ("", &["create function k1(x double) returns int deterministic begin declare i int; set i = x; return i; end"], &["select k1(2.5)", "select k1(3.5)", "select k1(-2.5)", "select k1(2.4)"]),
                ("", &["create function k2(x decimal(10,2)) returns int deterministic begin declare i int; set i = x; return i; end"], &["select k2(2.5)", "select k2(3.5)", "select k2(-2.5)"]),
                ("", &["create function k3() returns int reads sql data begin declare c int default (select count(*) from item); return (select max(id) from item) * 10 + c; end"], &["insert into item (nombre) values ('a'), ('b')", "select k3()"]),
                ("", &["create procedure k4(n int) insert into total (id, n) values (1, n)"], &["call k4(5)"]),
                ("", &["create procedure k5() begin declare a, b, f int default 0; declare c1 cursor for select id from item order by id; declare continue handler for not found set f = 1; open c1; l1: loop fetch c1 into a; if f then leave l1; end if; begin declare g int default 0; declare c2 cursor for select n from total where id >= a order by id; declare continue handler for not found set g = 1; open c2; l2: loop fetch c2 into b; if g then leave l2; end if; insert into bit (n, item_id) values (a, b); end loop; close c2; end; end loop; close c1; end"], &["insert into item (nombre) values ('a'), ('b')", "insert into total values (1, 10, null), (2, 20, null), (3, 30, null)", "call k5()"]),
                ("", &["create function k6(a varchar(20), b varchar(20)) returns varchar(50) deterministic begin if a = '' then return 'vacio'; elseif a = b then return 'igual'; end if; return concat(a, coalesce(b, '?')); end"], &["select k6('', 'x')", "select k6(null, 'x')", "select k6('a', 'a')", "select k6('a', null)"]),
                ("", &["create function k7(d date) returns int deterministic begin declare n int; set n = datediff('2024-12-31', d); if d >= '2024-06-01' and year(d) = 2024 then return n; end if; return -n; end"], &["select k7('2024-07-01')", "select k7('2023-07-01')", "select k7(null)"]),
                ("", &["create trigger k8 after insert on item for each row begin declare v varchar(100); declare p decimal(10,2); select texto, valor into v, p from bit where id = 1; insert into bit (texto, valor, n) values (ifnull(v, 'nada'), p + 1, new.activo); end"], &["insert into item (nombre) values ('a')", "insert into item (nombre) values ('b')"]),
                ("", &["create trigger k9 before update on item for each row begin declare v varchar(5) default left(new.nombre, 5); if old.activo and not new.activo then set new.nota = concat('baja ', v); elseif new.activo = 1 then set new.nota = null; end if; end"], &["insert into item (nombre) values ('abcdefg')", "update item set activo = false", "update item set activo = false", "update item set activo = true"]),
                ("", &["create function l1(a int, b int) returns int deterministic return a % b", "create function l2(a int) returns int deterministic begin declare r int default 0; if a / 0 is null then set r = 1; end if; if a > 0 and l1(a, 2) = 1 then set r = r + 10; end if; return r; end"], &["select l1(-7, 3)", "select l1(7, 0)", "select l2(3)", "select l2(4)"]),
                ("", &["create function l3(x bigint) returns varchar(30) deterministic return concat('n', x, '-', x * 2)"], &["select l3(5000000000)", "select l3(null)"]),
                ("", &["create function l4(x smallint, y tinyint) returns smallint deterministic return x + y"], &["select l4(5, 6)"]),
                ("", &["create procedure l5() begin declare x varchar(10) default 'a'; set x = null; insert into bit (que, texto) values (x, concat(x, 'b')); set x = 'á  '; insert into bit (que, n) values (x, char_length(x)); end"], &["call l5()"]),
                ("", &["create procedure l6() begin insert into bit (que, n) select 'x', count(*) from item having count(*) > 0; insert into bit (que) values ('y'), ('z'); update bit set n = 5, texto = concat(que, '!') where que in ('y', 'z') and n is null; end"], &["call l6()", "insert into item (nombre) values ('a')", "call l6()"]),
                ("", &["create trigger j3 after delete on item for each row begin declare v decimal(6,1); set v = old.precio / 3; insert into bit (valor) values (v), (v * 3); end"], &["insert into item (nombre, precio) values ('a', 10)", "delete from item"]),
            ],
            "pg" => vec![
                ("", &["create function a1(a int, b int) returns int language plpgsql as $$ begin return a / b + a % b; end $$"], &["select a1(7, 2)", "select a1(-7, 2)", "select a1(1, 0)"]),
                ("", &["create function a2(a numeric) returns numeric language plpgsql as $$ declare x numeric := 1; begin x := a / 3; return x; end $$"], &["select a2(1)", "select a2(10)"]),
                ("", &["create function a3(a int) returns boolean language plpgsql as $$ declare b boolean; begin if not b then return true; end if; b := a > 3; return not b; end $$"], &["select a3(1)", "select a3(5)", "select a3(null)"]),
                ("", &["create function a4(a text) returns text language plpgsql as $$ begin return a || '-' || upper(a) || length(a); end $$"], &["select a4('ab')", "select a4(null)"]),
                ("", &["create function a5(p int) returns text language plpgsql as $$ declare v text := 'antes'; begin select nombre into v from item where id >= p order by id; if found then return v; end if; return coalesce(v, 'nada'); end $$"], &["insert into item (nombre) values ('a'), ('b')", "select a5(1)", "select a5(9)"]),
                ("", &["create function a6(p int) returns text language plpgsql as $$ declare v text; begin select nombre into strict v from item where id = p; return v; end $$"], &["insert into item (nombre) values ('a')", "select a6(1)", "select a6(9)"]),
                ("", &["create procedure b1() language plpgsql as $$ declare i int := 0; begin loop i := i + 1; exit when i > 3; continue when i = 2; insert into bit (n) values (i); end loop; while i > 0 loop i := i - 2; insert into bit (n) values (i); end loop; end $$"], &["call b1()"]),
                ("", &["create procedure b2() language plpgsql as $$ declare v int := 1; begin declare v int := 2; begin insert into bit (n) values (v); end; insert into bit (n) values (v); end $$"], &["call b2()"]),
                ("", &["create procedure b3() language plpgsql as $$ declare r item%rowtype; begin for r in select * from item order by id loop update item set cant = r.cant + 1 where id = r.id; insert into bit (n, texto) values (r.cant, r.nombre); end loop; end $$"], &["insert into item (nombre, cant) values ('a', 1), ('b', 2)", "call b3()"]),
                ("", &["create procedure b4() language plpgsql as $$ declare a int; b text; begin for a, b in select id, nombre from item order by id loop insert into bit (n, texto) values (a, b); end loop; insert into bit (n, texto) values (a, b); end $$"], &["insert into item (nombre, cant) values ('a', 1), ('b', 2)", "call b4()"]),
                ("", &["create procedure b5(x int) language plpgsql as $$ begin case x when 1 then insert into bit (n) values (1); when 2, 3 then insert into bit (n) values (23); end case; end $$"], &["call b5(1)", "call b5(3)", "call b5(9)", "call b5(null)"]),
                ("", &["create procedure b6(x text) language plpgsql as $$ begin raise exception 'valor % de % y %', x, 5, null; end $$"], &["call b6('a')"]),
                ("", &["create procedure b7(a int, b text default 'z') language plpgsql as $$ begin insert into bit (n, texto) values (a, b); end $$", "create procedure b8() language plpgsql as $$ begin call b7(1); call b7(2, 'y'); end $$"], &["call b8()"]),
                ("", &["create function c1(a int) returns int language sql as $$ select a + 1 $$", "create function c1(a text) returns int language sql as $$ select length(a) $$"], &[]),
                ("", &["create function c2(a int) returns int language plpgsql as $$ begin insert into bit (n) values (a); return a * 2; end $$", "create procedure c3() language plpgsql as $$ declare x int; begin x := c2(4); perform c2(x); end $$"], &["call c3()"]),
                ("", &["create function c4() returns int language sql as $$ insert into bit (n) values (1); select count(*)::int from bit $$"], &["select c4()", "select c4()"]),
                ("", &["create function c5(a int) returns text language sql as $$ select nombre from item where cant > a order by id $$"], &["insert into item (nombre, cant) values ('a', 1), ('b', 5), ('c', 6)", "select c5(2)", "select c5(0)", "select c5(10)"]),
                ("", &["create function c6(a numeric(6,1)) returns numeric(6,1) language plpgsql as $$ begin return a; end $$"], &["select c6(1.25)"]),
                ("", &["create function c7(a varchar(2)) returns varchar(2) language plpgsql as $$ begin return a; end $$"], &["select c7('abc')"]),
                ("", &["create function c8(a date) returns date language plpgsql as $$ declare d date := a + 7; begin return (date_trunc('month', d) + interval '1 month')::date - 1; end $$"], &["select c8('2024-01-28')"]),
                ("", &["create function c9(a int) returns int language plpgsql as $$ begin if a <= 1 then return 1; end if; return a * c9(a - 1); end $$"], &["select c9(4)"]),
                ("", &["create function fd1() returns trigger language plpgsql as $$ begin new.alta := now(); new.nota := new.cant::text; return new; end $$", "create trigger d1 before insert or update on item for each row execute function fd1()"], &["insert into item (nombre, cant) values ('a', 5)", "update item set cant = 6"]),
                ("", &["create function fd2() returns trigger language plpgsql as $$ begin return new; end $$", "create trigger d2 before delete on item for each row execute function fd2()"], &["insert into item (nombre, cant) values ('a', 5)", "delete from item"]),
                ("", &["create function fd3() returns trigger language plpgsql as $$ begin insert into bit (que) values (tg_op); return coalesce(new, old); end $$", "create trigger d3 before insert or delete on item for each row execute function fd3()"], &["insert into item (nombre, cant) values ('a', 5)", "delete from item"]),
                ("", &["create function fd4() returns trigger language plpgsql as $$ begin insert into bit (que) values (case tg_op when 'INSERT' then 'alta' else 'cambio' end); return null; end $$", "create trigger d4 after insert or update on item for each row execute function fd4()"], &["insert into item (nombre, cant) values ('a', 5)", "update item set cant = 1"]),
                ("", &["create function fd5() returns trigger language plpgsql as $$ begin insert into bit (que) values ('x'); return null; end $$", "create trigger d5 after update on item for each row when (old.* is distinct from new.*) execute function fd5()"], &["insert into item (nombre, cant) values ('a', 5)", "update item set cant = 1", "update item set cant = 1"]),
                ("", &["create function fd6() returns trigger language plpgsql as $$ begin update total set n = (select count(*) from item), suma = (select sum(precio) from item) where id = 1; return null; end $$", "create trigger d6 after insert or update or delete on item for each row execute function fd6()"], &["insert into total values (1, 0, 0)", "insert into item (nombre, precio) values ('a', 5.5), ('b', 1)", "update item set precio = 2", "delete from item"]),
                ("", &["create function fd7() returns trigger language plpgsql as $$ declare v int; begin v := new.cant; if v is null then v := 0; elsif v > 3 then v := 3; raise notice 'tope'; end if; if v = 3 then return new; end if; insert into bit (n) values (v); return new; end $$", "create trigger d7 after insert on item for each row execute function fd7()"], &["insert into item (nombre, cant) values ('a', 5)", "insert into item (nombre, cant) values ('a', 2)", "insert into item (nombre) values ('a')"]),
                ("", &["create function fd8() returns trigger language plpgsql as $$ begin if new.precio < 0 then raise exception 'mal precio en %: %', new.nombre, new.cant; end if; return new; end $$", "create trigger d8 before insert on item for each row execute function fd8()"], &["insert into item (nombre, precio) values ('a', -5)", "insert into item (nombre, precio) values ('a', 5)"]),
                ("", &["create function fd9() returns trigger language plpgsql as $$ begin update item set cant = 0 where id = new.id - 1; return null; end $$", "create trigger d9 after insert on item for each row execute function fd9()"], &["insert into item (nombre, cant) values ('a', 5)", "insert into item (nombre, cant) values ('b', 5)"]),
                ("", &["create function fe2() returns trigger language plpgsql as $$ begin if new.nombre = 'UNO' then insert into bit (que) values ('mayus'); end if; if new.nombre in ('a', 'b') and new.nombre <> 'B' then insert into bit (que) values ('min'); end if; return null; end $$", "create trigger e2 after insert on item for each row execute function fe2()"], &["insert into item (nombre) values ('UNO')", "insert into item (nombre) values ('b')"]),
                ("", &["create function fe3() returns trigger language plpgsql as $$ begin if (select count(*) from total) > 1 then insert into total (id) values (new.id + 10); insert into bit (que) values ('dos'); end if; return null; end $$", "create trigger e3 after insert on item for each row execute function fe3()"], &["insert into total (id) values (1), (2)", "insert into item (nombre) values ('b')"]),
                ("", &["create function fe4() returns trigger language plpgsql as $$ begin insert into total (id, n) values (new.id, 1) on conflict do nothing; insert into total (id, n) values (new.id, 1) on conflict (id) do nothing; return null; end $$", "create trigger e4 after insert on item for each row execute function fe4()"], &["insert into item (nombre) values ('b')"]),
                ("", &["create function fe5() returns trigger language plpgsql as $$ begin insert into total as t (id, n) values (new.id, 1) on conflict (id) do update set n = t.n + excluded.n where t.n < 5; return null; end $$", "create trigger e5 after insert on item for each row execute function fe5()"], &["insert into total values (1, 1, 1), (2, 9, 9)", "insert into item (nombre) values ('b')", "insert into item (nombre) values ('b')"]),
                ("", &["create function g1(a int) returns int language plpgsql as $$ begin perform pg_notify('x', 'y'); return a; end $$"], &[]),
                ("", &["create procedure g2() language plpgsql as $$ declare m int[] := array[1,2]; begin insert into bit (n) values (m[1]); end $$"], &[]),
                ("", &["create procedure g3() language plpgsql as $$ declare d date := current_date; t timestamp := now(); begin insert into bit (que, n) values ('hoy', (t::date - d)); end $$"], &["call g3()"]),
                ("", &["create procedure g4() language plpgsql as $$ declare a text; b int; begin a := 5; b := '7'; insert into bit (texto, n) values (a, b); insert into bit (texto) values (true::text); end $$"], &["call g4()"]),
                ("", &["create function g5(a int, out b int) language plpgsql as $$ begin b := a; end $$"], &[]),
                ("", &["create procedure g6() language plpgsql as $$ begin update item set cant = cant + 1, precio = cant; update item i set cant = 0 from total t where t.id = i.id; end $$"], &[]),
                ("", &["create procedure g7() language plpgsql as $$ begin update item set precio = cant, cant = cant + 1 where nombre like 'A%'; delete from item as i where i.nombre = 'Ab'; end $$"], &["insert into item (nombre, cant) values ('Ab', 1), ('Ac', 2)", "call g7()"]),
                ("", &["create procedure g8(a int) language plpgsql as $$ begin for i in a..a + 2 loop a := a + 10; insert into bit (n, item_id) values (i, a); end loop; end $$"], &["call g8(1)"]),
                ("", &["create function k1(x double precision) returns int language plpgsql as $$ declare i int; begin i := x; return i; end $$"], &["select k1(2.5)", "select k1(3.5)", "select k1(2.4)"]),
                ("", &["create function k2(x numeric) returns int language plpgsql as $$ declare i int; begin i := x; return i; end $$"], &["select k2(2.5)", "select k2(3.5)", "select k2(-2.5)"]),
                ("", &["create procedure k3() language plpgsql as $$ declare r record; q record; begin for r in select id, count(*) over () as n from item order by id loop for q in select n as m from total where id >= r.id order by id loop insert into bit (n, item_id) values (r.n, q.m); if q.m = 20 then exit; end if; end loop; if r.id = 2 then return; end if; end loop; insert into bit (que) values ('fin'); end $$"], &["insert into item (nombre) values ('a'), ('b'), ('c')", "insert into total values (1, 10, null), (2, 20, null), (3, 30, null)", "call k3()"]),
                ("", &["create procedure k4() language plpgsql as $$ declare r record; begin for r in select id from item loop null; end loop; if found then insert into bit (que) values ('hubo'); else insert into bit (que) values ('no hubo'); end if; delete from total where id = 1; if found then insert into bit (que) values ('borro'); end if; insert into bit (que) select 'x' from total; if not found then insert into bit (que) values ('vacio'); end if; end $$"], &["call k4()", "insert into item (nombre) values ('a')", "insert into total (id) values (1), (2)", "call k4()"]),
                ("", &["create procedure k5() language plpgsql as $$ begin update total set n = 1 where id = 1; if not found then insert into total (id, n) values (1, 0); end if; end $$"], &["call k5()", "call k5()"]),
                ("", &["create function k6() returns int language plpgsql stable as $$ declare a int; b int := (select count(*) from item); begin a := (select id from item where id > 0); return a + b; end $$"], &["select k6()", "insert into item (nombre) values ('a')", "select k6()", "insert into item (nombre) values ('b')", "select k6()"]),
                ("", &["create function fk7() returns trigger language plpgsql as $$ begin select texto, n into new.nota, new.cant from bit where id = 1; return new; end $$", "create trigger k7 before insert on item for each row execute function fk7()"], &["insert into item (nombre, cant) values ('a', 5)", "insert into bit (texto, n) values ('t', 9)", "insert into item (nombre, cant) values ('b', 5)"]),
                ("", &["create function fk8() returns trigger language plpgsql as $$ begin select texto into new.nota from bit where id = 1; if new.nota is null then new.nota := 'nada'; end if; return new; end $$", "create trigger k8 before insert on item for each row execute function fk8()"], &["insert into item (nombre, cant) values ('a', 5)", "insert into bit (texto, n) values ('t', 9)", "insert into item (nombre, cant) values ('b', 5)"]),
                ("", &["create function k9(a boolean, b text) returns text language plpgsql as $$ begin if a and b <> '' then return b || '!'; elsif a is null then return 'nulo'; end if; return coalesce(b, 'x'); end $$"], &["select k9(true, 'a')", "select k9(null, 'a')", "select k9(false, null)", "select k9(true, null)"]),
                ("", &["create function l1(a int) returns int language plpgsql as $$ begin if 10 / a > 3 then return 1; end if; return 0; end $$"], &["select l1(1)", "select l1(5)", "select l1(0)"]),
                ("", &["create function l2(d timestamp) returns timestamp language plpgsql as $$ begin return d + interval '1 hour'; end $$", "create function l3(d timestamp) returns date language sql as $$ select l2(d)::date $$"], &["select l2('2024-01-31 23:30:00')", "select l3('2024-01-31 23:30:00')", "select l2('2024-01-31 23:30:00.25')"]),
                ("", &["create function l4(a int) returns numeric(8,2) language plpgsql as $$ declare t numeric(8,2) := 0; begin while a > 0 loop t := t + a * 1.255; a := a - 1; end loop; return t; end $$"], &["select l4(3)", "select l4(0)"]),
                ("", &["create procedure l5(x text) language plpgsql as $$ begin if x like 'a%' then insert into bit (que) values ('a'); end if; if length(x) = 0 then insert into bit (que) values ('vacio'); end if; insert into bit (texto) values (substr(x, 2, 2) || '/' || replace(x, 'b', 'c')); end $$"], &["call l5('abc')", "call l5('')", "call l5('Abc')"]),
                ("", &["create function fl6() returns trigger language plpgsql as $$ declare q text := 'q'; begin if tg_op in ('INSERT', 'UPDATE') and new.cant > 1 then insert into bit (que, n) values (lower(tg_op), new.cant); end if; if tg_op <> 'INSERT' then insert into bit (que, n) values ('antes', old.cant); end if; if tg_op = 'DELETE' then return old; end if; return new; end $$", "create trigger l6 before insert or update or delete on item for each row execute function fl6()"], &[]),
                ("", &["create function fl7() returns trigger language plpgsql as $$ begin if old.nombre is distinct from new.nombre then insert into bit (que, texto) values ('nom', old.nombre || '>' || new.nombre); end if; return new; end $$", "create trigger l7 after update of nombre on item for each row execute function fl7()"], &["insert into item (nombre) values ('a')", "update item set nombre = 'A'", "update item set nombre = 'b'"]),
                ("", &["create procedure g9() language plpgsql as $$ begin for i in 1..3 loop declare z int := i; begin z := z + 1; insert into bit (n) values (z); end; end loop; end $$"], &["call g9()"]),
            ],
            _ => vec![
                ("", &["create trigger a1 before insert on item when new.precio < 0 begin select raise(abort, 'malo: ' || new.nombre); end"], &["insert into item (nombre, precio) values ('a', -1)", "insert into item (nombre, precio) values ('a', 1)"]),
                ("", &["create trigger a2 after insert on item begin insert into bit (n) values ((select count(*) from bit)); insert into bit (n) values ((select count(*) from bit)); end"], &["insert into item (nombre) values ('a')", "insert into item (nombre) values ('a')"]),
                ("", &["create trigger a3 after insert on item begin insert into bit (n, item_id) values (new.cant / 2, -7 / 2); insert into bit (texto) values ('a' || new.cant); end"], &["insert into item (nombre, cant) values ('a', 7)", "insert into item (nombre) values ('a')"]),
                ("", &["create trigger a4 after insert on item begin insert or replace into total (id, n) values (new.id, 1); end"], &[]),
                ("", &["create trigger a5 after insert on item begin insert into bit (n) values (last_insert_rowid()); end"], &[]),
                ("", &["create trigger a6 after insert on item begin insert into bit (texto) values (new.precio); end"], &["insert into item (nombre, precio) values ('a', 1.5)"]),
                ("", &["create trigger a7 after update on item when old.nombre <> new.nombre or new.nota is null begin update total set n = coalesce(n, 0) + 1, suma = new.precio * 2 where id = new.id and n is not 5; delete from total where id = (select max(id) from total) and n > 6; end"], &["insert into total values (1, 6, 6), (2, 5, 5)", "insert into item (nombre, precio) values ('a', 1.5), ('b', 2)", "update item set nombre = 'c' where id = 1", "update item set cant = 1"]),
                ("", &["create trigger a8 before insert on item begin select raise(abort, 'no hay') where not exists (select 1 from total where id = 1); end"], &["insert into item (nombre) values ('a')", "insert into total values (1, 1, 1)", "insert into item (nombre) values ('a')"]),
                ("", &["create trigger a9 before insert on item begin insert into bit (n) values (new.id); end"], &[]),
                ("", &["create trigger b1 after insert on item begin insert into bit (que) select 'x' from total t where t.id = new.id union all select 'y'; end"], &["insert into total values (1, 1, 1)", "insert into item (nombre) values ('a')"]),
                ("", &["create trigger b2 after insert on item when new.activo begin insert into bit (n, texto) values (new.activo, new.activo); end"], &["insert into item (nombre) values ('a')", "insert into item (nombre, activo) values ('a', false)"]),
                ("", &["create trigger b3 after delete on item begin insert into bit (que, texto) values (upper(old.nombre), coalesce(old.nota, 'sin') || ifnull(old.cant, 0)); end"], &["insert into item (nombre) values ('a')", "delete from item"]),
                ("", &["create trigger b4 after insert on item begin update total set n = (select count(*) from item) where id = 1; end"], &["insert into total values (1, 1, 1)", "insert into item (nombre) values ('a'), ('b')"]),
            ],
        }
    }

    async fn dump(c: &mut Conn, exact: bool) -> Vec<Vec<crate::db::Cell>> {
        let mut out = vec![];
        for t in ["item", "bit", "total"] {
            // La hora no se compara
            let cols = if t == "item" { "id, nombre, precio, cant, activo, nota" } else { "*" };
            let cols = if t == "bit" && !exact { "que, item_id, texto, n, valor" } else { cols };
            let mut l = c.run(&format!("select {cols} from {t} order by id"), usize::MAX).await.unwrap().rows;
            // PostgreSQL recorre las filas en otro orden: con varias a la vez solo cuenta qué se apuntó
            if t == "bit" && !exact {
                l.sort_by_key(|r| format!("{:?}", r[..4].iter().map(|c| c.text().map(|s| s.to_string())).collect::<Vec<_>>()));
            }
            out.extend(l);
        }
        out
    }
    fn equal(a: &[Vec<crate::db::Cell>], b: &[Vec<crate::db::Cell>]) -> bool {
        let bit = |c: &crate::db::Cell| match c.text().as_deref() { Some("true" | "t") => Some("1".to_string()), Some("false" | "f") => Some("0".into()), Some(x) if x.contains(':') && x.contains('.') => Some(x.trim_end_matches('0').trim_end_matches('.').into()), x => x.map(Into::into) };
        a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.len() == y.len() && x.iter().zip(y).all(|(x, y)| alike(x, y, false, false) || bit(x) == bit(y)))
    }
    /// Quita los triggers, rutinas y vistas de la prueba y vacía las tablas.
    async fn reset(c: &mut Conn, m: &Model) {
        let e = c.engine();
        let mut l = vec![];
        for v in m.views.iter().filter(|v| v.1 != "caros") {
            l.push(format!("drop view {}", v.1));
        }
        for t in &m.triggers {
            l.push(format!("drop trigger {}{}", t.name, if e == Postgres { format!(" on {}", t.table) } else { String::new() }));
        }
        l.extend(m.routines.iter().flat_map(|r| &r.list).map(|r| r.drop_sql(e)));
        for t in ["item", "bit", "total"] {
            l.push(match e { Postgres => format!("truncate {t} restart identity"), Mysql => format!("truncate {t}"), _ => format!("delete from {t}") });
        }
        if e == Sqlite {
            l.push("delete from sqlite_sequence".into());
        }
        for q in l {
            c.exec(&q).await.unwrap_or_else(|m| panic!("{q}: {m}"));
        }
    }

    /// Cambios que siempre significan otra cosa.
    fn altered(l: &[String]) -> Vec<Vec<String>> {
        let swaps = [("AFTER ", "BEFORE "), ("BEFORE ", "AFTER "), (" INSERT ON", " DELETE ON"), ("NEW.", "OLD."), (" + ", " - "), (" > ", " >= "), (" < ", " <= "), ("'alta'", "'Alta'"), ("'precio'", "'precio '"), (" 1", " 2"), ("(7,", "(8,"), ("INSERT INTO", "DELETE FROM"), ("RETURN ", "RETURN 1 + "), (" INT)", " BIGINT)"), (" integer)", " bigint)"), ("IF ", "IF NOT "), ("RAISE EXCEPTION", "RAISE NOTICE"), ("IS NOT TRUE", "IS TRUE")];
        let mut out: Vec<Vec<String>> = swaps.iter().map(|(a, c)| l.iter().map(|s| s.replacen(a, c, 1)).collect::<Vec<_>>()).filter(|v| v != l).collect();
        out.push(l.iter().map(|s| s.replacen("END", "INSERT INTO bit (n) VALUES (1); END", 1)).collect());
        out
    }

    async fn tour(ka: &str, kb: &str, hard: bool) {
        let (na, nb) = (format!("p_{ka}_{kb}_a{}", u8::from(hard)), format!("p_{ka}_{kb}_b{}", u8::from(hard)));
        let (Some((mut a, da)), Some((mut b, db))) = (fresh(ka, &na).await, fresh(kb, &nb).await) else { return };
        for q in base(ka) {
            a.exec(q).await.unwrap();
        }
        for q in base(kb) {
            b.exec(q).await.unwrap();
        }
        let (mut bad, mut good, mut no) = (vec![], 0, 0);
        let (mut level, mut lost, mut other) = (0, 0, 0);
        for (flags, make, ops) in if hard { traps(ka) } else { cases(ka) } {
            let what = make[0];
            let start = bad.len();
            for q in make {
                if let Err(m) = a.exec(q).await {
                    bad.push(format!("ORIGEN {m}\n   {q}"));
                }
            }
            let ma = model(&mut Side { db: &da, c: &mut a }).await.unwrap();
            let mut x = context(&mut a, &da, &mut b, &db).await;
            x.keys = ["item", "bit", "total"].into_iter().map(|t| (t.to_string(), vec![vec!["id".to_string()]])).collect();
            let views: Vec<_> = ma.views.iter().map(|v| (v.0.clone(), v.1.clone(), v.3.clone())).collect();
            let none = vec![];
            let list = ma.routines.as_ref().map_or(&none, |r| &r.list);
            let r = x.programs(&views, list, &ma.triggers);
            let errs: Vec<String> = [&r.routines, &r.triggers].into_iter().flatten().filter_map(|x| x.1.as_ref().err().cloned()).collect();
            if let Some(want) = flags.split(';').find_map(|f| f.strip_prefix(&format!("{kb}="))) {
                no += 1;
                if errs.is_empty() || !errs.iter().any(|e| want.split('|').any(|w| e.contains(w))) {
                    bad.push(format!("DEBÍA RECHAZARSE ({want}) {errs:?}\n   {what}"));
                }
                reset(&mut a, &ma).await;
                continue;
            }
            if hard && !errs.is_empty() {
                println!("{ka}→{kb} no: {}\n      {errs:?}", make.join("\n   "));
                no += 1;
                reset(&mut a, &ma).await;
                continue;
            }
            if !errs.is_empty() {
                bad.push(format!("RECHAZADA {errs:?}\n   {what}"));
                reset(&mut a, &ma).await;
                continue;
            }
            let done: Vec<&Done> = r.routines.iter().chain(r.views.iter().filter(|v| views[v.0].1 != "caros")).chain(&r.triggers).map(|x| x.1.as_ref().unwrap()).collect();
            let mut skip = false;
            for d in &done {
                if std::env::var("CASTORSIN_SHOW").is_ok() {
                    println!("---- {ka}→{kb}\n{}\n   {:?}", d.sql, d.notes);
                }
                for q in &d.before {
                    b.exec(q).await.unwrap();
                }
                for q in if d.stmts.is_empty() { std::slice::from_ref(&d.sql) } else { &d.stmts } {
                    if let Err(m) = b.exec(q).await {
                        if m.contains("log_bin_trust") && d.notes.iter().any(|n| n.contains("log_bin_trust")) {
                            println!("AVISADA {what}: {m}");
                            skip = true;
                        } else {
                            bad.push(format!("CREAR {m}\n{q}"));
                        }
                    }
                }
            }
            if skip {
                let mb = model(&mut Side { db: &db, c: &mut b }).await.unwrap();
                reset(&mut b, &mb).await;
                reset(&mut a, &ma).await;
                continue;
            }
            let told = hard && done.iter().flat_map(|d| &d.notes).any(|n| ["mayúsculas", "mitad", "entre cero", "UNSIGNED"].iter().any(|w| n.contains(w)));
            let before = bad.len();
            let sql = done.iter().map(|d| d.sql.clone()).collect::<Vec<_>>().join("\n\n");
            for q in if ops.is_empty() { OPS } else { ops } {
                if q.starts_with("select") {
                    let (ra, rb) = (a.run(q, 99).await, b.run(q, 99).await);
                    match (ra, rb) {
                        (Ok(p), Ok(q2)) if equal(&p.rows, &q2.rows) => {}
                        (Err(_), Err(_)) => {}
                        (p, q2) => bad.push(format!("LEE {q}\n   {:?}\n   {:?}\n{sql}", p.map(|x| x.rows), q2.map(|x| x.rows))),
                    }
                    continue;
                }
                let (ra, rb) = (a.exec(q).await, b.exec(q).await);
                if ra.is_ok() != rb.is_ok() {
                    bad.push(format!("DISTINTO {q}\n   {ra:?}\n   {rb:?}\n{sql}"));
                    break;
                }
                // Una fila que falla gasta su número en unos motores y en otros no
                let (mut pa, mut pb) = (dump(&mut a, q.starts_with("call")).await, dump(&mut b, q.starts_with("call")).await);
                if ra.is_err() {
                    for (c, k) in [(&mut a, ka), (&mut b, kb)] {
                        for t in ["item", "bit"] {
                            let next = c.texts(&format!("select coalesce(max(id), 0) + 1 from {t}")).await.unwrap()[0][0].clone().unwrap();
                            match k {
                                "my" => c.exec(&format!("alter table {t} auto_increment = {next}")).await.unwrap(),
                                "pg" => { c.texts(&format!("select setval('{t}_id_seq', {next}, false)")).await.unwrap(); }
                                _ => {}
                            }
                        }
                    }
                    (pa, pb) = (dump(&mut a, q.starts_with("call")).await, dump(&mut b, q.starts_with("call")).await);
                }
                if !equal(&pa, &pb) {
                    let show = |l: &[Vec<crate::db::Cell>]| l.iter().map(|r| format!("     {}", r.iter().map(|c| c.text().unwrap_or("∅".into()).to_string()).collect::<Vec<_>>().join(" | "))).collect::<Vec<_>>().join("\n");
                    bad.push(format!("DATOS tras {q}\n{}\n   y\n{}\n{sql}", show(&pa), show(&pb)));
                    break;
                }
            }
            // Una diferencia avisada vale; una callada, no
            if told && bad.len() > before {
                println!("AVISADA {}", bad.drain(before..).collect::<Vec<_>>().join("\n"));
            }
            // Leído del servidor es lo mismo, y nada más lo es
            let mb = model(&mut Side { db: &db, c: &mut b }).await.unwrap();
            let read = |d: &Done| -> Vec<String> {
                if d.names.is_empty() {
                    mb.routines.iter().flat_map(|r| &r.list).filter(|r| r.name == d.to.1).map(|r| r.create.clone()).collect()
                } else {
                    mb.triggers.iter().filter(|t| d.names.contains(&t.name)).flat_map(|t| t.create.clone()).collect()
                }
            };
            for d in done.iter().filter(|d| d.stmts.is_empty()) {
                let v = mb.views.iter().find(|v| v.1 == d.to.1).unwrap();
                if !x.same(&d.sql, &v.3) {
                    bad.push(format!("FORMA\n {}\n {}", x.canon(&d.sql), x.canon(&v.3)));
                }
            }
            let progs: Vec<&&Done> = done.iter().filter(|d| !d.stmts.is_empty()).collect();
            for (i, d) in progs.iter().enumerate() {
                let there = read(d);
                if !x.same_program(&d.stmts, &there) {
                    bad.push(format!("FORMA\n {:#?}\n {:#?}\n {there:#?}", x.canon_program(&d.stmts), x.canon_program(&there)));
                }
                for v in altered(&d.stmts) {
                    if x.same_program(&v, &there) {
                        bad.push(format!("CONFUNDE\n{}\n   con\n{}", v.join(";\n"), there.join(";\n")));
                    }
                }
                for o in &progs[..i] {
                    if x.same_program(&o.stmts, &there) {
                        bad.push(format!("CONFUNDE DOS\n{}\n{}", o.sql, d.sql));
                    }
                }
            }
            // De vuelta al motor de origen: igual que el original, rechazado o escrito de otra forma
            if !hard && bad.len() == start {
                let mut y = context(&mut b, &db, &mut a, &da).await;
                y.keys = x.keys.clone();
                let views: Vec<_> = mb.views.iter().map(|v| (v.0.clone(), v.1.clone(), v.3.clone())).collect();
                let back = y.programs(&views, mb.routines.as_ref().map_or(&none, |r| &r.list), &mb.triggers);
                let of = |d: &Done| -> Vec<String> {
                    if d.names.is_empty() {
                        list.iter().filter(|r| r.name.eq_ignore_ascii_case(&d.to.1)).map(|r| r.create.clone()).collect()
                    } else {
                        ma.triggers.iter().filter(|t| d.names.contains(&t.name)).flat_map(|t| t.create.clone()).collect()
                    }
                };
                let all: Vec<_> = back.routines.iter().chain(&back.triggers).map(|x| &x.1).collect();
                let refused: Vec<_> = all.iter().filter_map(|r| r.as_ref().err()).collect();
                let differ: Vec<_> = all.iter().filter_map(|r| r.as_ref().ok()).filter(|d| !y.same_program(&d.stmts, &of(d))).collect();
                if let Some(d) = differ.first() {
                    other += 1;
                    println!("VUELTA {ka}→{kb}→{ka} distinta\n   {:?}\n   {:?}", y.canon_program(&of(d)), y.canon_program(&d.stmts));
                } else if refused.is_empty() {
                    level += 1;
                } else {
                    lost += 1;
                    println!("VUELTA {ka}→{kb}→{ka} rechazada {refused:?}\n   {what}");
                }
            }
            // Lo que lo quita lo quita del todo
            for v in mb.views.iter().filter(|v| v.1 != "caros") {
                b.exec(&format!("drop view {}", v.1)).await.unwrap();
            }
            for q in done.iter().rev().flat_map(|d| &d.drop) {
                if let Err(m) = b.exec(q).await {
                    bad.push(format!("QUITAR {m}\n   {q}"));
                }
            }
            let left = model(&mut Side { db: &db, c: &mut b }).await.unwrap();
            if !left.triggers.is_empty() || left.routines.iter().any(|r| !r.list.is_empty()) {
                bad.push(format!("QUEDA ALGO {:?}", done.iter().map(|d| &d.drop).collect::<Vec<_>>()));
            }
            reset(&mut b, &left).await;
            reset(&mut a, &ma).await;
            good += usize::from(bad.len() == start);
        }
        println!("{ka}→{kb}: {good} casos iguales y {no} rechazados");
        if !hard {
            println!("{ka}→{kb}→{ka}: {level} casos sin diferencias, {lost} no se traducen de vuelta y {other} se ven distintos");
            // Los demás cambian de verdad (nombres, permisos, bucles reescritos); que no sean más
            let least = match (ka, kb) { ("my", "pg") | ("li", "pg") => 5, ("pg", "li") => 4, ("li", "my") => 3, _ => 2 };
            if level < least {
                bad.push(format!("VUELTA: {level} casos sin diferencias, y eran {least}"));
            }
        }
        drop((a, b));
        clean(ka, &na).await;
        clean(kb, &nb).await;
        assert!(bad.is_empty(), "{ka}→{kb}: {} fallos\n{}", bad.len(), bad.join("\n\n"));
    }

    #[test]
    fn programs_same() {
        let l = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let my = Ctx::new(Postgres, Mysql);
        let a = l(&["CREATE TRIGGER `t` BEFORE INSERT ON `item`\nFOR EACH ROW\nBEGIN\n  SET NEW.`cant` = 1;\nEND"]);
        for (b, y) in [
            ("create trigger t before insert on item for each row begin /* x */ set new.cant=1; end;", true),
            ("create trigger t before insert on item for each row set new.cant = 1", true),
            ("create trigger t before update on item for each row begin set new.cant = 1; end", false),
            ("create trigger t before insert on otra for each row begin set new.cant = 1; end", false),
            ("create trigger t before insert on item for each row begin set new.cant = '1'; end", false),
            ("esto no es SQL '", false),
        ] {
            assert_eq!(my.same_program(&a, &l(&[b])), y, "{b}");
        }
        let pg = Ctx::new(Mysql, Postgres);
        let f = "create function public.f() returns trigger language plpgsql as $$ begin new.n := 1; return new; end $$";
        let t = "create trigger t before insert or update of a on item for each row execute function f()";
        for (b, y) in [
            (l(&["CREATE OR REPLACE FUNCTION public.otra()\n RETURNS trigger\n LANGUAGE plpgsql\nAS $function$ BEGIN NEW.n := 1; RETURN NEW; END $function$", "CREATE TRIGGER t BEFORE UPDATE OF a OR INSERT ON public.item FOR EACH ROW EXECUTE FUNCTION public.otra()"]), true),
            (l(&[&f.replace("returns trigger", "returns trigger security definer"), t]), false),
            (l(&[&f.replace("return new", "return null"), t]), false),
            (l(&[f, &t.replace(" of a", "")]), false),
            (l(&[f, &t.replace("f()", "f('x')")]), false),
            (l(&[f, &t.replace("item for", "item referencing new table as x for")]), false),
            (l(&[f, &t.replace("row execute", "row when (new.n > 1) execute")]), false),
            (l(&[t]), false),
            (l(&[f]), false),
        ] {
            assert_eq!(pg.same_program(&l(&[f, t]), &b), y, "{b:?}");
        }
        let g = "create function f(a numeric, b text default 'x') returns int language sql as 'select 1'";
        assert!(pg.same_program(&l(&[g]), &l(&["CREATE FUNCTION public.f(a numeric, b text DEFAULT 'x'::text) RETURNS integer LANGUAGE sql AS $$ SELECT 1 $$"])));
        for (a, c) in [("'x'", "'y'"), ("numeric", "int"), ("returns int", "returns bigint"), ("sql as", "sql strict as"), ("(a ", "(c "), ("select 1", "select 2"), ("function f", "function \"F\"")] {
            assert!(!pg.same_program(&l(&[g]), &l(&[&g.replace(a, c)])), "{c}");
        }
        assert!(!pg.same_program(&[], &[]));
        // Lo que iguala `tidy`, y lo que se le parece y no es lo mismo
        let body = |c: &Ctx, a: &str, b: &str| {
            let f = |s: &str| if c.to == Postgres { l(&[&format!("create procedure p(v int) language plpgsql as $x$ {s} $x$")]) } else { l(&[&format!("create procedure p(v int) {s}")]) };
            c.same_program(&f(a), &f(b))
        };
        for (a, b, y) in [
            ("set v = 1, @a = 2", "begin set v = 1; set @a = 2; end", false),
            ("begin set v = 1, v = ifnull(v, 2); end", "begin set v = 1; set v = coalesce(v, 2); end", true),
            ("begin declare v int; set v = 1; end", "set v = 1", false),
            ("a: begin leave a; end", "leave a", false),
            ("begin if (v > 1) then set v = 2; end if; end", "if v > 1 then set v = 2; end if", true),
            ("begin if (v > 1) or v < 0 then set v = 2; end if; end", "if v > 1 or v < 0 then set v = 2; end if", false),
            ("insert into t set a = 1, b = f(2, 3)", "insert into t (a, b) values (1, f(2, 3))", true),
            ("insert into t set a = 1, b = 2", "insert into t (b, a) values (1, 2)", false),
            ("update t set n = t.n + 1 where t.id = 1", "update t set n = n + 1 where id = 1", true),
            ("update t set n = 1 where t.v = 1", "update t set n = 1 where v = 1", false),
            ("begin declare n int; update t set a = t.n; end", "begin declare n int; update t set a = n; end", false),
            ("delete from t where t.id in (select id from u)", "delete from t where id in (select id from u)", false),
            ("delete from t using t join u where t.n = 1", "delete from t using t join u where n = 1", false),
            ("update t, u set t.n = 1", "update t, u set n = 1", false),
        ] {
            assert_eq!(body(&my, a, b), y, "{a} / {b}");
        }
        let mut pg = Ctx::new(Mysql, Postgres);
        let obj = |s: &str, n: &str| Obj { from: ("".into(), n.into()), to: (s.into(), n.into()), cols: vec![], whole: true };
        pg.objs = vec![obj("public", "t"), obj("public", "u"), obj("otro", "u")];
        for (a, b, y) in [
            ("begin delete from public.t; end", "begin delete from t; end", true),
            ("begin delete from public.u; end", "begin delete from u; end", false),
            ("begin delete from otro.t; end", "begin delete from t; end", false),
            ("begin delete from public.z; end", "begin delete from z; end", false),
            ("begin begin v := 1; end; end", "begin v := 1; end", false),
            ("begin insert into t values (1) on conflict (id) do update set n = t.n; end", "begin insert into t values (1) on conflict (id) do update set n = n; end", false),
            ("begin for n in 1..2 loop update t set a = t.n; end loop; end", "begin for n in 1..2 loop update t set a = n; end loop; end", false),
        ] {
            assert_eq!(body(&pg, a, b), y, "{a} / {b}");
        }
        let ret = |w: &str, r: &str| l(&[&f.replace("return new", r), &format!("create trigger t {w} insert on item for each row execute function f()")]);
        assert!(pg.same_program(&ret("after", "return new"), &ret("after", "return null")));
        assert!(!pg.same_program(&ret("before", "return new"), &ret("before", "return null")));
    }

    macro_rules! tours {
        ($($n:ident $a:literal $b:literal)*) => { $(#[tokio::test] async fn $n() { tour($a, $b, false).await; tour($a, $b, true).await; })* };
    }
    tours! { programs_my_pg "my" "pg" programs_my_li "my" "li" programs_pg_my "pg" "my" programs_pg_li "pg" "li" programs_li_my "li" "my" programs_li_pg "li" "pg" }
}
