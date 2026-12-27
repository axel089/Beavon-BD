//! Traducción de expresiones, consultas y vistas entre MySQL, PostgreSQL y SQLite.
//!
//! Uso: se crea un `Ctx` con los motores, se le enseñan las tablas de los dos lados (`table`) y se piden traducciones:
//!   `ctx.views(..)`   todas las vistas, ya en el orden en que hay que crearlas
//!   `ctx.view(..)`    una vista; al traducirse queda registrada y otras la pueden usar
//!   `ctx.select(..)`  una consulta suelta
//!   `ctx.expr(..)`    una expresión (condición, valor para un campo...), también dentro de un trigger o una rutina:
//!                     `row` declara NEW y OLD, `var` declara variables y parámetros
//!   `ctx.same(..)`    dice si dos definiciones del motor de destino son la misma, aunque el servidor haya reescrito una
//!   `parse_query`, `parse_expr`, `lex` y `show` dan el árbol y las piezas a quien necesite más.
//!
//! Solo se traduce lo que está en la lista de cosas conocidas. Lo demás devuelve `Err` con el motivo, escrito para seguir a «no se traduce porque».
//! Lo que cambia un poco sin poder evitarse (mayúsculas en MySQL, decimales en SQLite...) se traduce y se cuenta en `Done::notes`.
//!
//! Por dentro: texto → piezas (`lex`) → árbol común (`X`, `Query`) → `Tr` resuelve nombres y tipos y cambia lo que haga falta → `show`.
//! Cuando el origen y el destino son el mismo motor, `Tr` no traduce: deja la forma normal con la que compara `same`.
use crate::{
    compare::sql_name,
    db::{unhex, Engine, Res},
    ddl::{ident, lit},
    sandbox,
    schema::Column,
    split::{self, Kind as K},
    transfer::twin,
    translate::{self, Enums, Kind},
};
use Engine::*;

/// Triggers, procedimientos y funciones. Va dentro de este módulo para usar sus piezas sin hacerlas públicas.
#[path = "dialect_prog.rs"]
pub mod prog;

// ---------------------------------------------------------------- piezas

#[derive(Clone, Debug, PartialEq)]
pub enum T {
    Word(String),
    /// Nombre entre comillas.
    Name(String),
    /// Texto, ya sin comillas ni escapes.
    Str(String),
    Hex(String),
    Num(String),
    /// `@x` de MySQL y `$1` de PostgreSQL.
    Var(String),
    Op(String),
}

#[derive(Clone, Debug)]
pub struct Tok {
    pub t: T,
    pub at: usize,
    pub end: usize,
}

/// Texto de una cadena tal como la guarda el motor. `None` si no se cierra o su escape no se conoce.
fn decode(e: Engine, s: &str) -> Option<String> {
    if e == Postgres && s.starts_with('$') {
        let tag = &s[..s[1..].find('$')? + 2];
        return s.strip_prefix(tag)?.strip_suffix(tag).map(Into::into);
    }
    let escaped = e == Mysql || s.starts_with(['e', 'E']);
    let s = s.trim_start_matches(['e', 'E']);
    let q = s.chars().next()?;
    let mut it = s[1..].chars();
    let mut out = String::new();
    loop {
        match it.next()? {
            '\\' if escaped => match (it.next()?, e) {
                ('n', _) => out.push('\n'),
                ('t', _) => out.push('\t'),
                ('r', _) => out.push('\r'),
                ('b', _) => out.push('\u{8}'),
                ('f', Postgres) => out.push('\u{c}'),
                ('0', Mysql) => out.push('\0'),
                ('Z', Mysql) => out.push('\u{1a}'),
                // MySQL conserva la barra para LIKE
                (c @ ('%' | '_'), Mysql) => out.extend(['\\', c]),
                ('x' | 'u' | 'U' | '0'..='7', Postgres) => return None,
                (c, _) => out.push(c),
            },
            c if c == q => match it.next() {
                None => return Some(out),
                Some(c) if c == q => out.push(q),
                _ => return None,
            },
            c => out.push(c),
        }
    }
}

/// Piezas de un texto SQL. En MySQL, antes hay que abrir los comentarios ejecutables (`open`).
pub fn lex(e: Engine, sql: &str) -> Res<Vec<Tok>> {
    let v = split::tokens(e, sql);
    let at = |i: usize| v[i].s.as_ptr() as usize - sql.as_ptr() as usize;
    let end = |i: usize| at(i) + v[i].s.len();
    let near = |i: usize| i + 1 < v.len() && end(i) == at(i + 1);
    let mut out: Vec<Tok> = vec![];
    let mut i = 0;
    while i < v.len() {
        let from = i;
        let s = v[i].s;
        let t = match v[i].kind {
            K::Text => {
                let d = decode(e, s).ok_or_else(|| format!("tiene un texto con un escape que no se reconoce ({})", crate::output::clip(s, 40)))?;
                let national = matches!(out.last(), Some(Tok { t: T::Word(w), .. }) if w.eq_ignore_ascii_case("n") && near(from - 1));
                match out.last_mut() {
                    // 'a' 'b' es un solo texto en MySQL
                    Some(Tok { t: T::Str(p), end: z, .. }) if e == Mysql => {
                        p.push_str(&d);
                        *z = end(i);
                        i += 1;
                        continue;
                    }
                    Some(Tok { t: T::Word(w), .. }) if e == Mysql && w.starts_with("_utf8") || national => {
                        out.pop();
                    }
                    Some(Tok { t: T::Word(w), .. }) if near(from - 1) && w.eq_ignore_ascii_case("x") => {
                        out.pop();
                        out.push(Tok { t: T::Hex(d.to_ascii_lowercase()), at: at(i - 1), end: end(i) });
                        i += 1;
                        continue;
                    }
                    Some(Tok { t: T::Word(w), .. }) if near(from - 1) && (w.eq_ignore_ascii_case("b") || w.starts_with('_')) => return Err(format!("usa un literal {w}'…'")),
                    _ => {}
                }
                T::Str(d)
            }
            K::Name => T::Name(v[i].name().unwrap_or_default()),
            K::Word => T::Word(s.into()),
            K::Num => {
                let mut n = s.to_string();
                if let (Mysql, Some(h), Some(T::Word(w))) = (e, s.strip_prefix("0x"), out.last().map(|t| &t.t)) {
                    if w.starts_with("_utf8") {
                        let h = unhex(&h.to_ascii_lowercase())?;
                        out.pop();
                        out.push(Tok { t: T::Str(String::from_utf8(h).map_err(|_| "tiene un texto que no es UTF-8")?), at: at(i), end: end(i) });
                        i += 1;
                        continue;
                    }
                }
                if n.ends_with(['e', 'E']) && near(i) && matches!(v[i + 1].s, "+" | "-") && near(i + 1) {
                    n = format!("{n}{}{}", v[i + 1].s, v[i + 2].s);
                    i += 2;
                }
                // 1..n de PL/pgSQL
                if let (Postgres, Some((a, c))) = (e, n.split_once("..")) {
                    let (from, to) = (at(from), end(i));
                    let mid = from + a.len();
                    out.push(Tok { t: T::Num(a.into()), at: from, end: mid });
                    out.push(Tok { t: T::Op("..".into()), at: mid, end: mid + 2 });
                    if !c.is_empty() {
                        let t = if c.parse::<f64>().is_ok() { T::Num(c.into()) } else if c.contains('.') { return Err(format!("usa «{n}», que no es un número normal")) } else { T::Word(c.into()) };
                        out.push(Tok { t, at: mid + 2, end: to });
                    }
                    i += 1;
                    continue;
                }
                if !n.starts_with(|c: char| c.is_ascii_digit()) || n.parse::<f64>().is_err() {
                    return Err(format!("usa «{n}», que no es un número normal"));
                }
                T::Num(n)
            }
            K::Punct => {
                let next = if near(i) { v[i + 1].s } else { "" };
                let after_name = i > 0 && near(i - 1) && matches!(v[i - 1].kind, K::Word | K::Name);
                if s == "." && !after_name && near(i) && v[i + 1].kind == K::Num {
                    i += 1;
                    T::Num(format!("0.{next}"))
                } else if s == "$" && next.starts_with(|c: char| c.is_ascii_digit()) || s == "@" && e == Mysql && near(i) && matches!(v[i + 1].kind, K::Word | K::Name) {
                    i += 1;
                    T::Var(format!("{s}{next}"))
                } else if matches!((s, next), ("=", "=") | (".", ".") | ("|", "|") | ("&", "&") | ("-", ">" | ">>") | ("#", ">" | ">>") | (":", "=")) {
                    i += 1;
                    T::Op(if s == "=" { s.into() } else { format!("{s}{next}") })
                } else {
                    T::Op(match s { "!=" | "==" => if s == "==" { "=" } else { "<>" }, s => s }.into())
                }
            }
        };
        out.push(Tok { t, at: at(from), end: end(i) });
        i += 1;
    }
    Ok(out)
}

/// MySQL: los comentarios `/*! … */` se ejecutan, así que se leen como SQL.
pub fn open(e: Engine, sql: &str) -> String {
    if e == Mysql && sql.contains("/*") { sandbox::unwrap(sql) } else { sql.into() }
}

// ---------------------------------------------------------------- árbol

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum What {
    Null,
    True,
    False,
}

/// Expresión. El mismo árbol sirve para los tres motores: `parse` unifica los nombres de lo que significa lo mismo.
#[derive(Clone, Debug, PartialEq)]
pub enum X {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Hex(String),
    Var(String),
    /// Ya escrito para el destino.
    Raw(String),
    /// Nombre por resolver: columna, tabla.columna o base.tabla.columna.
    Path(Vec<String>),
    /// Columna ya resuelta.
    Col(String, String),
    Neg(Box<X>),
    Not(Box<X>),
    /// AND (`true`) u OR.
    Logic(bool, Vec<X>),
    /// Aritmética y comparaciones. `<=>` es la igualdad que admite NULL en los tres motores.
    Bin(String, Box<X>, Box<X>),
    Is(Box<X>, What),
    /// LIKE, ILIKE o GLOB, con su carácter de escape.
    Like(String, Box<X>, Box<X>, Option<String>),
    Between(Box<X>, Box<X>, Box<X>),
    In(Box<X>, Vec<X>),
    InQ(Box<X>, Box<Query>),
    Exists(Box<Query>),
    Sub(Box<Query>),
    Case(Option<Box<X>>, Vec<(X, X)>, Option<Box<X>>),
    Cast(Box<X>, String),
    /// Unión de textos que da NULL si alguno lo es: `||`, o CONCAT en MySQL.
    Concat(Vec<X>),
    Interval(Box<X>, String),
    Zone(Box<X>, Box<X>),
    Call(Box<Call>),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Call {
    pub name: String,
    pub args: Vec<X>,
    pub star: bool,
    pub distinct: bool,
    pub order: Vec<Ord>,
    pub filter: Option<X>,
    pub over: Option<Over>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Over {
    pub name: String,
    pub part: Vec<X>,
    pub order: Vec<Ord>,
    pub frame: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Ord {
    pub x: X,
    pub desc: bool,
    /// NULLS FIRST o LAST, si se dice.
    pub first: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cte {
    pub name: String,
    pub cols: Vec<String>,
    pub q: Query,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Query {
    pub with: Vec<Cte>,
    pub recursive: bool,
    pub body: Body,
    pub order: Vec<Ord>,
    pub limit: Option<X>,
    pub offset: Option<X>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    Select(Box<Select>),
    /// UNION, UNION ALL, INTERSECT o EXCEPT.
    Set(String, Box<Query>, Box<Query>),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Select {
    pub distinct: bool,
    pub items: Vec<Item>,
    pub from: Option<From>,
    pub cond: Option<X>,
    pub group: Vec<X>,
    pub having: Option<X>,
    pub windows: Vec<(String, Over)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// `Path` acabado en `*` si son todas las columnas.
    pub x: X,
    pub alias: Option<String>,
    /// Cómo estaba escrita, que en SQLite es el nombre de la columna.
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum From {
    /// Esquema (vacío si no se dice), nombre y alias.
    Table(String, String, String),
    Sub(Box<Query>, String, Vec<String>),
    /// CROSS, INNER, LEFT o FULL. Un RIGHT JOIN se lee como LEFT con los lados cambiados (`flip`).
    Join { kind: &'static str, l: Box<From>, r: Box<From>, on: Option<X>, using: Vec<String>, natural: bool, flip: bool },
}

fn b(x: X) -> Box<X> {
    Box::new(x)
}
fn n(i: i64) -> X {
    X::Num(i.to_string())
}
fn s(t: &str) -> X {
    X::Str(t.into())
}
fn bin(op: &str, l: X, r: X) -> X {
    X::Bin(op.into(), b(l), b(r))
}
fn cast(x: X, ty: &str) -> X {
    X::Cast(b(x), ty.into())
}
pub fn call(name: &str, args: Vec<X>) -> X {
    X::Call(Box::new(Call { name: name.into(), args, ..Default::default() }))
}
fn not(x: X) -> X {
    X::Not(b(x))
}
fn logic(and: bool, l: Vec<X>) -> X {
    let mut out = vec![];
    for x in l {
        match x {
            X::Logic(a, v) if a == and => out.extend(v),
            x => out.push(x),
        }
    }
    if out.len() == 1 { out.remove(0) } else { X::Logic(and, out) }
}
fn concat(l: Vec<X>) -> X {
    let mut out = vec![];
    for x in l {
        match x {
            X::Concat(v) => out.extend(v),
            x => out.push(x),
        }
    }
    X::Concat(out)
}

// ---------------------------------------------------------------- lectura

struct P {
    e: Engine,
    /// `||` une textos.
    pipes: bool,
    sql: String,
    v: Vec<Tok>,
    i: usize,
    depth: usize,
}

/// Palabras que no pueden ser un alias sin AS.
const STOP: &str = " FROM WHERE GROUP HAVING ORDER LIMIT OFFSET UNION INTERSECT EXCEPT ON USING JOIN LEFT RIGHT INNER OUTER CROSS NATURAL FULL WINDOW AS FETCH FOR WITH AND OR NOT XOR THEN WHEN ELSE END IS IN LIKE ILIKE BETWEEN REGEXP RLIKE GLOB SEPARATOR ASC DESC NULLS STRAIGHT_JOIN INTO COLLATE ESCAPE DIV MOD SET DO LOOP LATERAL TABLESAMPLE USE FORCE IGNORE PARTITION INDEXED ROWS RANGE GROUPS AT ISNULL NOTNULL MATCH SIMILAR ";
const CMP: [&str; 7] = ["=", "<>", "<", "<=", ">", ">=", "<=>"];

type R = Res<X>;

impl P {
    fn new(e: Engine, mode: &str, sql: &str) -> Res<P> {
        let mode = mode.to_ascii_uppercase();
        for m in ["ANSI_QUOTES", "NO_BACKSLASH_ESCAPES", "HIGH_NOT_PRECEDENCE", "REAL_AS_FLOAT"] {
            if e == Mysql && mode.contains(m) {
                return Err(format!("se escribió con el modo SQL {m}, que cambia cómo se lee"));
            }
        }
        let sql = open(e, sql);
        let v = lex(e, &sql)?;
        Ok(P { e, pipes: e != Mysql || mode.contains("PIPES_AS_CONCAT"), sql, v, i: 0, depth: 0 })
    }
    fn at(&self, i: usize) -> Option<&T> {
        self.v.get(self.i + i).map(|t| &t.t)
    }
    fn is_at(&self, i: usize, w: &str) -> bool {
        match self.at(i) {
            Some(T::Word(x)) => x.eq_ignore_ascii_case(w),
            Some(T::Op(x)) => x == w,
            _ => false,
        }
    }
    fn is(&self, w: &str) -> bool {
        self.is_at(0, w)
    }
    fn any(&self, l: &[&str]) -> bool {
        l.iter().any(|w| self.is(w))
    }
    fn eat(&mut self, w: &str) -> bool {
        let y = self.is(w);
        self.i += usize::from(y);
        y
    }
    fn here(&self) -> String {
        match self.v.get(self.i) {
            Some(t) => crate::output::clip(&self.sql[t.at..t.end], 40).to_string(),
            None => "el final".into(),
        }
    }
    fn odd<A>(&self) -> Res<A> {
        Err(format!("usa algo que no se reconoce cerca de «{}»", self.here()))
    }
    fn need(&mut self, w: &str) -> Res<()> {
        if self.eat(w) { Ok(()) } else { self.odd() }
    }
    fn name(&mut self) -> Res<String> {
        let r = match self.at(0) {
            Some(T::Word(w)) => if self.e == Postgres { w.to_lowercase() } else { w.clone() },
            Some(T::Name(w)) => w.clone(),
            _ => return self.odd(),
        };
        self.i += 1;
        Ok(r)
    }
    fn names(&mut self) -> Res<Vec<String>> {
        let mut l = vec![];
        if self.eat("(") {
            loop {
                l.push(self.name()?);
                if !self.eat(",") {
                    break;
                }
            }
            self.need(")")?;
        }
        Ok(l)
    }
    fn alias(&mut self) -> Res<Option<String>> {
        if self.eat("AS") {
            if let Some(T::Str(s)) = self.at(0) {
                let s = s.clone();
                self.i += 1;
                return Ok(Some(s));
            }
            return self.name().map(Some);
        }
        match self.at(0) {
            Some(T::Name(_)) => self.name().map(Some),
            Some(T::Word(w)) if !STOP.contains(&format!(" {} ", w.to_ascii_uppercase())) => self.name().map(Some),
            _ => Ok(None),
        }
    }
    fn list(&mut self) -> Res<Vec<X>> {
        let mut l = vec![self.expr(0)?];
        while self.eat(",") {
            l.push(self.expr(0)?);
        }
        Ok(l)
    }

    fn selects(&self, i: usize) -> bool {
        self.is_at(i, "SELECT") || self.is_at(i, "WITH") || self.is_at(i, "VALUES")
    }

    fn query(&mut self) -> Res<Query> {
        self.depth += 1;
        if self.depth > 40 {
            return Err("anida demasiadas partes".into());
        }
        let (mut with, mut recursive) = (vec![], false);
        if self.eat("WITH") {
            recursive = self.eat("RECURSIVE");
            loop {
                let name = self.name()?;
                let cols = self.names()?;
                self.need("AS")?;
                self.eat("NOT");
                self.eat("MATERIALIZED");
                self.need("(")?;
                let q = self.query()?;
                self.need(")")?;
                with.push(Cte { name, cols, q });
                if !self.eat(",") {
                    break;
                }
            }
        }
        let mut q = self.sets(1)?;
        let order = self.order()?;
        let (mut limit, mut offset) = (None, None);
        loop {
            if self.eat("LIMIT") {
                if !self.eat("ALL") {
                    limit = Some(self.expr(8)?);
                    if self.e != Postgres && self.eat(",") {
                        offset = limit.replace(self.expr(8)?);
                    }
                }
            } else if self.eat("OFFSET") {
                offset = Some(self.expr(8)?);
                let _ = self.eat("ROWS") || self.eat("ROW");
            } else if self.eat("FETCH") {
                let _ = self.eat("FIRST") || self.eat("NEXT");
                limit = Some(if self.any(&["ROW", "ROWS"]) { n(1) } else { self.expr(8)? });
                let _ = self.eat("ROWS") || self.eat("ROW");
                self.need("ONLY")?;
            } else {
                break;
            }
        }
        if self.is("FOR") || self.is("INTO") {
            return Err(format!("usa SELECT … {}", self.here().to_uppercase()));
        }
        self.depth -= 1;
        if !with.is_empty() || !order.is_empty() || limit.is_some() || offset.is_some() {
            if !q.with.is_empty() || !q.order.is_empty() || q.limit.is_some() || q.offset.is_some() {
                return Err("ordena o limita dos veces la misma consulta".into());
            }
            q = Query { with, recursive, body: q.body, order, limit, offset };
        }
        Ok(q)
    }

    fn sets(&mut self, min: u8) -> Res<Query> {
        let mut l = if self.is("(") {
            self.i += 1;
            let q = self.query()?;
            self.need(")")?;
            q
        } else {
            plain(Body::Select(Box::new(self.select()?)))
        };
        loop {
            // En SQLite todas pesan lo mismo; en los demás, INTERSECT va antes
            let p = if self.is("INTERSECT") && self.e != Sqlite { 2 } else { 1 };
            if !self.any(&["UNION", "INTERSECT", "EXCEPT"]) || p < min {
                return Ok(l);
            }
            let mut op = self.here().to_uppercase();
            self.i += 1;
            if self.eat("ALL") {
                op += " ALL";
            } else {
                self.eat("DISTINCT");
            }
            let r = self.sets(p + 1)?;
            l = plain(Body::Set(op, Box::new(l), Box::new(r)));
        }
    }

    fn order(&mut self) -> Res<Vec<Ord>> {
        let mut l = vec![];
        if self.eat("ORDER") {
            self.need("BY")?;
            loop {
                let x = self.expr(0)?;
                let desc = self.eat("DESC") || {
                    self.eat("ASC");
                    false
                };
                let first = if self.eat("NULLS") {
                    let f = self.eat("FIRST");
                    if !f {
                        self.need("LAST")?;
                    }
                    Some(f)
                } else {
                    None
                };
                l.push(Ord { x, desc, first });
                if !self.eat(",") {
                    break;
                }
            }
        }
        Ok(l)
    }

    fn select(&mut self) -> Res<Select> {
        if self.is("VALUES") {
            return Err("usa una lista VALUES como consulta".into());
        }
        self.need("SELECT")?;
        let mut q = Select { distinct: self.eat("DISTINCT"), ..Default::default() };
        if q.distinct && self.is("ON") {
            return Err("usa DISTINCT ON, que solo existe en PostgreSQL".into());
        }
        self.eat("ALL");
        loop {
            let from = self.i;
            // tabla.* o base.tabla.*
            let mut k = 0;
            while matches!(self.at(k), Some(T::Word(_) | T::Name(_))) && self.is_at(k + 1, ".") {
                k += 2;
            }
            let x = if self.is_at(k, "*") {
                let mut p = vec![];
                while !self.eat("*") {
                    p.push(self.name()?);
                    self.need(".")?;
                }
                p.push("*".into());
                X::Path(p)
            } else {
                self.expr(0)?
            };
            let text = self.sql[self.v[from].at..self.v[self.i - 1].end].to_string();
            let alias = self.alias()?;
            q.items.push(Item { x, alias, text });
            if !self.eat(",") {
                break;
            }
        }
        if self.eat("FROM") {
            let mut l = self.joined()?;
            while self.eat(",") {
                l = From::Join { kind: "CROSS", l: Box::new(l), r: Box::new(self.joined()?), on: None, using: vec![], natural: false, flip: false };
            }
            // «from dual» no lee ninguna tabla
            q.from = Some(l).filter(|f| !(self.e == Mysql && matches!(f, From::Table(d, t, _) if d.is_empty() && t.eq_ignore_ascii_case("dual"))));
        }
        if self.eat("WHERE") {
            q.cond = Some(self.expr(0)?);
        }
        if self.eat("GROUP") {
            self.need("BY")?;
            if self.is("ROLLUP") || self.is("CUBE") || self.is("GROUPING") {
                return Err("agrupa con ROLLUP, CUBE o GROUPING SETS".into());
            }
            q.group = self.list()?;
            if self.is("WITH") {
                return Err("agrupa con WITH ROLLUP".into());
            }
        }
        if self.eat("HAVING") {
            q.having = Some(self.expr(0)?);
        }
        if self.eat("WINDOW") {
            loop {
                let name = self.name()?;
                self.need("AS")?;
                let o = self.over()?;
                q.windows.push((name, o));
                if !self.eat(",") {
                    break;
                }
            }
        }
        Ok(q)
    }

    fn joined(&mut self) -> Res<From> {
        let mut l = self.source()?;
        loop {
            let natural = self.eat("NATURAL");
            let mut flip = false;
            let mut kind = "INNER";
            if self.eat("LEFT") {
                kind = "LEFT";
            } else if self.eat("RIGHT") {
                (kind, flip) = ("LEFT", true);
            } else if self.eat("FULL") {
                kind = "FULL";
            } else if self.eat("CROSS") {
                kind = "CROSS";
            } else if !self.eat("INNER") && !self.is("JOIN") {
                return if natural { self.odd() } else { Ok(l) };
            }
            self.eat("OUTER");
            self.need("JOIN")?;
            let r = self.source()?;
            let (mut on, mut using) = (None, vec![]);
            if self.eat("ON") {
                on = Some(self.expr(0)?);
            } else if self.eat("USING") {
                using = self.names()?;
            }
            // En MySQL y SQLite, JOIN sin condición es CROSS, y CROSS con condición es INNER
            kind = match (kind, on.is_some() || !using.is_empty() || natural) {
                ("INNER", false) => "CROSS",
                ("CROSS", true) => "INNER",
                (_, false) if kind != "CROSS" => return self.odd(),
                (k, _) => k,
            };
            let (a, c) = if flip { (r, l) } else { (l, r) };
            l = From::Join { kind, l: Box::new(a), r: Box::new(c), on, using, natural, flip };
        }
    }

    fn source(&mut self) -> Res<From> {
        if self.is("(") {
            let from = self.i;
            self.i += 1;
            if self.selects(0) || self.is("(") {
                let depth = self.depth;
                let sub = self.query().and_then(|q| self.need(")").map(|_| q));
                match sub {
                    Ok(q) => {
                        let a = self.alias()?.unwrap_or_default();
                        let cols = self.names()?;
                        return Ok(From::Sub(Box::new(q), a, cols));
                    }
                    Err(m) if self.v[from + 1..].first().is_some_and(|t| t.t != T::Op("(".into())) => return Err(m),
                    Err(_) => {
                        self.i = from + 1;
                        self.depth = depth;
                    }
                }
            }
            self.depth += 1;
            if self.depth > 40 {
                return Err("anida demasiadas partes".into());
            }
            let mut f = self.joined()?;
            while self.eat(",") {
                f = From::Join { kind: "CROSS", l: Box::new(f), r: Box::new(self.joined()?), on: None, using: vec![], natural: false, flip: false };
            }
            self.depth -= 1;
            self.need(")")?;
            return Ok(f);
        }
        if self.is("LATERAL") || self.is("ONLY") || self.is("JSON_TABLE") {
            return Err(format!("usa {} en el FROM", self.here().to_uppercase()));
        }
        let (mut schema, mut name) = (String::new(), self.name()?);
        if self.eat(".") {
            schema = std::mem::replace(&mut name, self.name()?);
        }
        if self.is("(") {
            return Err(format!("lee filas de la función {name}()"));
        }
        let a = self.alias()?;
        if self.is("(") {
            return Err(format!("cambia los nombres de las columnas de «{name}» en el FROM"));
        }
        let a = a.unwrap_or_else(|| name.clone());
        Ok(From::Table(schema, name, a))
    }

    /// Fuerza con la que se une cada operador, y si es de los que aquí se tratan aparte.
    fn power(&self) -> Option<u8> {
        let e = self.e;
        Some(match self.at(0)? {
            T::Word(w) => match w.to_ascii_uppercase().as_str() {
                "OR" => 1,
                "XOR" if e == Mysql => 2,
                "AND" => 3,
                "IS" | "ISNULL" | "NOTNULL" => 5,
                "NOT" => if ["IN", "LIKE", "ILIKE", "BETWEEN", "REGEXP", "RLIKE", "GLOB", "SIMILAR", "MATCH", "NULL"].iter().any(|w| self.is_at(1, w)) { 6 } else { return None },
                "IN" | "LIKE" | "ILIKE" | "BETWEEN" | "REGEXP" | "RLIKE" | "GLOB" | "SIMILAR" | "MATCH" => if e == Postgres { 7 } else { 6 },
                "DIV" | "MOD" if e == Mysql => 10,
                "AT" if self.is_at(1, "TIME") || self.is_at(1, "LOCAL") => 12,
                "COLLATE" => 13,
                _ => return None,
            },
            T::Op(o) => match o.as_str() {
                "||" => if !self.pipes { 1 } else if e == Postgres { 8 } else { 11 },
                "&&" if e == Mysql => 3,
                "<" | "<=" | ">" | ">=" if e == Sqlite => 7,
                "=" | "<>" | "<" | "<=" | ">" | ">=" | "<=>" => 6,
                "~" | "~*" | "!~" | "!~*" | "~~" | "~~*" | "!~~" | "!~~*" if e == Postgres => 8,
                "+" | "-" => 9,
                "*" | "/" | "%" => 10,
                "::" => 16,
                "->" | "->>" | "#>" | "#>>" => 11,
                "|" | "&" | "<<" | ">>" | "^" | "[" | "@" | "#" | "?" | "~" => 11,
                _ => return None,
            },
            _ => return None,
        })
    }

    pub fn expr(&mut self, min: u8) -> R {
        self.depth += 1;
        if self.depth > 40 {
            return Err("anida demasiadas partes".into());
        }
        let mut l = self.prefix()?;
        let mut chain = 0;
        while let Some(p) = self.power() {
            if p < min {
                break;
            }
            chain += 1;
            if chain > 60 && !matches!(l, X::Logic(..) | X::Concat(_)) {
                return Err("encadena demasiadas operaciones".into());
            }
            l = self.infix(l, p)?;
        }
        self.depth -= 1;
        Ok(l)
    }

    fn infix(&mut self, l: X, p: u8) -> R {
        let w = if let Some(T::Op(o)) = self.at(0) { o.clone() } else { self.here().to_uppercase() };
        self.i += 1;
        let (neg, w) = if w == "NOT" {
            let w = self.here().to_uppercase();
            self.i += 1;
            (true, w)
        } else {
            (false, w)
        };
        let sign = |x: X| if neg { not(x) } else { x };
        Ok(match w.as_str() {
            "OR" => logic(false, vec![l, self.expr(p + 1)?]),
            "||" if !self.pipes => logic(false, vec![l, self.expr(p + 1)?]),
            "AND" | "&&" if p == 3 => logic(true, vec![l, self.expr(p + 1)?]),
            "XOR" => bin("XOR", l, self.expr(p + 1)?),
            "||" => concat(vec![l, self.expr(p + 1)?]),
            "ISNULL" => X::Is(b(l), What::Null),
            "NOTNULL" | "NULL" => not(X::Is(b(l), What::Null)),
            "IS" => {
                let neg = self.eat("NOT");
                let x = if self.eat("NULL") || self.eat("UNKNOWN") {
                    X::Is(b(l), What::Null)
                } else if self.eat("TRUE") {
                    X::Is(b(l), What::True)
                } else if self.eat("FALSE") {
                    X::Is(b(l), What::False)
                } else if self.eat("DISTINCT") {
                    self.need("FROM")?;
                    not(bin("<=>", l, self.expr(7)?))
                } else if self.e == Sqlite {
                    bin("<=>", l, self.expr(7)?)
                } else {
                    return self.odd();
                };
                // NOT (NOT x) solo aparece con IS NOT DISTINCT FROM
                match x {
                    X::Not(x) if neg => *x,
                    x => if neg { not(x) } else { x },
                }
            }
            "IN" => {
                self.need("(")?;
                let x = if self.selects(0) {
                    X::InQ(b(l), Box::new(self.query()?))
                } else if self.is(")") {
                    return Err("usa IN con una lista vacía".into());
                } else {
                    X::In(b(l), self.list()?)
                };
                self.need(")")?;
                sign(x)
            }
            "BETWEEN" => {
                let lo = self.expr(8)?;
                self.need("AND")?;
                sign(X::Between(b(l), b(lo), b(self.expr(8)?)))
            }
            "LIKE" | "ILIKE" | "GLOB" | "~~" | "~~*" | "!~~" | "!~~*" => {
                let pat = self.expr(p.max(8) + u8::from(p == 8))?;
                let esc = if self.eat("ESCAPE") {
                    match self.expr(9)? {
                        X::Str(s) => Some(s),
                        _ => return Err("usa un ESCAPE que no es un texto fijo".into()),
                    }
                } else {
                    None
                };
                let (pat, esc) = match pat {
                    X::Call(mut c) if c.name == "like_escape" && matches!(c.args.get(1), Some(X::Str(_))) => {
                        let X::Str(e) = take(&mut c, 1) else { unreachable!() };
                        (take(&mut c, 0), Some(e))
                    }
                    p => (p, esc),
                };
                // La barra ya es el escape normal fuera de SQLite
                let esc = esc.filter(|c| self.e == Sqlite || c != "\\");
                let k = match w.trim_start_matches('!') { "~~" => "LIKE", "~~*" => "ILIKE", k => k };
                let x = X::Like(k.into(), b(l), b(pat), esc);
                if w.starts_with('!') { not(x) } else { sign(x) }
            }
            "REGEXP" | "RLIKE" if self.e == Mysql => sign(call("regexp", vec![l, self.expr(8)?])),
            "~" | "~*" | "!~" | "!~*" if self.e == Postgres => {
                let x = call(if w.ends_with('*') { "regexp" } else { "regexp_c" }, vec![l, self.expr(9)?]);
                if w.starts_with('!') { not(x) } else { x }
            }
            "=" | "<>" | "<" | "<=" | ">" | ">=" | "<=>" => {
                if self.any(&["ANY", "SOME", "ALL"]) && self.is_at(1, "(") {
                    let all = self.is("ALL");
                    self.i += 2;
                    if (w == "=") == all || !["=", "<>"].contains(&w.as_str()) {
                        return Err(format!("compara con {w} {}", if all { "ALL" } else { "ANY" }));
                    }
                    let x = if self.selects(0) { X::InQ(b(l), Box::new(self.query()?)) } else { X::In(b(l), self.array()?) };
                    self.need(")")?;
                    return Ok(if all { not(x) } else { x });
                }
                bin(&w, l, self.expr(p + 1)?)
            }
            "+" | "-" => match (l, self.expr(p + 1)?) {
                // Así guarda MySQL DATEDIFF
                (X::Call(mut l), X::Call(mut r)) if w == "-" && self.e == Mysql && l.name == "to_days" && r.name == "to_days" => call("datediff", vec![take(&mut l, 0), take(&mut r, 0)]),
                (l, r) => bin(&w, l, r),
            },
            "*" | "/" | "%" | "DIV" => bin(&w, l, self.expr(p + 1)?),
            "MOD" => bin("%", l, self.expr(p + 1)?),
            "AT" => {
                self.need("TIME")?;
                self.need("ZONE")?;
                X::Zone(b(l), b(self.expr(13)?))
            }
            "::" => {
                let t = self.kind()?;
                self.typed(l, t)
            }
            "->" | "->>" | "#>" | "#>>" => return Err("lee datos JSON, y cada motor los devuelve de otra forma".into()),
            "COLLATE" => return Err("usa COLLATE para elegir cómo se comparan los textos".into()),
            _ => return Err(format!("usa el operador {}{w}", if neg { "NOT " } else { "" })),
        })
    }

    /// `ARRAY[a, b]`, con las conversiones que le pone PostgreSQL.
    fn array(&mut self) -> Res<Vec<X>> {
        let l = if self.eat("(") {
            let l = self.array()?;
            self.need(")")?;
            l
        } else if self.eat("ARRAY") {
            self.need("[")?;
            let l = self.list()?;
            self.need("]")?;
            l
        } else {
            return Err("compara con una lista (array) que no está escrita en la consulta".into());
        };
        if self.eat("::") {
            self.kind()?;
        }
        Ok(l)
    }

    /// PostgreSQL escribe los números negativos como texto convertido.
    fn typed(&self, x: X, t: String) -> X {
        match (&x, t.as_str()) {
            (X::Str(v), "integer" | "bigint" | "smallint") if v.parse::<i32>().is_ok() => X::Num(v.clone()),
            (X::Str(v), "numeric") if v.contains('.') && v.parse::<f64>().is_ok() => X::Num(v.clone()),
            (X::Str(v), "bigint" | "numeric" | "double precision") if v.parse::<f64>().is_ok_and(f64::is_finite) => cast(X::Num(v.clone()), &t),
            (X::Str(_), "text" | "character varying") if self.e == Postgres => x,
            (X::Str(v), "interval") => cast(iv_parse(v).map(|l| X::Str(iv_text(&l))).unwrap_or(x.clone()), &t),
            _ => cast(x, &t),
        }
    }

    /// Tipo de una conversión, con el nombre que entiende `translate::parse`.
    fn kind(&mut self) -> Res<String> {
        let mut w = self.name()?.to_lowercase();
        if self.eat(".") {
            w = self.name()?;
        }
        let more = match w.as_str() {
            "double" if self.eat("PRECISION") => " precision",
            "character" | "char" | "nchar" if self.eat("VARYING") => "varchar",
            "signed" | "unsigned" => {
                self.eat("INTEGER");
                ""
            }
            _ => "",
        };
        w = if more == "varchar" { more.into() } else { w + more };
        let mut args = String::new();
        if self.eat("(") {
            while !self.eat(")") {
                match self.at(0) {
                    Some(T::Num(n)) => args += n,
                    Some(T::Op(o)) if o == "," => args.push(','),
                    _ => return self.odd(),
                }
                self.i += 1;
            }
            args = format!("({args})");
        }
        if self.e == Mysql && (self.eat("CHARSET") || self.is("CHARACTER") && self.is_at(1, "SET") && { self.i += 2; true }) {
            let c = self.name()?;
            if !c.to_ascii_lowercase().starts_with("utf8") {
                return Err(format!("convierte textos al juego de caracteres {c}"));
            }
        }
        let zone = self.any(&["WITH", "WITHOUT"]) && self.is_at(1, "TIME") && self.is_at(2, "ZONE");
        let with = zone && self.is("WITH");
        self.i += if zone { 3 } else { 0 };
        let mut t = match self.e {
            Postgres => {
                let base = match w.as_str() {
                    "int" | "int4" => "integer", "int8" => "bigint", "int2" => "smallint", "bool" => "boolean", "float8" | "float" => "double precision", "float4" => "real",
                    "decimal" => "numeric", "varchar" => "character varying", "char" => "character", "bpchar" => "text",
                    "timestamptz" => "timestamp", w => w,
                };
                let tz = if with || w == "timestamptz" { " with time zone" } else { "" };
                format!("{base}{args}{tz}")
            }
            Mysql => match w.as_str() { "nchar" | "varchar" | "character" => format!("char{args}"), "dec" | "numeric" => format!("decimal{args}"), "real" | "float" => format!("double{args}"), _ => w + &args },
            Sqlite => w + &args,
        };
        while self.eat("[") {
            self.need("]")?;
            t += "[]";
        }
        Ok(t)
    }

    fn over(&mut self) -> Res<Over> {
        if !self.eat("(") {
            return Ok(Over { name: self.name()?, ..Default::default() });
        }
        let mut o = Over::default();
        if !self.any(&["PARTITION", "ORDER", "ROWS", "RANGE", "GROUPS", ")"]) {
            return Err("amplía una ventana con nombre".into());
        }
        if self.eat("PARTITION") {
            self.need("BY")?;
            o.part = self.list()?;
        }
        o.order = self.order()?;
        if self.any(&["ROWS", "RANGE", "GROUPS"]) {
            let mut l = vec![];
            while !self.is(")") {
                match self.at(0) {
                    Some(T::Word(w)) => l.push(w.to_uppercase()),
                    Some(T::Num(n)) if n.parse::<u32>().is_ok() => l.push(n.clone()),
                    _ => return self.odd(),
                }
                self.i += 1;
            }
            o.frame = l.join(" ");
            if !o.frame.contains("BETWEEN") {
                let (k, r) = o.frame.split_once(' ').ok_or("usa una ventana incompleta")?;
                o.frame = format!("{k} BETWEEN {r} AND CURRENT ROW");
            }
            if o.frame.contains("EXCLUDE") || o.frame.starts_with("GROUPS") || !o.frame.starts_with("ROWS") && o.frame.contains(|c: char| c.is_ascii_digit()) {
                return Err(format!("usa una ventana {}", o.frame));
            }
            // Es la que hay si no se dice nada
            if o.frame == "RANGE BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW" {
                o.frame.clear();
            }
        }
        self.need(")")?;
        Ok(o)
    }

    fn prefix(&mut self) -> R {
        let Some(t) = self.at(0).cloned() else { return self.odd() };
        match &t {
            T::Str(v) => {
                self.i += 1;
                return Ok(X::Str(v.clone()));
            }
            T::Num(v) => {
                self.i += 1;
                return Ok(X::Num(v.clone()));
            }
            T::Hex(v) => {
                self.i += 1;
                return Ok(X::Hex(v.clone()));
            }
            T::Var(v) => {
                self.i += 1;
                return Ok(X::Var(v.clone()));
            }
            T::Op(o) => {
                self.i += 1;
                match o.as_str() {
                    "(" => {
                        let x = if self.selects(0) { X::Sub(Box::new(self.query()?)) } else { self.expr(0)? };
                        if self.is(",") {
                            return Err("compara varias columnas a la vez, como (a, b) = (c, d)".into());
                        }
                        self.need(")")?;
                        return Ok(x);
                    }
                    "-" => {
                        return Ok(match self.expr(12)? {
                            X::Num(v) if !v.starts_with('-') => X::Num(format!("-{v}")),
                            x => X::Neg(b(x)),
                        })
                    }
                    "+" => return self.expr(12),
                    "!" if self.e == Mysql => return Ok(not(self.expr(12)?)),
                    _ => {
                        self.i -= 1;
                        return self.odd();
                    }
                }
            }
            _ => {}
        }
        let word = if let T::Word(w) = &t { w.to_ascii_uppercase() } else { String::new() };
        let paren = self.is_at(1, "(");
        match word.as_str() {
            "NULL" => { self.i += 1; return Ok(X::Null) }
            "TRUE" | "FALSE" => { self.i += 1; return Ok(X::Bool(word == "TRUE")) }
            "NOT" => { self.i += 1; return Ok(not(self.expr(5)?)) }
            "CASE" => return self.case(),
            "EXISTS" if paren => {
                self.i += 2;
                let q = self.query()?;
                self.need(")")?;
                return Ok(X::Exists(Box::new(q)));
            }
            "CAST" if paren => {
                self.i += 2;
                let x = self.expr(0)?;
                self.need("AS")?;
                let t = self.kind()?;
                self.need(")")?;
                return Ok(self.typed(x, t));
            }
            "CONVERT" if paren && self.e == Mysql => {
                self.i += 2;
                let x = self.expr(0)?;
                if self.eat("USING") {
                    let c = self.name()?;
                    if !c.to_ascii_lowercase().starts_with("utf8") {
                        return Err(format!("convierte textos al juego de caracteres {c}"));
                    }
                    self.need(")")?;
                    return Ok(x);
                }
                self.need(",")?;
                let t = self.kind()?;
                self.need(")")?;
                return Ok(self.typed(x, t));
            }
            "INTERVAL" if self.e == Mysql => {
                self.i += 1;
                let x = self.expr(0)?;
                let unit = self.name()?.to_lowercase();
                return Ok(X::Interval(b(x), unit));
            }
            "DATE" | "TIMESTAMP" | "TIME" | "INTERVAL" if self.e != Sqlite && matches!(self.at(1), Some(T::Str(_))) => {
                let Some(T::Str(v)) = self.at(1).cloned() else { return self.odd() };
                self.i += 2;
                let k = if self.e == Mysql && word == "TIMESTAMP" { "datetime".into() } else { word.to_lowercase() };
                return Ok(self.typed(X::Str(v), k));
            }
            "ARRAY" | "ROW" if self.e == Postgres => return Err(format!("usa {word}, que solo existe en PostgreSQL")),
            "BINARY" if !paren => return Err("usa BINARY para comparar distinguiendo mayúsculas".into()),
            "MATCH" if self.e == Mysql => return Err("busca con MATCH … AGAINST".into()),
            "CURRENT_TIMESTAMP" | "CURRENT_DATE" | "CURRENT_TIME" | "LOCALTIME" | "LOCALTIMESTAMP" if !paren => {
                self.i += 1;
                return self.known(&word.to_lowercase(), Call::default());
            }
            _ => {}
        }
        if matches!(t, T::Word(_)) && !paren && STOP.contains(&format!(" {word} ")) {
            return self.odd();
        }
        let mut path = vec![self.name()?];
        while self.eat(".") {
            path.push(self.name()?);
        }
        if !self.is("(") {
            return Ok(X::Path(path));
        }
        let own = path.len() > 1 && path[0] != "pg_catalog";
        self.i += 1;
        let mut name = path.pop().unwrap();
        if self.e != Postgres {
            name = name.to_lowercase();
        }
        if own {
            let args = if self.is(")") { vec![] } else { self.list()? };
            self.need(")")?;
            return Ok(call(&format!("{}.{name}", path.join(".")), args));
        }
        let mut c = Call::default();
        if self.eat("*") {
            c.star = true;
        } else if name == "extract" {
            let f = if let Some(T::Str(s)) = self.at(0).cloned() { self.i += 1; s } else { self.name()? };
            self.need("FROM")?;
            c.args = vec![X::Str(f.to_lowercase()), self.expr(0)?];
        } else if name == "position" {
            let x = self.expr(8)?;
            self.need("IN")?;
            c.args = vec![x, self.expr(0)?];
        } else if name == "trim" {
            let side = ["BOTH", "LEADING", "TRAILING"].into_iter().find(|w| self.eat(w));
            let mut chars = None;
            let mut x = if side.is_some() && self.is("FROM") { X::Null } else { self.expr(0)? };
            if self.eat("FROM") {
                chars = Some(x).filter(|x| *x != X::Null);
                x = self.expr(0)?;
            }
            c.args = std::iter::once(x).chain(chars).collect();
            if self.eat(",") {
                c.args.push(self.expr(0)?);
            }
            self.need(")")?;
            let f = match side { Some("LEADING") => "ltrim", Some("TRAILING") => "rtrim", _ => "trim" };
            return self.known(f, c);
        } else if !self.is(")") {
            c.distinct = self.eat("DISTINCT");
            self.eat("ALL");
            c.args = self.list()?;
            if self.eat("FROM") {
                c.args.push(self.expr(0)?);
                if self.eat("FOR") {
                    c.args.push(self.expr(0)?);
                }
            }
            c.order = self.order()?;
            if self.eat("SEPARATOR") {
                let x = self.expr(0)?;
                c.args = vec![if c.args.len() == 1 { c.args.remove(0) } else { concat(c.args) }, x];
            } else if name == "group_concat" && self.e == Mysql {
                c.args = vec![if c.args.len() == 1 { c.args.remove(0) } else { concat(c.args) }, s(",")];
            }
        }
        self.need(")")?;
        if self.is("WITHIN") || self.is("IGNORE") || self.is("RESPECT") {
            return Err(format!("usa {name}() con {}", self.here().to_uppercase()));
        }
        if self.is("FILTER") && self.is_at(1, "(") {
            self.i += 2;
            self.need("WHERE")?;
            c.filter = Some(self.expr(0)?);
            self.need(")")?;
        }
        if self.eat("OVER") {
            c.over = Some(self.over()?);
        }
        self.known(&name, c)
    }

    fn case(&mut self) -> R {
        self.i += 1;
        let of = if self.is("WHEN") { None } else { Some(b(self.expr(0)?)) };
        let mut l = vec![];
        while self.eat("WHEN") {
            let c = self.expr(0)?;
            self.need("THEN")?;
            l.push((c, self.expr(0)?));
        }
        let other = if self.eat("ELSE") { Some(b(self.expr(0)?)).filter(|x| **x != X::Null) } else { None };
        self.need("END")?;
        if l.is_empty() {
            return self.odd();
        }
        Ok(X::Case(of, l, other))
    }

    /// Da el mismo nombre a las funciones que son la misma, dentro de un motor y entre ellos.
    fn known(&self, name: &str, mut c: Call) -> R {
        let e = self.e;
        let k = c.args.len();
        let my = e == Mysql;
        // Funciones que este motor no trae: si aparecen, son del usuario y no se sabe qué hacen
        let alien: &[&str] = match e {
            Postgres => &["instr", "truncate", "substring_index", "regexp", "regexp_c", "curdate", "utc_timestamp", "utc_date", "group_concat"],
            Mysql => &["iif", "split_part", "string_agg", "strpos", "trunc", "regexp_c", "bool_and", "bool_or", "btrim"],
            Sqlite => &[],
        };
        if alien.contains(&name) {
            c.name = format!("{name}*");
            return Ok(X::Call(Box::new(c)));
        }
        let name = match name {
            "count" if !c.distinct && k == 1 && matches!(c.args[0], X::Num(_) | X::Bool(_)) => {
                c.args.clear();
                c.star = true;
                "count"
            }
            "if" | "iif" if k == 3 && e != Postgres => {
                let (x, y, z) = (take(&mut c, 0), take(&mut c, 1), take(&mut c, 2));
                return Ok(X::Case(None, vec![(x, y)], Some(b(z)).filter(|x| **x != X::Null)));
            }
            "isnull" if k == 1 && my => return Ok(X::Is(b(take(&mut c, 0)), What::Null)),
            "mod" if k == 2 && e != Sqlite => { let (x, y) = (take(&mut c, 0), take(&mut c, 1)); return Ok(bin("%", x, y)) }
            "concat" if my && k > 0 => return Ok(concat(c.args)),
            "date_add" | "adddate" | "date_sub" | "subdate" if my && k == 2 => {
                let (x, y) = (take(&mut c, 0), take(&mut c, 1));
                let y = if let X::Interval(..) = y { y } else { X::Interval(b(y), "day".into()) };
                return Ok(bin(if name.contains("add") { "+" } else { "-" }, x, y));
            }
            "regexp_like" if my && k == 2 => "regexp",
            "regexp_like" if my && k == 3 && matches!(&c.args[2], X::Str(f) if f == "c" || f == "i") => {
                let f = c.args.pop();
                if f == Some(s("c")) { "regexp_c" } else { "regexp" }
            }
            "locate" if my && k == 2 => { c.args.swap(0, 1); "instr" }
            "position" => { c.args.swap(0, 1); "instr" }
            "strpos" if e == Postgres => "instr",
            "ifnull" | "nvl" if k == 2 && e != Postgres => "coalesce",
            "substring" | "mid" => "substr",
            "length" if !my => "char_length",
            "length" => "octet_length",
            "character_length" => "char_length",
            "ucase" if my => "upper",
            "lcase" if my => "lower",
            "ceiling" => "ceil",
            "pow" => "power",
            "btrim" if e == Postgres => "trim",
            "every" if e == Postgres => "bool_and",
            "group_concat" | "string_agg" => {
                if k == 1 {
                    c.args.push(s(","));
                }
                "string_agg"
            }
            "min" if e == Sqlite && k > 1 => "least",
            "max" if e == Sqlite && k > 1 => "greatest",
            "current_timestamp" if e == Sqlite => { c.args.push(s("now")); "datetime" }
            "current_date" if e == Sqlite => { c.args.push(s("now")); "date" }
            "current_timestamp" | "transaction_timestamp" => "now",
            "localtime" | "localtimestamp" if my => "now",
            "current_date" => "curdate",
            "dayofmonth" => "day",
            "week" if my && k == 2 && c.args[1] == n(3) => { c.args.pop(); "weekofyear" }
            "extract" if my => {
                let x = c.args.pop().unwrap_or(X::Null);
                let Some(X::Str(f)) = c.args.pop() else { return self.odd() };
                if !["year", "quarter", "month", "day", "hour", "minute", "second"].contains(&f.as_str()) {
                    return Err(format!("usa EXTRACT({} …)", f.to_uppercase()));
                }
                c.args.push(x);
                c.name = f;
                return Ok(X::Call(Box::new(c)));
            }
            n => n,
        };
        c.name = name.into();
        Ok(X::Call(Box::new(c)))
    }
}

fn take(c: &mut Call, i: usize) -> X {
    std::mem::replace(&mut c.args[i], X::Null)
}

fn plain(body: Body) -> Query {
    Query { with: vec![], recursive: false, body, order: vec![], limit: None, offset: None }
}

fn whole<A>(e: Engine, mode: &str, sql: &str, f: impl FnOnce(&mut P) -> Res<A>) -> Res<A> {
    let mut p = P::new(e, mode, sql)?;
    let x = f(&mut p)?;
    p.eat(";");
    if p.i == p.v.len() { Ok(x) } else { p.odd() }
}

pub fn parse_query(e: Engine, mode: &str, sql: &str) -> Res<Query> {
    whole(e, mode, sql, |p| p.query())
}

pub fn parse_expr(e: Engine, mode: &str, sql: &str) -> R {
    whole(e, mode, sql, |p| p.expr(0))
}

// ---------------------------------------------------------------- escritura

/// Fuerza de cada expresión al escribirla: lo que valga menos que lo que pide su sitio va entre paréntesis.
fn level(e: Engine, x: &X) -> u8 {
    match x {
        X::Logic(and, _) => if *and { 2 } else { 1 },
        X::Not(y) => match &**y {
            X::Is(..) | X::Like(..) | X::In(..) | X::InQ(..) | X::Between(..) => 4,
            X::Bin(o, ..) if o == "<=>" && e != Mysql => 4,
            _ => 3,
        },
        X::Is(..) | X::Like(..) | X::In(..) | X::InQ(..) | X::Between(..) => 4,
        X::Call(c) if c.name.starts_with("regexp") => if e == Mysql && c.name != "regexp" { 10 } else { 4 },
        X::Bin(o, ..) => match o.as_str() { "XOR" => 1, "+" | "-" => 6, "*" | "/" | "%" | "DIV" => 7, _ => 4 },
        X::Concat(_) => if e == Mysql { 10 } else { 5 },
        X::Num(v) if v.starts_with('-') => 6,
        X::Neg(_) => 8,
        X::Zone(..) => 5,
        X::Cast(..) => if e == Postgres { 9 } else { 10 },
        X::Raw(_) => 9,
        _ => 10,
    }
}

fn commas<A>(l: &[A], f: impl Fn(&A) -> String) -> String {
    l.iter().map(f).collect::<Vec<_>>().join(", ")
}

fn show_order(e: Engine, l: &[Ord]) -> String {
    if l.is_empty() {
        return String::new();
    }
    let nulls = |f: Option<bool>| match f { Some(true) => " NULLS FIRST", Some(false) => " NULLS LAST", None => "" };
    format!("ORDER BY {}", commas(l, |o| format!("{}{}{}", show(e, &o.x), if o.desc { " DESC" } else { "" }, nulls(o.first))))
}

/// Escribe una expresión para un motor.
pub fn show(e: Engine, x: &X) -> String {
    let at = |x: &X, min: u8| if level(e, x) < min { format!("({})", show(e, x)) } else { show(e, x) };
    let all = |l: &[X]| commas(l, |x| show(e, x));
    let sub = |q: &Query| format!("({})", show_query(e, q));
    match x {
        X::Null => "NULL".into(),
        X::Bool(v) => if *v { "TRUE" } else { "FALSE" }.into(),
        X::Num(v) | X::Raw(v) | X::Var(v) => v.clone(),
        X::Str(v) => lit(e, v),
        X::Hex(v) => if e == Postgres { format!("'\\x{v}'::bytea") } else { format!("X'{v}'") },
        X::Path(p) => commas(p, |p| ident(e, p)).replace(", ", "."),
        X::Col(t, c) => format!("{}.{}", ident(e, t), ident(e, c)),
        X::Neg(x) => format!("-{}", at(x, 9)),
        X::Not(y) => match &**y {
            X::Is(x, w) => format!("{} IS NOT {}", at(x, 5), format!("{w:?}").to_uppercase()),
            X::Like(k, a, p, esc) => format!("{} NOT {}", at(a, 5), show_like(e, k, p, esc)),
            X::Between(a, l, h) => format!("{} NOT BETWEEN {} AND {}", at(a, 5), at(l, 5), at(h, 5)),
            X::In(a, l) => format!("{} NOT IN ({})", at(a, 5), all(l)),
            X::InQ(a, q) => format!("{} NOT IN {}", at(a, 5), sub(q)),
            X::Bin(o, a, c) if o == "<=>" && e != Mysql => format!("{} {} {}", at(a, 5), if e == Postgres { "IS DISTINCT FROM" } else { "IS NOT" }, at(c, 5)),
            y => format!("NOT {}", at(y, 9)),
        },
        X::Logic(and, l) => l.iter().map(|x| at(x, if *and { 3 } else { 4 })).collect::<Vec<_>>().join(if *and { " AND " } else { " OR " }),
        X::Bin(o, a, c) => {
            let me = level(e, x);
            let (l, r) = match me { 4 => (5, 5), 1 => (9, 9), me => (me, me + 1) };
            let o = match (o.as_str(), e) { ("<=>", Postgres) => "IS NOT DISTINCT FROM", ("<=>", Sqlite) => "IS", (o, _) => o };
            format!("{} {o} {}", at(a, l), at(c, r))
        }
        X::Is(x, w) => format!("{} IS {}", at(x, 5), format!("{w:?}").to_uppercase()),
        X::Like(k, a, p, esc) => format!("{} {}", at(a, 5), show_like(e, k, p, esc)),
        X::Between(a, l, h) => format!("{} BETWEEN {} AND {}", at(a, 5), at(l, 5), at(h, 5)),
        X::In(a, l) => format!("{} IN ({})", at(a, 5), all(l)),
        X::InQ(a, q) => format!("{} IN {}", at(a, 5), sub(q)),
        X::Exists(q) => format!("EXISTS {}", sub(q)),
        X::Sub(q) => sub(q),
        X::Case(of, l, other) => {
            let mut o = "CASE".to_string();
            if let Some(x) = of {
                o += &format!(" {}", show(e, x));
            }
            for (c, v) in l {
                o += &format!(" WHEN {} THEN {}", show(e, c), show(e, v));
            }
            if let Some(x) = other {
                o += &format!(" ELSE {}", show(e, x));
            }
            o + " END"
        }
        X::Cast(x, t) => match (&**x, t.as_str()) {
            (X::Str(v), "date" | "time" | "datetime") if e == Mysql => format!("{}{}", if t == "datetime" { "TIMESTAMP".into() } else { t.to_uppercase() }, lit(e, v)),
            _ if e == Postgres => format!("{}::{t}", at(x, 9)),
            _ => format!("CAST({} AS {})", show(e, x), t.to_uppercase()),
        },
        X::Concat(l) if e == Mysql => format!("CONCAT({})", all(l)),
        X::Concat(l) => l.iter().map(|x| at(x, 9)).collect::<Vec<_>>().join(" || "),
        X::Interval(x, u) => format!("INTERVAL {} {}", at(x, 9), u.to_uppercase()),
        X::Zone(x, z) => format!("{} AT TIME ZONE {}", at(x, 9), at(z, 9)),
        X::Call(c) => show_call(e, c),
    }
}

fn show_like(e: Engine, k: &str, p: &X, esc: &Option<String>) -> String {
    let p = if level(e, p) < 9 { format!("({})", show(e, p)) } else { show(e, p) };
    format!("{k} {p}{}", esc.as_ref().map(|c| format!(" ESCAPE {}", lit(e, c))).unwrap_or_default())
}

fn show_call(e: Engine, c: &Call) -> String {
    let a: Vec<String> = c.args.iter().map(|x| show(e, x)).collect();
    let order = show_order(e, &c.order);
    let order = if order.is_empty() { order } else { format!(" {order}") };
    let tight = |i: usize| if level(e, &c.args[i]) < 5 { format!("({})", a[i]) } else { a[i].clone() };
    let mut o = match (c.name.as_str(), e) {
        ("regexp", Mysql) => format!("{} REGEXP {}", tight(0), tight(1)),
        ("regexp_c", Mysql) => format!("REGEXP_LIKE({}, {}, 'c')", a[0], a[1]),
        ("regexp" | "regexp_c", _) => format!("{} {} {}", tight(0), if c.name == "regexp" { "~*" } else { "~" }, tight(1)),
        ("extract", Postgres) => format!("EXTRACT({} FROM {})", if let X::Str(f) = &c.args[0] { f } else { &a[0] }, a[1]),
        ("trim" | "ltrim" | "rtrim", Mysql) if a.len() == 2 => format!("TRIM({} {} FROM {})", match c.name.as_str() { "trim" => "BOTH", "ltrim" => "LEADING", _ => "TRAILING" }, a[1], a[0]),
        ("string_agg", Mysql) => format!("GROUP_CONCAT({}{}{order} SEPARATOR {})", if c.distinct { "DISTINCT " } else { "" }, a[0], a[1]),
        // Con DISTINCT, SQLite solo admite el separador de siempre
        ("string_agg", Sqlite) if c.distinct => format!("group_concat(DISTINCT {}{order})", a[0]),
        ("localtimestamp", Postgres) if a.is_empty() => "LOCALTIMESTAMP".into(),
        ("curdate", Postgres) => "CURRENT_DATE".into(),
        (name, _) => {
            let name = match (name, e) {
                ("char_length", Sqlite) => "length",
                ("octet_length", Mysql) => "length",
                ("instr", Postgres) => "strpos",
                ("greatest", Sqlite) => "max",
                ("least", Sqlite) => "min",
                ("string_agg", Sqlite) => "group_concat",
                ("trim", Postgres) => "btrim",
                (n, _) => n,
            };
            let plain = name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
            format!("{}({}{}{order})", if let Some(n) = name.strip_prefix('=') { n.into() } else if plain { name.into() } else { ident(e, name) }, if c.distinct { "DISTINCT " } else { "" }, if c.star { "*".into() } else { a.join(", ") })
        }
    };
    if let Some(f) = &c.filter {
        o += &format!(" FILTER (WHERE {})", show(e, f));
    }
    if let Some(w) = &c.over {
        let part = if w.part.is_empty() { String::new() } else { format!("PARTITION BY {}", commas(&w.part, |x| show(e, x))) };
        o += &format!(" OVER ({})", [part, show_order(e, &w.order), w.frame.clone()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" "));
    }
    o
}

fn show_from(e: Engine, f: &From) -> String {
    match f {
        From::Table(d, t, a) => format!("{}{}", sql_name(e, d, t), if a == t { String::new() } else { format!(" AS {}", ident(e, a)) }),
        From::Sub(q, a, _) => format!("({}){}", show_query(e, q), if a.is_empty() { String::new() } else { format!(" AS {}", ident(e, a)) }),
        From::Join { kind, l, r, on, .. } => {
            let r = if matches!(**r, From::Join { .. }) { format!("({})", show_from(e, r)) } else { show_from(e, r) };
            format!("{}\n  {kind} JOIN {r}{}", show_from(e, l), on.as_ref().map(|x| format!(" ON {}", show(e, x))).unwrap_or_default())
        }
    }
}

/// Escribe una consulta para un motor.
pub fn show_query(e: Engine, q: &Query) -> String {
    let mut o = String::new();
    if !q.with.is_empty() {
        o += &format!("WITH {}{}\n", if q.recursive { "RECURSIVE " } else { "" }, commas(&q.with, |c| format!("{} AS ({})", ident(e, &c.name), show_query(e, &c.q))));
    }
    match &q.body {
        Body::Select(x) => {
            let item = |i: &Item| {
                let same = matches!((&i.x, &i.alias), (X::Col(_, c), Some(a)) if c == a);
                format!("{}{}", show(e, &i.x), i.alias.as_ref().filter(|_| !same).map(|a| format!(" AS {}", ident(e, a))).unwrap_or_default())
            };
            o += &format!("SELECT {}{}", if x.distinct { "DISTINCT " } else { "" }, commas(&x.items, item));
            if let Some(f) = &x.from {
                o += &format!("\nFROM {}", show_from(e, f));
            }
            if let Some(c) = &x.cond {
                o += &format!("\nWHERE {}", show(e, c));
            }
            if !x.group.is_empty() {
                o += &format!("\nGROUP BY {}", commas(&x.group, |x| show(e, x)));
            }
            if let Some(c) = &x.having {
                o += &format!("\nHAVING {}", show(e, c));
            }
        }
        Body::Set(op, l, r) => {
            let arm = |q: &Query, right: bool| {
                let nested = !q.with.is_empty() || !q.order.is_empty() || q.limit.is_some() || q.offset.is_some() || matches!(&q.body, Body::Set(k, ..) if right || op.starts_with("INTERSECT") && !k.starts_with("INTERSECT"));
                // SQLite no admite paréntesis, y allí todas las uniones van de izquierda a derecha
                if nested && !(e == Sqlite && !right) { format!("({})", show_query(e, q)) } else { show_query(e, q) }
            };
            o += &format!("{}\n{op}\n{}", arm(l, false), arm(r, true));
        }
    }
    if !q.order.is_empty() {
        o += &format!("\n{}", show_order(e, &q.order));
    }
    if q.limit.is_some() || q.offset.is_some() {
        let all = match e { Mysql => Some("18446744073709551615"), Sqlite => Some("-1"), Postgres => None };
        if let Some(l) = q.limit.as_ref().map(|x| show(e, x)).or(all.map(Into::into)) {
            o += &format!("\nLIMIT {l}");
        }
        if let Some(x) = &q.offset {
            o += &format!(" OFFSET {}", show(e, x));
        }
    }
    o
}

// ---------------------------------------------------------------- contexto

/// Columna vista desde los dos lados.
#[derive(Clone, Debug, Default)]
pub struct Col {
    pub name: String,
    pub to: String,
    /// Tipo en el origen y en el destino. `None`: un NULL sin tipo.
    pub s: Option<Kind>,
    pub t: Option<Kind>,
    pub null: bool,
    /// No distingue mayúsculas, en cada lado.
    ci: bool,
    tci: bool,
    /// Decimales de segundo con que se escribe la hora en SQLite; `None` si se quitan los ceros.
    frac: Option<u32>,
    pk: bool,
    /// Se numera sola en los dos lados.
    auto: bool,
    /// La calcula el motor en uno solo de los lados o con una fórmula.
    gen: bool,
}

/// Tabla o vista y su pareja: (esquema, nombre) en cada lado.
#[derive(Clone, Debug)]
pub struct Obj {
    pub from: (String, String),
    pub to: (String, String),
    pub cols: Vec<Col>,
    /// El destino tiene todas sus columnas.
    pub whole: bool,
}

struct Var {
    name: String,
    to: String,
    s: Kind,
    t: Kind,
}

/// Lo que hace falta saber de las dos bases para traducir de la primera a la segunda.
pub struct Ctx {
    pub from: Engine,
    pub to: Engine,
    /// Nombre de cada base: MySQL a veces lo escribe delante de sus tablas.
    pub dbs: (String, String),
    /// `sql_mode` con el que se escribió el texto de MySQL.
    pub mode: String,
    pub enums: (Enums, Enums),
    /// (esquema, nombre) de lo que ya hay en el destino, para que una vista conserve su sitio.
    pub there: Vec<(String, String)>,
    pub objs: Vec<Obj>,
    vars: Vec<Var>,
    rows: Vec<(String, String, Vec<Col>)>,
    /// Claves únicas (también la primaria) de cada tabla del origen, por su nombre. Solo hacen falta para ON DUPLICATE KEY y ON CONFLICT.
    pub keys: std::collections::HashMap<String, Vec<Vec<String>>>,
    /// Procedimientos y funciones que ya tienen pareja en el destino.
    pub progs: Vec<prog::Prog>,
    /// Nombres de trigger que el origen repite en varias tablas (solo PostgreSQL): en el destino llevan delante el de su tabla.
    pub repeated: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Done {
    pub sql: String,
    /// Diferencias que no se pueden evitar, para enseñarlas.
    pub notes: Vec<String>,
    /// Columnas del resultado de una consulta o una vista; en una expresión, solo su tipo.
    pub cols: Vec<Col>,
    /// Vista, trigger o rutina en el destino: (esquema, nombre).
    pub to: (String, String),
    /// Trigger o rutina: sentencias que lo crean, en orden, y las que lo quitan.
    pub stmts: Vec<String>,
    pub drop: Vec<String>,
    /// Ajustes de sesión con los que hay que crearlo en MySQL: los guarda y cambian lo que hace. Como `Routine::before`.
    pub before: Vec<String>,
    /// Nombres de los triggers que crea: uno de PostgreSQL con varios sucesos son varios en los demás.
    pub names: Vec<String>,
    /// Rutinas del origen que usa.
    pub uses: Vec<(String, String)>,
    /// Trigger o rutina: tablas del destino que cambia y con qué (INSERT, UPDATE o DELETE).
    pub writes: Vec<(String, String)>,
}

/// Para qué se quiere una expresión.
pub enum Want<'a> {
    Any,
    /// WHERE, WHEN, IF.
    Cond,
    /// Valor que se guarda en un campo o una variable: su tipo en el origen y en el destino.
    Into(&'a Kind, &'a Kind),
}

/// La columna se numera sola si no se le da valor.
fn numbered(e: Engine, c: &Column, all: &[Column]) -> bool {
    c.auto || match e {
        Postgres => c.default.as_ref().is_some_and(|d| d.starts_with("nextval(")),
        Sqlite => c.pk && c.ty.eq_ignore_ascii_case("integer") && all.iter().filter(|x| x.pk).count() == 1,
        Mysql => false,
    }
}

fn eq(e: Engine, a: &str, b: &str) -> bool {
    if e == Postgres { a == b } else { a.eq_ignore_ascii_case(b) }
}

impl Ctx {
    pub fn new(from: Engine, to: Engine) -> Ctx {
        Ctx { from, to, dbs: Default::default(), mode: String::new(), enums: Default::default(), there: vec![], objs: vec![], vars: vec![], rows: vec![], keys: Default::default(), progs: vec![], repeated: vec![] }
    }

    /// Junta las columnas de los dos lados por su nombre. Las que el destino no tiene se dejan fuera.
    fn join(&self, sc: &[Column], dc: &[Column]) -> Vec<Col> {
        let bin = |c: &Column| c.collation.ends_with("_bin") || c.collation.contains("_cs") || c.collation.eq_ignore_ascii_case("binary");
        sc.iter()
            .filter_map(|c| {
                let d = dc.iter().find(|d| d.name == c.name).or_else(|| dc.iter().find(|d| d.name.eq_ignore_ascii_case(&c.name)))?;
                let digits = c.ty.split_once('(').and_then(|x| x.1.split(')').next()?.parse().ok());
                Some(Col {
                    name: c.name.clone(),
                    to: d.name.clone(),
                    s: Some(translate::parse(self.from, &c.ty, &self.enums.0)),
                    t: Some(translate::parse(self.to, &d.ty, &self.enums.1)),
                    null: c.nullable && !(c.pk && self.from != Sqlite),
                    ci: self.from == Mysql && !bin(c),
                    tci: self.to == Mysql && !bin(d),
                    frac: if self.from == Mysql { digits.or(Some(0)) } else { None },
                    pk: d.pk,
                    auto: numbered(self.from, c, sc) && numbered(self.to, d, dc),
                    gen: c.generated || d.generated || numbered(self.from, c, sc) != numbered(self.to, d, dc),
                })
            })
            .collect()
    }

    /// Enseña una tabla (o vista) y su pareja del destino, exista ya o se vaya a crear.
    pub fn table(&mut self, from: (&str, &str), sc: &[Column], to: (&str, &str), dc: &[Column]) {
        let cols = self.join(sc, dc);
        let whole = cols.len() == sc.len();
        self.put(Obj { from: (from.0.into(), from.1.into()), to: (to.0.into(), to.1.into()), cols, whole });
    }
    fn put(&mut self, o: Obj) {
        self.objs.retain(|x| x.from != o.from);
        self.objs.push(o);
    }

    /// Fila con nombre, como NEW y OLD. `out` se escribe tal cual delante del punto.
    pub fn row(&mut self, name: &str, out: &str, table: (&str, &str)) -> Res<()> {
        let cols = self.objs.iter().find(|o| o.from.0 == table.0 && o.from.1 == table.1).ok_or_else(|| format!("no se conoce la tabla «{}»", table.1))?.cols.clone();
        self.rows.push((name.into(), out.into(), cols));
        Ok(())
    }

    /// Variable o parámetro. `out` es como se escribe en el destino.
    pub fn var(&mut self, name: &str, out: &str, s: Kind, t: Kind) {
        self.vars.push(Var { name: name.into(), to: out.into(), s, t });
    }
    pub fn forget(&mut self) {
        self.vars.clear();
        self.rows.clear();
    }

    fn tr(&self) -> Tr<'_> {
        let mut top = Scope::default();
        for (name, out, cols) in &self.rows {
            top.srcs.push(Src { name: name.clone(), out: out.clone(), cols: cols.clone(), raw: true, table: false });
        }
        Tr { c: self, from: self.from, to: self.to, same: self.from == self.to, notes: vec![], uses: vec![], store: None, scopes: vec![top], ctes: vec![], n: 0 }
    }

    pub fn select(&self, sql: &str) -> Res<Done> {
        let q = parse_query(self.from, &self.mode, sql)?;
        let mut t = self.tr();
        let (q, cols) = t.query(&q, None, false, None)?;
        Ok(Done { sql: show_query(self.to, &q), notes: t.notes, cols, ..Default::default() })
    }

    pub fn expr(&self, sql: &str, want: Want<'_>) -> Res<Done> {
        let x = parse_expr(self.from, &self.mode, sql)?;
        let mut t = self.tr();
        let v = t.x(&x)?;
        let col = Col { s: v.s.clone(), t: v.t.clone(), null: !v.nn, ..Default::default() };
        let x = match want {
            Want::Any => t.out(v).x,
            Want::Cond => t.cond(v)?,
            Want::Into(s, d) => t.store(v, s, d)?,
        };
        Ok(Done { sql: show(self.to, &x), notes: t.notes, cols: vec![col], ..Default::default() })
    }

    /// Traduce una vista y la deja registrada para las que la usen.
    pub fn view(&mut self, schema: &str, name: &str, create: &str) -> Res<Done> {
        let (names, q, check) = parse_view(self.from, create)?;
        let mut t = self.tr();
        let (q, cols) = t.query(&q, if names.is_empty() { None } else { Some(&names) }, false, None)?;
        let (mut notes, uses) = (t.notes, t.uses);
        if check {
            notes.push("WITH CHECK OPTION no se traslada: la vista del destino no comprueba lo que se escribe a través de ella.".into());
        }
        for (i, c) in cols.iter().enumerate() {
            if cols[..i].iter().any(|d| d.to.eq_ignore_ascii_case(&c.to)) {
                return Err(format!("tiene dos columnas llamadas «{}»", c.to));
            }
            if self.to == Postgres && c.to.len() > 63 || self.to == Mysql && c.to.chars().count() > 64 {
                return Err(format!("el nombre de la columna «{}…» es demasiado largo para el destino", crate::output::clip(&c.to, 40)));
            }
        }
        let to = twin(self.to, &self.there, name).unwrap_or_else(|| (if self.to == Postgres { "public".into() } else { String::new() }, name.into()));
        let sql = format!("CREATE VIEW {} AS\n{}", sql_name(self.to, &to.0, &to.1), show_query(self.to, &q));
        self.put(Obj { from: (schema.into(), name.into()), to: to.clone(), cols: cols.clone(), whole: true });
        Ok(Done { sql, notes, cols, to, uses, ..Default::default() })
    }

    /// Traduce varias vistas (esquema, nombre, CREATE VIEW). Devuelve la posición de cada una y su resultado, en orden de creación.
    pub fn views(&mut self, l: &[(String, String, String)]) -> Vec<(usize, Res<Done>)> {
        let mut out = vec![];
        let mut left: Vec<usize> = (0..l.len()).collect();
        loop {
            let before = left.len();
            let mut failed = vec![];
            for i in left {
                match self.view(&l[i].0, &l[i].1, &l[i].2) {
                    Ok(d) => out.push((i, Ok(d))),
                    Err(m) => failed.push((i, m)),
                }
            }
            // Una puede fallar solo porque usa otra que aún no estaba
            if failed.len() == before || failed.is_empty() {
                out.extend(failed.into_iter().map(|(i, m)| (i, Err(m))));
                return out;
            }
            left = failed.into_iter().map(|x| x.0).collect();
        }
    }

    /// El mismo contexto visto solo desde el destino.
    fn mirror(&self) -> Ctx {
        let flip = |c: &Col| Col { name: c.to.clone(), s: c.t.clone(), ..c.clone() };
        Ctx {
            from: self.to,
            to: self.to,
            dbs: (self.dbs.1.clone(), self.dbs.1.clone()),
            mode: String::new(),
            enums: (self.enums.1.clone(), self.enums.1.clone()),
            there: vec![],
            objs: self.objs.iter().map(|o| Obj { from: o.to.clone(), to: o.to.clone(), cols: o.cols.iter().map(flip).collect(), whole: o.whole }).collect(),
            keys: Default::default(),
            progs: vec![],
            repeated: vec![],
            vars: self.vars.iter().map(|v| Var { name: v.to.clone(), to: v.to.clone(), s: v.t.clone(), t: v.t.clone() }).collect(),
            rows: self.rows.iter().map(|r| (r.1.clone(), r.1.clone(), r.2.iter().map(flip).collect())).collect(),
        }
    }

    /// Forma normal de una vista, consulta o expresión del motor de destino. Si no se entiende, sus piezas tal cual.
    pub fn canon(&self, sql: &str) -> String {
        let c = self.mirror();
        let e = c.from;
        let one = || -> Res<String> {
            let mut t = c.tr();
            if split::keyword(sql) == "CREATE" {
                let (names, q, check) = parse_view(e, sql)?;
                let q = t.query(&q, if names.is_empty() { None } else { Some(&names) }, false, None)?.0;
                return Ok(show_query(e, &q) + if check { " CHECK" } else { "" });
            }
            if let Ok(q) = parse_query(e, "", sql) {
                return Ok(show_query(e, &t.query(&q, None, false, None)?.0));
            }
            let v = t.x(&parse_expr(e, "", sql)?)?;
            Ok(show(e, &v.x))
        };
        one().unwrap_or_else(|_| match lex(e, &open(e, sql)) {
            Ok(v) => v.iter().map(|t| match &t.t { T::Word(w) => w.to_lowercase(), t => format!("{t:?}") }).collect::<Vec<_>>().join(" "),
            Err(_) => sql.into(),
        })
    }

    /// Dice si dos definiciones del motor de destino son la misma.
    pub fn same(&self, a: &str, b: &str) -> bool {
        a == b || self.canon(a) == self.canon(b)
    }
}

/// Columnas con nombre propio, consulta y si lleva CHECK OPTION.
fn parse_view(e: Engine, sql: &str) -> Res<(Vec<String>, Query, bool)> {
    whole(e, "", sql, |p| {
        p.need("CREATE")?;
        while !p.is("VIEW") {
            if p.is("MATERIALIZED") {
                return Err("es una vista materializada, que solo existe en PostgreSQL".into());
            }
            if p.i > 20 || p.i >= p.v.len() {
                return p.odd();
            }
            p.i += 1;
        }
        p.i += 1;
        if p.eat("IF") {
            p.need("NOT")?;
            p.need("EXISTS")?;
        }
        p.name()?;
        while p.eat(".") {
            p.name()?;
        }
        let names = p.names()?;
        p.need("AS")?;
        let q = p.query()?;
        let check = p.eat("WITH");
        if check {
            let _ = p.eat("CASCADED") || p.eat("LOCAL");
            p.need("CHECK")?;
            p.need("OPTION")?;
        }
        Ok((names, q, check))
    })
}

// ---------------------------------------------------------------- tiempos

/// Meses, días y segundos de un intervalo de PostgreSQL. `None` si tiene otra forma.
fn iv_parse(s: &str) -> Option<[i64; 3]> {
    let mut out = [0; 3];
    let mut it = s.split_whitespace();
    let mut any = false;
    while let Some(w) = it.next() {
        any = true;
        if w.contains(':') {
            let (sign, w) = w.strip_prefix('-').map_or((1, w), |x| (-1, x));
            let l: Vec<i64> = w.split(':').map(|x| x.parse().ok()).collect::<Option<_>>()?;
            out[2] += sign * (l[0] * 3600 + l[1] * 60 + l.get(2).unwrap_or(&0));
            continue;
        }
        let n: i64 = w.parse().ok()?;
        let u = it.next()?.to_lowercase();
        let (i, k) = iv_unit(u.trim_end_matches('s'))?;
        out[i] += n * k;
    }
    any.then_some(out)
}

fn iv_unit(u: &str) -> Option<(usize, i64)> {
    Some(match u {
        "year" => (0, 12), "quarter" => (0, 3), "month" | "mon" => (0, 1), "week" => (1, 7), "day" => (1, 1),
        "hour" => (2, 3600), "minute" | "min" => (2, 60), "second" | "sec" => (2, 1),
        _ => return None,
    })
}

/// Como lo escribe PostgreSQL.
fn iv_text(l: &[i64; 3]) -> String {
    let mut out = vec![];
    let mut put = |n: i64, one: &str| if n != 0 { out.push(format!("{n} {one}{}", if n == 1 { "" } else { "s" })) };
    put(l[0] / 12, "year");
    put(l[0] % 12, "mon");
    put(l[1], "day");
    if l[2] != 0 || out.is_empty() {
        let t = l[2].abs();
        out.push(format!("{}{:02}:{:02}:{:02}", if l[2] < 0 { "-" } else { "" }, t / 3600, t / 60 % 60, t % 60));
    }
    out.join(" ")
}

/// Fecha escrita del todo: el día, la hora y sus decimales. `None` si falta algo o no existe.
fn moment(s: &str) -> Option<(String, Option<String>, String)> {
    let digits = |s: &str, form: &str| s.len() == form.len() && s.bytes().zip(form.bytes()).all(|(a, f)| if f == b'0' { a.is_ascii_digit() } else { a == f });
    let day = s.get(..10).filter(|d| digits(d, "0000-00-00"))?;
    let (y, m, d): (u32, u32, u32) = (day[..4].parse().ok()?, day[5..7].parse().ok()?, day[8..].parse().ok()?);
    let long = match m { 1 | 3 | 5 | 7 | 8 | 10 | 12 => 31, 4 | 6 | 9 | 11 => 30, 2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29, 2 => 28, _ => return None };
    if y == 0 || d == 0 || d > long {
        return None;
    }
    if s.len() == 10 {
        return Some((day.into(), None, String::new()));
    }
    let (t, f) = s[10..].strip_prefix(' ')?.split_once('.').unwrap_or((&s[11..], ""));
    let ok = digits(t, "00:00:00") && t[..2] < *"24" && t[3..5] < *"60" && t[6..] < *"60" && f.len() <= 6 && f.bytes().all(|b| b.is_ascii_digit());
    ok.then(|| (day.into(), Some(t.into()), f.trim_end_matches('0').into()))
}

/// Formato de fecha por piezas: (es un código, letra). Los códigos son los de MySQL.
fn fmt_parse(e: Engine, f: &str) -> Res<Vec<(bool, char)>> {
    let bad = |c: &str| Err(format!("da formato a una fecha con «{c}»"));
    let mut out = vec![];
    let mut rest = f;
    if e == Postgres {
        const L: [(&str, char); 19] = [("YYYY", 'Y'), ("HH24", 'H'), ("HH12", 'h'), ("FMMonth", 'M'), ("FMDay", 'W'), ("FMMM", 'c'), ("FMDD", 'e'), ("FMHH24", 'k'), ("DDD", 'j'), ("Mon", 'b'), ("MM", 'm'), ("DD", 'd'), ("MI", 'i'), ("SS", 's'), ("HH", 'h'), ("AM", 'p'), ("PM", 'p'), ("Dy", 'a'), ("YY", 'y')];
        'next: while let Some(c) = rest.chars().next() {
            if c == '"' {
                let end = rest[1..].find('"').ok_or("da formato a una fecha con un texto sin cerrar")?;
                out.extend(rest[1..end + 1].chars().map(|c| (false, c)));
                rest = &rest[end + 2..];
                continue;
            }
            for (p, k) in L {
                let named = matches!(k, 'M' | 'W' | 'b' | 'a' | 'p');
                let hit = rest.get(..p.len()).is_some_and(|r| r == p || !named && !p.starts_with("FM") && r.eq_ignore_ascii_case(p));
                if hit && !rest[p.len()..].starts_with("TH") && !rest[p.len()..].starts_with("th") {
                    out.push((true, k));
                    rest = &rest[p.len()..];
                    continue 'next;
                }
            }
            if c.is_ascii_alphanumeric() || c == '\\' {
                return bad(rest);
            }
            out.push((false, c));
            rest = &rest[c.len_utf8()..];
        }
        return Ok(out);
    }
    let mut it = f.chars();
    while let Some(c) = it.next() {
        if c != '%' {
            out.push((false, c));
            continue;
        }
        let k = it.next().ok_or("da formato a una fecha con un % suelto")?;
        let many = |l: &str| l.chars().map(|c| (c.is_ascii_alphabetic(), c)).collect::<Vec<_>>();
        match (e, k) {
            (_, '%') => out.push((false, '%')),
            (_, 'T') => out.extend(many("H:i:s")),
            (Sqlite, 'F') => out.extend(many("Y-m-d")),
            (Sqlite, 'R') => out.extend(many("H:i")),
            (Sqlite, 'M') => out.push((true, 'i')),
            (Sqlite, 'S') | (Mysql, 'S') => out.push((true, 's')),
            (Sqlite, 'Y' | 'm' | 'd' | 'H' | 'j') => out.push((true, k)),
            (Mysql, 'I') => out.push((true, 'h')),
            (Mysql, 'Y' | 'm' | 'd' | 'H' | 'j' | 'i' | 's' | 'y' | 'c' | 'e' | 'M' | 'b' | 'W' | 'a' | 'p' | 'h' | 'k') => out.push((true, k)),
            _ => return bad(&format!("%{k}")),
        }
    }
    Ok(out)
}

fn fmt_show(e: Engine, l: &[(bool, char)]) -> Res<String> {
    let mut out = String::new();
    for &(code, c) in l {
        match e {
            _ if !code => match e {
                Postgres if c.is_ascii_alphanumeric() => out += &format!("\"{c}\""),
                Postgres if matches!(c, '"' | '\\') => return Err(format!("da formato a una fecha con «{c}»")),
                Mysql | Sqlite if c == '%' => out += "%%",
                _ => out.push(c),
            },
            Mysql => out.extend(['%', c]),
            Postgres => out += match c { 'Y' => "YYYY", 'H' => "HH24", 'h' => "HH12", 'M' => "FMMonth", 'W' => "FMDay", 'c' => "FMMM", 'e' => "FMDD", 'k' => "FMHH24", 'j' => "DDD", 'b' => "Mon", 'm' => "MM", 'd' => "DD", 'i' => "MI", 's' => "SS", 'p' => "AM", 'a' => "Dy", _ => "YY" },
            Sqlite => out.extend(['%', match c { 'Y' | 'm' | 'd' | 'H' | 'j' => c, 'i' => 'M', 's' => 'S', _ => return Err("da formato a una fecha con nombres o cifras que SQLite no sabe escribir".into()) }]),
        }
    }
    Ok(if e == Postgres { out.replace("\"\"", "") } else { out })
}

// ---------------------------------------------------------------- traducción

/// Familia de un tipo: lo que se puede comparar y operar entre sí.
#[derive(Clone, Copy, Debug, PartialEq)]
enum C {
    Nil,
    Num,
    Bool,
    Text,
    Bytes,
    Date,
    Time,
    Moment,
    Zoned,
    Json,
    Uuid,
    Other,
}

fn cl(k: &Option<Kind>) -> C {
    use Kind::*;
    match k {
        None => C::Nil,
        Some(Bool) => C::Bool,
        Some(Int(_) | BigUnsigned | Dec(_) | Real | Double) => C::Num,
        Some(Char(_) | Var(_) | Text | Enum(_)) => C::Text,
        Some(Bytes) => C::Bytes,
        Some(Date) => C::Date,
        Some(Time) => C::Time,
        Some(DateTime) => C::Moment,
        Some(Zoned) => C::Zoned,
        Some(Json) => C::Json,
        Some(Uuid) => C::Uuid,
        Some(Interval | Other) => C::Other,
    }
}

fn word(c: C) -> &'static str {
    match c {
        C::Nil => "un NULL",
        C::Num => "un número",
        C::Bool => "un verdadero/falso",
        C::Text => "un texto",
        C::Bytes => "datos binarios",
        C::Date => "una fecha",
        C::Time => "una hora",
        C::Moment => "una fecha con hora",
        C::Zoned => "una fecha con zona horaria",
        C::Json => "un JSON",
        C::Uuid => "un UUID",
        C::Other => "un tipo propio del motor",
    }
}

/// Expresión ya traducida, con lo que se sabe de ella en los dos lados.
#[derive(Clone, Debug)]
struct E {
    x: X,
    s: Option<Kind>,
    t: Option<Kind>,
    /// Nunca es NULL.
    nn: bool,
    ci: bool,
    tci: bool,
    frac: Option<u32>,
    /// Lleva una división exacta, cuyos decimales dependen del motor.
    div: bool,
    /// Texto original de un literal.
    lit: Option<String>,
}

fn e(x: X, s: Option<Kind>, t: Option<Kind>) -> E {
    E { x, s, t, nn: false, ci: false, tci: false, frac: Some(0), div: false, lit: None }
}
fn yes(x: X) -> E {
    e(x, Some(Kind::Bool), Some(Kind::Bool))
}
fn int(x: X) -> E {
    e(x, Some(Kind::Int(4)), Some(Kind::Int(4)))
}

#[derive(Default)]
struct Scope {
    srcs: Vec<Src>,
    /// Columnas unidas con USING y la tabla de la que se leen.
    merged: Vec<(String, usize)>,
    aliases: Vec<(String, E)>,
    /// HAVING y ORDER BY: un nombre puede ser una columna o un alias.
    late: bool,
}

#[derive(Clone)]
struct Src {
    name: String,
    out: String,
    cols: Vec<Col>,
    raw: bool,
    table: bool,
}

struct Tr<'a> {
    c: &'a Ctx,
    from: Engine,
    to: Engine,
    same: bool,
    notes: Vec<String>,
    uses: Vec<(String, String)>,
    /// En un programa: si lo calculado se guarda (`true`) o solo se mira.
    store: Option<bool>,
    scopes: Vec<Scope>,
    ctes: Vec<(String, String, Vec<Col>)>,
    n: usize,
}

const AGG: [&str; 8] = ["count", "sum", "avg", "min", "max", "string_agg", "bool_and", "bool_or"];
const TZ: &str = "Las fechas con zona horaria se leen con la zona de cada sesión: en los dos servidores debe ser la misma.";
const FLOAT: &str = "SQLite calcula los decimales en coma flotante: pueden variar las últimas cifras.";
const CASE: &str = "MySQL suele comparar los textos sin distinguir mayúsculas ni acentos y los demás motores sí: algún resultado puede cambiar.";
const NOW: &str = "La hora actual se toma con la zona horaria de cada servidor.";

/// Tipo de una operación entre números, sin contar los decimales.
fn wide(a: &Option<Kind>, c: &Option<Kind>) -> Option<Kind> {
    use Kind::*;
    let digits = |k: &Kind| match k { Dec(Some((_, s))) => Some(*s), Dec(None) => None, _ => Some(0) };
    match (a, c) {
        (None, k) | (k, None) => k.clone(),
        (Some(Real), Some(Real)) => Some(Real),
        (Some(Double | Real), _) | (_, Some(Double | Real)) => Some(Double),
        (Some(a @ Dec(_)), Some(c)) | (Some(a), Some(c @ Dec(_))) => Some(Dec(digits(a).zip(digits(c)).map(|(a, c)| (65, a.max(c))))),
        (Some(BigUnsigned), _) | (_, Some(BigUnsigned)) => Some(BigUnsigned),
        (Some(a), Some(c)) => {
            let w = |k: &Kind| if let Int(n) = k { *n } else { 4 };
            Some(Int(w(a).max(w(c))))
        }
    }
}

fn is_int(k: &Option<Kind>) -> bool {
    matches!(k, Some(Kind::Int(_) | Kind::BigUnsigned | Kind::Bool))
}
fn is_dec(k: &Option<Kind>) -> bool {
    matches!(k, Some(Kind::Dec(_)))
}
fn is_float(k: &Option<Kind>) -> bool {
    matches!(k, Some(Kind::Real | Kind::Double))
}
fn scale(k: &Option<Kind>) -> Option<u32> {
    match k { Some(Kind::Dec(d)) => d.map(|d| d.1), k if is_int(k) => Some(0), _ => None }
}
fn literal(x: &X) -> Option<i64> {
    if let X::Num(v) = x { v.parse().ok() } else { None }
}

/// La expresión da siempre verdadero, falso o NULL.
fn truth(x: &X) -> bool {
    match x {
        X::Bool(_) | X::Not(_) | X::Logic(..) | X::Is(..) | X::Like(..) | X::Between(..) | X::In(..) | X::InQ(..) | X::Exists(_) => true,
        X::Bin(o, ..) => CMP.contains(&o.as_str()) || o == "XOR",
        X::Call(c) => c.name.starts_with("regexp"),
        _ => false,
    }
}

/// Recorre una expresión y las consultas que lleva dentro. `f` dice si hay que seguir hacia dentro.
fn walk(x: &X, f: &mut dyn FnMut(&X) -> bool) {
    if !f(x) {
        return;
    }
    match x {
        X::Neg(a) | X::Not(a) | X::Is(a, _) | X::Cast(a, _) | X::Interval(a, _) => walk(a, f),
        X::Logic(_, l) | X::Concat(l) => l.iter().for_each(|x| walk(x, f)),
        X::Bin(_, a, c) | X::Like(_, a, c, _) | X::Zone(a, c) => [a, c].into_iter().for_each(|x| walk(x, f)),
        X::Between(a, c, d) => [a, c, d].into_iter().for_each(|x| walk(x, f)),
        X::In(a, l) => std::iter::once(&**a).chain(l).for_each(|x| walk(x, f)),
        X::InQ(a, q) => {
            walk(a, f);
            walk_query(q, f);
        }
        X::Exists(q) | X::Sub(q) => walk_query(q, f),
        X::Case(a, l, o) => {
            a.iter().chain(o).for_each(|x| walk(x, f));
            l.iter().for_each(|(a, c)| [a, c].into_iter().for_each(|x| walk(x, f)));
        }
        X::Call(c) => {
            c.args.iter().chain(&c.filter).chain(c.order.iter().map(|o| &o.x)).for_each(|x| walk(x, f));
            c.over.iter().for_each(|w| w.part.iter().chain(w.order.iter().map(|o| &o.x)).for_each(|x| walk(x, f)));
        }
        _ => {}
    }
}

fn walk_query(q: &Query, f: &mut dyn FnMut(&X) -> bool) {
    fn from(t: &From, f: &mut dyn FnMut(&X) -> bool) {
        match t {
            From::Table(..) => {}
            From::Sub(q, ..) => walk_query(q, f),
            From::Join { l, r, on, .. } => {
                from(l, f);
                from(r, f);
                on.iter().for_each(|x| walk(x, f));
            }
        }
    }
    q.with.iter().for_each(|c| walk_query(&c.q, f));
    match &q.body {
        Body::Select(s) => {
            s.from.iter().for_each(|t| from(t, f));
            s.items.iter().map(|i| &i.x).chain(&s.cond).chain(&s.group).chain(&s.having).for_each(|x| walk(x, f));
        }
        Body::Set(_, l, r) => [l, r].into_iter().for_each(|q| walk_query(q, f)),
    }
    q.order.iter().for_each(|o| walk(&o.x, f));
}

fn has_agg(x: &X) -> bool {
    let mut hit = false;
    walk(x, &mut |x| {
        hit |= matches!(x, X::Call(c) if c.over.is_none() && AGG.contains(&c.name.as_str()));
        !matches!(x, X::Sub(_) | X::Exists(_) | X::InQ(..))
    });
    hit
}

/// Cambia una columna del resultado en todas las partes de una unión.
fn patch(q: &mut Query, i: usize, f: &dyn Fn(X) -> X) {
    match &mut q.body {
        Body::Select(s) => {
            let x = std::mem::replace(&mut s.items[i].x, X::Null);
            s.items[i].x = f(x);
        }
        Body::Set(_, l, r) => {
            patch(l, i, f);
            patch(r, i, f);
        }
    }
}

/// Nombre que pone el motor a una columna sin alias.
fn auto_name(e: Engine, i: &Item) -> String {
    match &i.x {
        X::Path(p) => p.last().cloned().unwrap_or_default(),
        X::Call(c) if e == Postgres => c.name.clone(),
        X::Case(..) if e == Postgres => "case".into(),
        X::Cast(x, t) if e == Postgres => if let X::Path(_) | X::Call(_) = **x { auto_name(e, &Item { x: (**x).clone(), alias: None, text: String::new() }) } else { t.clone() },
        _ if e == Postgres => "?column?".into(),
        X::Str(s) if e == Mysql => s.clone(),
        _ => i.text.clone(),
    }
}

impl Tr<'_> {
    fn note(&mut self, s: &str) {
        if !self.same && !self.notes.iter().any(|x| x == s) {
            self.notes.push(s.into());
        }
    }
    /// Alias propio al comparar: MySQL en Windows los pasa a minúsculas, y su nombre no cambia el resultado.
    fn label(&mut self, a: &str) -> String {
        self.n += 1;
        if self.same { format!("t{}", self.n) } else { a.into() }
    }

    // ------------------------------------------------ consultas

    fn query(&mut self, q: &Query, names: Option<&[String]>, bare: bool, rec: Option<&Cte>) -> Res<(Query, Vec<Col>)> {
        let mark = self.ctes.len();
        let mut with = vec![];
        for c in &q.with {
            let names = if c.cols.is_empty() { None } else { Some(&c.cols[..]) };
            let itself = q.recursive && matches!(c.q.body, Body::Set(..));
            let (t, cols) = self.query(&c.q, names, false, itself.then_some(c))?;
            // La parte recursiva ya la dejó registrada
            let out = match self.ctes.last() {
                Some(l) if itself && l.0 == c.name && self.ctes.len() > mark + with.len() => l.1.clone(),
                _ => {
                    let out = self.label(&c.name);
                    self.ctes.push((c.name.clone(), out.clone(), cols));
                    out
                }
            };
            with.push(Cte { name: out, cols: vec![], q: t });
        }
        let (body, order, cols) = match &q.body {
            Body::Select(s) => {
                let (s, o, c) = self.select(s, &q.order, q.limit.is_some(), names, bare)?;
                (Body::Select(Box::new(s)), o, c)
            }
            Body::Set(op, l, r) => self.set(op, l, r, &q.order, names, rec)?,
        };
        let mut count = |x: &Option<X>, what: &str| -> Res<Option<X>> {
            Ok(match x {
                None | Some(X::Null) => None,
                Some(X::Num(v)) if v.parse::<u64>() == Ok(u64::MAX) => None,
                Some(X::Num(v)) if v.starts_with('-') && self.from == Sqlite && what == "LIMIT" => None,
                Some(X::Num(v)) if v.parse::<u64>().is_ok() => Some(X::Num(v.clone())),
                Some(x @ (X::Path(_) | X::Var(_))) if !self.c.vars.is_empty() => Some(self.x(x)?.x),
                Some(_) => return Err(format!("usa {what} con algo que no es un número fijo")),
            })
        };
        let (limit, offset) = (count(&q.limit, "LIMIT")?, count(&q.offset, "OFFSET")?.filter(|x| *x != n(0)));
        if !with.is_empty() {
            self.ctes.truncate(mark);
        }
        Ok((Query { recursive: q.recursive && !with.is_empty(), with, body, order, limit, offset }, cols))
    }

    #[allow(clippy::type_complexity)]
    fn set(&mut self, op: &str, l: &Query, r: &Query, order: &[Ord], names: Option<&[String]>, rec: Option<&Cte>) -> Res<(Body, Vec<Ord>, Vec<Col>)> {
        let (mut ql, mut cols) = self.query(l, names, false, rec.filter(|_| matches!(l.body, Body::Set(..))))?;
        if let Some(c) = rec {
            if !self.same && cols.iter().any(|c| !matches!((&c.s, &c.t), (Some(Kind::Int(_)), Some(Kind::Int(_))))) {
                return Err("tiene un WITH RECURSIVE con columnas que no son enteras, y cada motor decide su tipo de otra forma".into());
            }
            if !self.ctes.last().is_some_and(|x| x.0 == c.name) || matches!(l.body, Body::Select(_)) {
                let out = self.label(&c.name);
                self.ctes.push((c.name.clone(), out, cols.clone()));
            }
        }
        let (mut qr, right) = self.query(r, None, true, None)?;
        if cols.len() != right.len() {
            return Err("une consultas con distinto número de columnas".into());
        }
        if self.to == Sqlite {
            let nested = |q: &Query| !q.order.is_empty() || q.limit.is_some() || q.offset.is_some() || !q.with.is_empty();
            if nested(&ql) || nested(&qr) || matches!(qr.body, Body::Set(..)) {
                return Err("une consultas entre paréntesis (con su propio ORDER BY o LIMIT, o agrupadas), que SQLite no admite".into());
            }
            if op == "INTERSECT ALL" || op == "EXCEPT ALL" {
                return Err(format!("usa {op}, que SQLite no admite"));
            }
        }
        for (i, (a, c)) in cols.iter_mut().zip(&right).enumerate() {
            let (x, y) = (cl(&a.s), cl(&c.s));
            let (tx, ty) = (cl(&a.t), cl(&c.t));
            let num = |c: C| matches!(c, C::Num | C::Bool);
            if !self.same {
                if x != y && x != C::Nil && y != C::Nil && !(num(x) && num(y)) || num(tx) && !num(ty) && ty != C::Nil {
                    return Err(format!("une en una misma columna {} y {}", word(x), word(y)));
                }
                if self.to == Postgres {
                    if tx == C::Bool && ty == C::Num {
                        patch(&mut ql, i, &|x| cast(x, "integer"));
                        a.t = c.t.clone();
                    } else if tx == C::Num && ty == C::Bool {
                        patch(&mut qr, i, &|x| cast(x, "integer"));
                    }
                    if tx == C::Text && a.t != c.t {
                        for (q, k) in [(&mut ql, &a.t), (&mut qr, &c.t)] {
                            if matches!(k, Some(Kind::Enum(_))) {
                                patch(q, i, &|x| cast(x, "text"));
                            }
                        }
                    }
                }
                if x == C::Text && op != "UNION ALL" && (a.ci || c.ci) != (a.tci || c.tci) {
                    self.note(CASE);
                }
            }
            if matches!(tx, C::Text) && a.t != c.t {
                a.t = Some(Kind::Text);
            } else if tx == ty || tx == C::Nil {
                a.t = if tx == C::Num { wide(&a.t, &c.t) } else { a.t.clone().or(c.t.clone()) };
            }
            a.s = if x == y && x == C::Num { wide(&a.s, &c.s) } else if x == C::Nil || y == C::Num { c.s.clone() } else if x == C::Text && a.s != c.s { Some(Kind::Text) } else { a.s.clone() };
            a.null |= c.null;
            a.ci |= c.ci;
            a.tci |= c.tci;
            a.pk = false;
            if a.frac != c.frac {
                a.frac = Some(6);
            }
        }
        let mut out = vec![];
        for o in order {
            // Aquí solo se puede ordenar por las columnas del resultado
            let c = match &o.x {
                X::Path(p) if p.len() == 1 => cols.iter().find(|c| eq(self.from, &c.name, &p[0])),
                X::Num(v) => v.parse::<usize>().ok().and_then(|i| cols.get(i.wrapping_sub(1))),
                _ => None,
            };
            let c = c.ok_or("ordena una unión por algo que no es una de sus columnas")?.clone();
            let mut v = self.column(&c, None);
            v.x = X::Path(vec![c.to.clone()]);
            out.extend(self.sorted(v, o, false)?);
        }
        if self.same && rec.is_none() && op.starts_with("UNION") {
            // UNION quita los repetidos de todo lo anterior: MySQL lo escribe en todas sus partes y sin paréntesis
            let mut l = vec![];
            if op == "UNION" { arms(ql, op, &mut l) } else { l.push(ql) }
            arms(qr, op, &mut l);
            let q = l.into_iter().reduce(|a, c| plain(Body::Set(op.into(), Box::new(a), Box::new(c)))).unwrap();
            return Ok((q.body, out, cols));
        }
        Ok((Body::Set(op.into(), Box::new(ql), Box::new(qr)), out, cols))
    }

    fn table_of(&self, schema: &str, name: &str) -> Res<&Obj> {
        let names: Vec<_> = self.c.objs.iter().map(|o| o.from.clone()).filter(|f| schema.is_empty() || self.from != Postgres || f.0 == schema).collect();
        let own = schema.is_empty() || match self.from { Mysql => schema.eq_ignore_ascii_case(&self.c.dbs.0), Sqlite => schema.eq_ignore_ascii_case("main"), Postgres => true };
        if !own {
            return Err(format!("lee «{schema}.{name}», que está en otra base de datos"));
        }
        let t = twin(self.from, &names, name).ok_or_else(|| format!("usa «{name}», que no está entre lo que se puede traducir"))?;
        Ok(self.c.objs.iter().find(|o| o.from == t).unwrap())
    }

    /// Devuelve el FROM traducido y sus tablas en el orden en que `*` las recorre.
    fn source(&mut self, f: &From) -> Res<(From, Vec<usize>)> {
        let add = |t: &mut Self, name: &str, out: String, cols: Vec<Col>, table: bool| {
            let l = &mut t.scopes.last_mut().unwrap().srcs;
            l.push(Src { name: name.into(), out, cols, raw: false, table });
            vec![l.len() - 1]
        };
        Ok(match f {
            From::Table(d, t, a) => {
                let cte = self.ctes.iter().rev().find(|c| d.is_empty() && eq(self.from, &c.0, t)).cloned();
                let (to, cols, table) = match cte {
                    Some((_, out, cols)) => ((String::new(), out), cols, false),
                    None => {
                        let o = self.table_of(d, t)?;
                        (o.to.clone(), o.cols.clone(), true)
                    }
                };
                // Sin alias, la tabla se llama como en el destino
                let out = self.label(if a == t { &to.1 } else { a });
                (From::Table(to.0, to.1, out.clone()), add(self, a, out, cols, table))
            }
            From::Sub(q, a, names) => {
                let (q, mut cols) = self.query(q, if names.is_empty() { None } else { Some(names) }, false, None)?;
                cols.iter_mut().for_each(|c| c.pk = false);
                let a = if a.is_empty() { "sub" } else { a };
                let out = self.label(a);
                (From::Sub(Box::new(q), out.clone(), vec![]), add(self, a, out, cols, false))
            }
            From::Join { kind, l, r, on, using, natural, flip } => {
                let (tl, ol) = self.source(l)?;
                let (tr, or) = self.source(r)?;
                let mut on = match on { Some(x) => { let v = self.x(x)?; Some(self.cond(v)?) } None => None };
                let mut names = using.clone();
                if *natural {
                    let sc = self.scopes.last().unwrap();
                    let has = |l: &[usize], n: &str| l.iter().any(|&i| sc.srcs[i].cols.iter().any(|c| eq(self.from, &c.name, n)));
                    names = ol.iter().flat_map(|&i| &sc.srcs[i].cols).map(|c| c.name.clone()).filter(|n| has(&or, n)).collect();
                }
                if *kind == "FULL" && self.to == Mysql {
                    return Err("usa FULL JOIN, que MySQL no tiene".into());
                }
                if !names.is_empty() {
                    if *kind == "FULL" {
                        return Err("usa FULL JOIN con USING".into());
                    }
                    let mut all = vec![];
                    for name in names {
                        let sc = self.scopes.last().unwrap();
                        let pick = |l: &[usize]| {
                            let m = sc.merged.iter().rev().find(|m| eq(self.from, &m.0, &name) && l.contains(&m.1)).map(|m| m.1);
                            let i = m.or_else(|| l.iter().copied().find(|&i| sc.srcs[i].cols.iter().any(|c| eq(self.from, &c.name, &name))))?;
                            Some((i, sc.srcs[i].name.clone()))
                        };
                        let (a, c) = pick(&ol).zip(pick(&or)).ok_or_else(|| format!("une tablas por «{name}», que no está en las dos"))?;
                        let (x, y) = (self.find(&[a.1, name.clone()])?, self.find(&[c.1, name.clone()])?);
                        let v = if *flip { self.compare("=", y, x)? } else { self.compare("=", x, y)? };
                        all.push(v.x);
                        self.scopes.last_mut().unwrap().merged.push((name, a.0));
                    }
                    on = Some(logic(true, all));
                }
                if self.same {
                    on = on.map(top);
                }
                let sc = self.scopes.last_mut().unwrap();
                let lost: Vec<usize> = match *kind { "LEFT" => or.clone(), "FULL" => [&ol[..], &or[..]].concat(), _ => vec![] };
                for i in lost {
                    sc.srcs[i].cols.iter_mut().for_each(|c| c.null = true);
                }
                let all = if *flip { [or, ol] } else { [ol, or] }.concat();
                let kind = if on.is_none() { "CROSS" } else { kind };
                (From::Join { kind, l: Box::new(tl), r: Box::new(tr), on, using: vec![], natural: false, flip: false }, all)
            }
        })
    }

    /// Condición de WHERE, HAVING u ON.
    fn filter(&mut self, x: &X) -> R {
        let v = self.x(x)?;
        let x = self.cond(v)?;
        Ok(if self.same { top(x) } else { x })
    }

    fn select(&mut self, q: &Select, order: &[Ord], limited: bool, names: Option<&[String]>, bare: bool) -> Res<(Select, Vec<Ord>, Vec<Col>)> {
        self.scopes.push(Scope::default());
        let r = self.selected(q, order, limited, names, bare);
        self.scopes.pop();
        r
    }

    fn selected(&mut self, q: &Select, order: &[Ord], limited: bool, names: Option<&[String]>, bare: bool) -> Res<(Select, Vec<Ord>, Vec<Col>)> {
        let mut out = Select { distinct: q.distinct, ..Default::default() };
        let mut stars = vec![];
        if let Some(f) = &q.from {
            let (f, l) = self.source(f)?;
            out.from = Some(f);
            stars = l;
        }
        let inline = |x: &X| if q.windows.is_empty() { Ok(x.clone()) } else { named(x, &q.windows) };

        let mut cols: Vec<Col> = vec![];
        for i in &q.items {
            let mut put = |t: &mut Self, name: String, v: E| {
                let v = t.out(v);
                let to = names.and_then(|l| l.get(cols.len())).cloned();
                let name = to.unwrap_or(name);
                t.scopes.last_mut().unwrap().aliases.push((name.clone(), v.clone()));
                cols.push(Col { name: name.clone(), to: name.clone(), s: v.s, t: v.t, null: !v.nn, ci: v.ci, tci: v.tci, frac: v.frac, ..Default::default() });
                out.items.push(Item { x: v.x, alias: Some(name).filter(|_| !bare), text: String::new() });
            };
            match &i.x {
                X::Path(p) if p.last().is_some_and(|x| x == "*") => {
                    let sc = self.scopes.last().unwrap();
                    let of = p.len().checked_sub(2).map(|k| &p[k]);
                    let mut l: Vec<E> = vec![];
                    let merged: Vec<_> = if of.is_none() { sc.merged.clone() } else { vec![] };
                    let mut used: Vec<String> = vec![];
                    let mut names = vec![];
                    // MySQL y PostgreSQL ponen delante las columnas de USING; SQLite las deja en su sitio
                    if self.from != Sqlite {
                        for (n, k) in &merged {
                            if !used.iter().any(|u| eq(self.from, u, n)) {
                                used.push(n.clone());
                                let c = sc.srcs[*k].cols.iter().find(|c| eq(self.from, &c.name, n)).unwrap();
                                l.push(self.column(c, Some(&sc.srcs[*k])));
                                names.push(c.name.clone());
                            }
                        }
                    }
                    for &k in stars.iter().filter(|&&k| of.is_none_or(|a| eq(self.from, a, &sc.srcs[k].name))) {
                        for c in &sc.srcs[k].cols {
                            if merged.iter().any(|m| eq(self.from, &m.0, &c.name)) {
                                if used.iter().any(|u| eq(self.from, u, &c.name)) {
                                    continue;
                                }
                                used.push(c.name.clone());
                            }
                            l.push(self.column(c, Some(&sc.srcs[k])));
                            names.push(c.name.clone());
                        }
                    }
                    if l.is_empty() {
                        return Err("usa * sin ninguna tabla".into());
                    }
                    for (name, v) in names.into_iter().zip(l) {
                        put(self, name, v);
                    }
                }
                x => {
                    let v = self.x(&inline(x)?)?;
                    let real = if self.from == Sqlite { self.real_name(x) } else { None };
                    let name = i.alias.clone().or(real).unwrap_or_else(|| auto_name(self.from, i));
                    put(self, name, v);
                }
            }
        }
        if let Some(l) = names.filter(|l| l.len() != cols.len()) {
            return Err(format!("da nombre a {} columnas y tiene {}", l.len(), cols.len()));
        }
        if let Some(x) = &q.cond {
            out.cond = Some(self.filter(x)?);
        }
        for x in &q.group {
            let v = match x {
                X::Num(v) => {
                    let i = v.parse::<usize>().ok().filter(|i| (1..=cols.len()).contains(i)).ok_or("agrupa por una columna que no existe")?;
                    self.scopes.last().unwrap().aliases[i - 1].1.clone()
                }
                x => self.x(x)?,
            };
            self.solid(&v)?;
            if cl(&v.s) == C::Text && v.ci != v.tci {
                self.note(CASE);
            }
            if cl(&v.s) == C::Json {
                return Err("agrupa por un JSON".into());
            }
            out.group.push(v.x);
        }
        self.scopes.last_mut().unwrap().late = true;
        if let Some(x) = &q.having {
            out.having = Some(self.filter(&inline(x)?)?);
        }
        if q.distinct {
            for c in &cols {
                if cl(&c.s) == C::Text && c.ci != c.tci {
                    self.note(CASE);
                } else if cl(&c.s) == C::Json && !self.same {
                    return Err("usa DISTINCT con una columna JSON".into());
                }
            }
        }
        let mut sort = vec![];
        for o in order {
            let v = match &o.x {
                X::Num(v) => {
                    let i = v.parse::<usize>().ok().filter(|i| (1..=cols.len()).contains(i)).ok_or("ordena por una columna que no existe")?;
                    self.scopes.last().unwrap().aliases[i - 1].1.clone()
                }
                X::Path(p) if p.len() == 1 => {
                    let l = &self.scopes.last().unwrap().aliases;
                    // Un nombre solo es antes un alias que una columna, en los tres motores
                    match l.iter().find(|a| eq(self.from, &a.0, &p[0])) {
                        Some(a) => a.1.clone(),
                        None => self.x(&o.x)?,
                    }
                }
                x => self.x(&inline(x)?)?,
            };
            if limited && cl(&v.s) == C::Text {
                self.note("El orden de los textos depende de cada motor: con LIMIT pueden salir otras filas.");
            }
            sort.extend(self.sorted(v, o, q.distinct)?);
        }
        if !self.same {
            self.grouped(&out, &sort)?;
        }
        Ok((out, sort, cols))
    }

    /// Nombre de la columna tal como está en su tabla.
    fn real_name(&self, x: &X) -> Option<String> {
        let X::Path(p) = x else { return None };
        let name = p.last()?;
        let sc = self.scopes.last()?;
        let of = p.len().checked_sub(2).map(|i| &p[i]);
        sc.srcs.iter().filter(|s| of.is_none_or(|a| eq(self.from, a, &s.name))).flat_map(|s| &s.cols).find(|c| eq(self.from, &c.name, name)).map(|c| c.name.clone())
    }

    /// MySQL y SQLite dejan leer columnas que no están en el GROUP BY, con el valor de una fila cualquiera.
    fn grouped(&self, q: &Select, sort: &[Ord]) -> Res<()> {
        let all: Vec<&X> = q.items.iter().map(|i| &i.x).chain(&q.having).chain(sort.iter().map(|o| &o.x)).collect();
        if q.group.is_empty() && !all.iter().any(|x| has_agg(x)) {
            return if q.having.is_some() { Err("usa HAVING sin agrupar".into()) } else { Ok(()) };
        }
        let sc = self.scopes.last().unwrap();
        // Con la clave primaria en el GROUP BY, lo demás de esa tabla ya está decidido
        let fixed: Vec<&str> = sc.srcs.iter().filter(|s| s.table && s.cols.iter().any(|c| c.pk) && s.cols.iter().filter(|c| c.pk).all(|c| q.group.contains(&X::Col(s.out.clone(), c.to.clone())))).map(|s| &*s.out).collect();
        let mut bad = None;
        for x in all {
            walk(x, &mut |x| {
                if q.group.contains(x) || matches!(x, X::Call(c) if c.over.is_none() && AGG.contains(&c.name.as_str())) {
                    return false;
                }
                if let X::Col(t, c) = x {
                    if sc.srcs.iter().any(|s| !s.raw && s.out == *t) && !fixed.contains(&&**t) {
                        bad = Some(c.clone());
                    }
                }
                true
            });
        }
        match bad {
            Some(c) => Err(format!("lee «{c}» sin agrupar por ella ni resumirla (SUM, MAX…): su valor sería el de una fila cualquiera")),
            None => Ok(()),
        }
    }

    /// Orden con los NULL en el mismo sitio que en el origen.
    fn sorted(&mut self, v: E, o: &Ord, distinct: bool) -> Res<Vec<Ord>> {
        let first = o.first.unwrap_or(if self.from == Postgres { o.desc } else { !o.desc });
        let normal = if self.to == Postgres { o.desc } else { !o.desc };
        if self.same {
            return Ok(vec![Ord { x: v.x, desc: o.desc, first: Some(first).filter(|f| *f != normal) }]);
        }
        self.solid(&v)?;
        if matches!(cl(&v.s), C::Json | C::Other) {
            return Err(format!("ordena por {}", word(cl(&v.s))));
        }
        self.no_enum(&v, "ordena por")?;
        let mut out = vec![];
        let mut first = Some(first).filter(|f| *f != normal && !v.nn && v.x != X::Null);
        if let (Mysql, Some(f)) = (self.to, first) {
            if distinct {
                return Err("ordena los NULL de otra forma junto con DISTINCT, y MySQL no lo permite".into());
            }
            out.push(Ord { x: X::Is(b(v.x.clone()), What::Null), desc: f, first: None });
            first = None;
        }
        out.push(Ord { x: v.x, desc: o.desc, first });
        Ok(out)
    }

    /// Un enumerado se ordena por su posición, y traducido a texto, por el alfabeto.
    fn no_enum(&self, v: &E, what: &str) -> Res<()> {
        let is = |k: &Option<Kind>| matches!(k, Some(Kind::Enum(_)));
        if is(&v.s) != is(&v.t) { Err(format!("{what} un enumerado, que en el destino es un texto y se ordena de otra forma")) } else { Ok(()) }
    }

    // ------------------------------------------------ nombres

    fn column(&self, c: &Col, of: Option<&Src>) -> E {
        let x = match of {
            Some(s) if s.raw && s.out.is_empty() => X::Raw(ident(self.to, &c.to)),
            Some(s) if s.raw => X::Raw(format!("{}.{}", s.out, ident(self.to, &c.to))),
            Some(s) => X::Col(s.out.clone(), c.to.clone()),
            None => X::Col(String::new(), c.to.clone()),
        };
        // PostgreSQL no tiene en cuenta los espacios con que rellena un CHAR; SQLite los guarda como un texto más
        let x = if self.from == Postgres && self.to == Sqlite && matches!(c.s, Some(Kind::Char(_))) { call("rtrim", vec![x]) } else { x };
        E { x, s: c.s.clone(), t: c.t.clone(), nn: !c.null, ci: c.ci, tci: c.tci, frac: c.frac, div: false, lit: None }
    }

    fn find(&self, p: &[String]) -> Res<E> {
        let from = self.from;
        let p = if p.len() == 3 {
            if from == Mysql && !p[0].eq_ignore_ascii_case(&self.c.dbs.0) {
                return Err(format!("lee «{}», que está en otra base de datos", p.join(".")));
            }
            &p[1..]
        } else {
            p
        };
        let Some(name) = p.last().filter(|_| p.len() < 3) else { return Err(format!("usa el nombre «{}»", p.join("."))) };
        let of = p.len().checked_sub(2).map(|i| &p[i]);
        let var = self.c.vars.iter().find(|v| of.is_none() && eq(from, &v.name, name));
        if let (Some(v), true) = (var, from != Postgres) {
            return Ok(E { ci: from == Mysql, tci: self.to == Mysql, frac: None, ..e(X::Raw(v.to.clone()), Some(v.s.clone()), Some(v.t.clone())) });
        }
        for sc in self.scopes.iter().rev() {
            let mut hit: Vec<(usize, &Src, &Col)> = vec![];
            for (i, s) in sc.srcs.iter().enumerate().filter(|(_, s)| of.map_or(!s.raw, |a| eq(from, a, &s.name) || s.raw && s.name.eq_ignore_ascii_case(a))) {
                hit.extend(s.cols.iter().find(|c| eq(from, &c.name, name)).map(|c| (i, s, c)));
            }
            if hit.len() > 1 && of.is_none() {
                if let Some(m) = sc.merged.iter().rev().find(|m| eq(from, &m.0, name)) {
                    hit.retain(|h| h.0 == m.1);
                }
            }
            let alias = sc.aliases.iter().find(|a| of.is_none() && from != Postgres && eq(from, &a.0, name)).map(|a| &a.1);
            match (&hit[..], alias) {
                ([(_, s, c)], alias) => {
                    let v = self.column(c, Some(s));
                    if var.is_some() || alias.is_some_and(|a| sc.late && a.x != v.x) {
                        return Err(format!("usa «{name}», que puede ser dos cosas a la vez"));
                    }
                    return Ok(v);
                }
                ([], Some(a)) => return Ok(a.clone()),
                ([], None) => {}
                _ => return Err(format!("usa «{name}», que está en varias tablas")),
            }
        }
        if let Some(v) = var {
            return Ok(E { ci: from == Mysql, tci: self.to == Mysql, frac: None, ..e(X::Raw(v.to.clone()), Some(v.s.clone()), Some(v.t.clone())) });
        }
        Err(format!("usa «{}», que no es una columna conocida de los dos lados", p.join(".")))
    }

    // ------------------------------------------------ tipos

    /// El valor tiene la misma clase en los dos lados, así que se puede operar con él.
    fn solid(&self, v: &E) -> Res<()> {
        let ok = self.same || match (cl(&v.s), cl(&v.t)) {
            (a, c) if a == c => true,
            (C::Nil, _) | (_, C::Nil) | (C::Num, C::Bool) | (C::Bool, C::Num) | (C::Uuid, C::Text) | (C::Zoned, C::Moment) | (C::Moment, C::Zoned) => true,
            _ => false,
        };
        if ok { Ok(()) } else { Err(format!("opera con «{}», que es {} en el origen y {} en el destino", show(self.to, &v.x), word(cl(&v.s)), word(cl(&v.t)))) }
    }

    fn num(&self, v: &E, what: &str) -> R {
        self.solid(v)?;
        Ok(match (cl(&v.s), cl(&v.t)) {
            (C::Nil, _) => v.x.clone(),
            (C::Num | C::Bool, C::Bool) if self.to == Postgres => cast(v.x.clone(), "integer"),
            (C::Num | C::Bool, _) => v.x.clone(),
            (C::Text, _) if self.from != Postgres && v.lit.as_ref().is_some_and(|l| l.parse::<i64>().is_ok()) => X::Num(v.lit.clone().unwrap()),
            (c, _) => return Err(format!("{what} con {}", word(c))),
        })
    }

    fn cond(&mut self, v: E) -> R {
        if self.same {
            return Ok(match v.x {
                // MySQL escribe (0 <> x) donde se puso x
                X::Bin(o, a, z) if o == "<>" && *z == n(0) => *a,
                x => x,
            });
        }
        self.solid(&v)?;
        Ok(match (cl(&v.s), cl(&v.t)) {
            (C::Nil, _) | (C::Num | C::Bool, C::Bool) => v.x,
            (C::Num | C::Bool, _) => match v.x {
                X::Num(x) if self.to == Postgres => X::Bool(x.parse::<f64>().is_ok_and(|f| f != 0.0)),
                x => bin("<>", x, n(0)),
            },
            (c, _) => return Err(format!("usa {} como condición", word(c))),
        })
    }

    /// Valor para un campo o una variable.
    fn store(&mut self, v: E, s: &Kind, d: &Kind) -> R {
        let (s, d) = (Some(s.clone()), Some(d.clone()));
        let v = self.out(v);
        Ok(match (cl(&v.s), cl(&s)) {
            (C::Nil, _) => v.x,
            (C::Num | C::Bool, C::Num | C::Bool) => {
                let x = self.num(&E { t: v.t.clone(), ..v.clone() }, "opera")?;
                match (self.to, cl(&d), cl(&v.t)) {
                    (Postgres, C::Bool, C::Bool) => v.x,
                    (Postgres, C::Bool, _) => self.cond(v)?,
                    _ => x,
                }
            }
            (C::Text, C::Date | C::Moment | C::Zoned | C::Time) if v.lit.is_some() => {
                let like = E { frac: None, ..e(X::Null, s, d) };
                self.date_lit(v.lit.as_deref().unwrap(), &like, ">=")?
            }
            (C::Text, C::Text | C::Uuid) => { self.solid(&v)?; v.x }
            (C::Moment | C::Zoned, C::Moment | C::Zoned) if self.to != Sqlite || cl(&v.s) == cl(&s) => { self.solid(&v)?; v.x }
            (a, c) if a == c => { self.solid(&v)?; v.x }
            (a, c) => return Err(format!("guarda {} donde va {}", word(a), word(c))),
        })
    }

    /// Lo que sale en el resultado: MySQL da sus divisiones con un número fijo de decimales.
    fn out(&mut self, v: E) -> E {
        match scale(&v.s) {
            Some(k) if v.div && self.from == Mysql && !self.same && is_dec(&v.s) => E { x: call("round", vec![v.x, n(k.into())]), div: false, ..v },
            _ => v,
        }
    }

    fn text(&mut self, v: &E) -> R {
        self.solid(v)?;
        let ty = match self.to { Mysql => "char", _ => "text" };
        let x = v.x.clone();
        Ok(match cl(&v.s) {
            C::Nil => x,
            C::Text if self.to == Postgres && matches!(v.t, Some(Kind::Enum(_) | Kind::Char(_))) => cast(x, ty),
            C::Text => x,
            C::Uuid if self.to == Postgres => cast(x, ty),
            C::Uuid => x,
            C::Date if self.to == Sqlite => x,
            C::Date => cast(x, ty),
            C::Bool if self.from == Postgres => X::Case(None, vec![(x.clone(), s("true")), (not(x), s("false"))], None),
            C::Num | C::Bool if is_int(&v.s) => match x {
                X::Num(n) => X::Str(n),
                x if cl(&v.t) == C::Bool && self.to == Postgres => cast(cast(x, "integer"), ty),
                x if is_int(&v.t) => cast(x, ty),
                _ => return Err("convierte en texto un número que en el destino tiene decimales".into()),
            },
            // Solo coincide si los dos guardan los mismos decimales
            C::Num if self.from != Sqlite && self.to != Sqlite && scale(&v.s).is_some() && scale(&v.s) == scale(&v.t) && matches!(x, X::Col(..) | X::Raw(_)) => cast(x, ty),
            c => return Err(format!("convierte {} en texto, y cada motor lo escribe de otra forma", if c == C::Num { "un número con decimales" } else { word(c) })),
        })
    }

    /// Fecha escrita en la consulta, comparada con (o guardada en) algo como `like`.
    fn date_lit(&mut self, v: &str, like: &E, op: &str) -> R {
        let bad = || format!("usa la fecha «{v}», que no está escrita como 2024-12-31 o 2024-12-31 23:59:59");
        let zone = v.strip_suffix("+00");
        if cl(&like.s) == C::Time {
            let ok = moment(&format!("2000-01-01 {v}")).is_some_and(|m| m.2.is_empty() && m.1.is_some());
            if !ok || self.to == Sqlite && like.frac.unwrap_or(0) > 0 {
                return Err(format!("usa la hora «{v}»"));
            }
            return Ok(if self.to == Sqlite { s(v) } else { cast(s(v), "time") });
        }
        let (day, time, frac) = moment(zone.unwrap_or(v)).ok_or_else(bad)?;
        let midnight = time.as_deref().is_none_or(|t| t == "00:00:00") && frac.is_empty();
        if cl(&like.s) == C::Date {
            if !midnight || self.from == Sqlite && time.is_some() {
                return Err(format!("compara una fecha sin hora con «{v}»"));
            }
            return Ok(if self.to == Sqlite { s(&day) } else { cast(s(&day), "date") });
        }
        if self.from == Sqlite && time.is_none() && !["<", ">="].contains(&op) {
            // SQLite compara letra a letra: '2024-01-01 00:00:00' es mayor que '2024-01-01'
            return Err(format!("compara una fecha con hora con «{v}», que en SQLite no incluye las 00:00:00"));
        }
        if cl(&like.s) == C::Zoned {
            if self.to == Sqlite || self.from == Sqlite || self.from == Postgres && self.to == Mysql {
                return Err("compara una fecha con zona horaria con una escrita en la consulta".into());
            }
            self.note(TZ);
        }
        let time = time.unwrap_or("00:00:00".into());
        let short = format!("{day} {time}{}", if frac.is_empty() { String::new() } else { format!(".{frac}") });
        Ok(match self.to {
            Postgres => cast(s(&short), "timestamp"),
            Mysql => cast(s(&short), "datetime"),
            // El texto debe tener las mismas cifras que lo guardado
            Sqlite => match like.frac {
                Some(k) if k > 0 => {
                    if frac.len() > k as usize {
                        return Err(format!("compara con «{v}», más preciso que la columna"));
                    }
                    s(&format!("{day} {time}.{frac:0<w$}", w = k as usize))
                }
                Some(_) if !frac.is_empty() => return Err(format!("compara con «{v}», más preciso que la columna")),
                _ => s(&short),
            },
        })
    }

    /// Deja dos valores listos para compararse.
    fn pair(&mut self, op: &str, l: &mut E, r: &mut E) -> Res<()> {
        if self.same {
            let v = self.even(vec![l.clone(), r.clone()]);
            (l.x, r.x) = (v[0].x.clone(), v[1].x.clone());
            return Ok(());
        }
        self.solid(l)?;
        self.solid(r)?;
        let (a, c) = (cl(&l.s), cl(&r.s));
        let dated = |c: C| matches!(c, C::Date | C::Moment | C::Zoned | C::Time);
        let order = !matches!(op, "=" | "<>" | "<=>");
        match (a, c) {
            (C::Nil, _) | (_, C::Nil) => {}
            (C::Num | C::Bool, C::Num | C::Bool) => {
                if self.to == Postgres && cl(&l.t) != cl(&r.t) {
                    for (p, q) in [(0, 1), (1, 0)] {
                        let v = [&*l, &*r];
                        if let (C::Bool, Some(k @ (0 | 1)), false) = (cl(&v[p].t), literal(&v[q].x), order) {
                            *(if q == 0 { &mut *l } else { &mut *r }) = yes(X::Bool(k == 1));
                            return Ok(());
                        }
                    }
                }
                if self.to != Postgres || cl(&l.t) != cl(&r.t) {
                    (l.x, r.x) = (self.num(l, "compara")?, self.num(r, "compara")?);
                }
            }
            (C::Num | C::Bool, C::Text) | (C::Text, C::Num | C::Bool) => {
                let (t, x) = if a == C::Text { (&mut *l, &r.x) } else { (&mut *r, &l.x) };
                let _ = x;
                match &t.lit {
                    Some(v) if v.parse::<i64>().is_ok() && self.from != Postgres => t.x = X::Num(v.clone()),
                    _ => return Err("compara un texto con un número".into()),
                }
                t.s = Some(Kind::Int(8));
                t.t = t.s.clone();
                return self.pair(op, l, r);
            }
            (C::Text, C::Text) => {
                if order {
                    self.no_enum(l, "compara con < o >")?;
                    self.no_enum(r, "compara con < o >")?;
                }
                let (x, y) = (l.lit.is_some(), r.lit.is_some());
                // Un enumerado de PostgreSQL solo se compara con sus valores o convertido en texto
                if !x && !y {
                    (l.x, r.x) = (self.text(l)?, self.text(r)?);
                }
                let (s, t) = ((l.ci || x) && (r.ci || y) && (l.ci || r.ci), (l.tci || x) && (r.tci || y) && (l.tci || r.tci));
                if s != t {
                    self.note(CASE);
                }
            }
            (C::Uuid, C::Uuid) => {}
            (C::Uuid, C::Text) | (C::Text, C::Uuid) => {
                let t = if a == C::Text { l } else { r };
                let v = t.lit.as_ref().filter(|v| v.len() == 36).ok_or("compara un UUID con un texto")?;
                t.x = X::Str(v.to_lowercase());
            }
            (C::Bytes, C::Bytes) if !order => {}
            (C::Zoned, C::Text) if self.from == Mysql && self.to == Sqlite && r.lit.is_some() => {
                let like = E { frac: None, ..e(X::Null, Some(Kind::DateTime), Some(Kind::DateTime)) };
                r.x = self.date_lit(&r.lit.clone().unwrap(), &like, op)?;
                self.utc(l, r);
            }
            (x, C::Text) if dated(x) && r.lit.is_some() => r.x = self.date_lit(&r.lit.clone().unwrap(), l, op)?,
            (C::Text, x) if dated(x) && l.lit.is_some() => {
                let back = match op { "<" => ">", ">" => "<", "<=" => ">=", ">=" => "<=", o => o };
                l.x = self.date_lit(&l.lit.clone().unwrap(), r, back)?;
            }
            (C::Time, C::Time) if self.to != Sqlite || l.frac == r.frac => {}
            (x, y) if dated(x) && dated(y) && x != C::Time && y != C::Time => {
                // Una fecha escrita se adapta a lo que tiene enfrente
                if let (Some(v), None) = (&r.lit, &l.lit) {
                    r.x = self.date_lit(&v.clone(), l, op)?;
                    return Ok(());
                }
                if let (Some(v), None) = (&l.lit, &r.lit) {
                    l.x = self.date_lit(&v.clone(), r, op)?;
                    return Ok(());
                }
                if x != y && self.from == Sqlite {
                    return Err(format!("compara {} con {}", word(x), word(y)));
                }
                if (x == C::Zoned) != (y == C::Zoned) {
                    self.note(TZ);
                    if self.to == Sqlite {
                        if x == C::Zoned { self.utc(l, r) } else { self.utc(r, l) }
                        return Ok(());
                    }
                }
                if self.to == Sqlite && x != C::Zoned {
                    for v in [&mut *l, &mut *r] {
                        if x != y && cl(&v.s) == C::Date {
                            v.x = call("datetime", vec![v.x.clone()]);
                            v.frac = Some(0);
                        }
                    }
                    let short = |f: Option<u32>| f.unwrap_or(0) == 0;
                    if x == C::Moment || y == C::Moment {
                        if l.frac != r.frac && !(short(l.frac) && short(r.frac)) {
                            return Err("compara fechas con distintos decimales de segundo, que en SQLite son textos distintos".into());
                        }
                    }
                }
            }
            (x, y) => return Err(format!("compara {} con {}", word(x), word(y))),
        }
        Ok(())
    }

    /// SQLite: pasa a UTC una fecha con zona horaria y otra con la hora del equipo, escritas igual.
    fn utc(&mut self, zoned: &mut E, local: &mut E) {
        let f = |x: &X| call("strftime", vec![s("%Y-%m-%d %H:%M:%f"), x.clone()]);
        zoned.x = f(&zoned.x);
        let X::Call(mut c) = f(&local.x) else { unreachable!() };
        c.args.push(s("utc"));
        local.x = X::Call(c);
    }

    fn compare(&mut self, op: &str, mut l: E, mut r: E) -> Res<E> {
        if op == "<=>" && (l.x == X::Null || r.x == X::Null) {
            let x = if r.x == X::Null { l.x } else { r.x };
            return Ok(E { nn: true, ..yes(X::Is(b(x), What::Null)) });
        }
        self.pair(op, &mut l, &mut r)?;
        let nn = op == "<=>" || l.nn && r.nn;
        let (mut op, mut a, mut c) = (op.to_string(), l.x, r.x);
        if self.same {
            // La constante, a la derecha
            let fixed = |x: &X| matches!(x, X::Num(_) | X::Str(_) | X::Bool(_) | X::Null);
            if fixed(&a) && (!fixed(&c) || c == X::Null) {
                (a, c) = (c, a);
                op = match op.as_str() { "<" => ">", ">" => "<", "<=" => ">=", ">=" => "<=", o => o }.into();
            }
        }
        Ok(E { nn, ..yes(bin(&op, a, c)) })
    }

    /// Los textos escritos junto a una fecha son fechas.
    fn dates(&mut self, l: &mut [E]) -> Res<()> {
        if let Some(like) = l.iter().find(|v| v.lit.is_none() && matches!(cl(&v.s), C::Date | C::Moment)).cloned() {
            for v in l.iter_mut().filter(|v| cl(&v.s) == C::Text && v.lit.is_some()) {
                let x = self.date_lit(v.lit.as_deref().unwrap(), &like, "=")?;
                *v = E { x, nn: true, lit: None, ..like.clone() };
            }
        }
        Ok(())
    }

    /// Valores que acaban en el mismo sitio (CASE, COALESCE...): todos con el mismo tipo.
    fn unify(&mut self, mut l: Vec<E>, what: &str) -> Res<(Vec<X>, E)> {
        if self.same {
            let l = self.even(l);
            let t = l.iter().fold(None, |t: Option<Kind>, v| if cl(&v.t) == C::Num { wide(&t.filter(|t| cl(&Some(t.clone())) == C::Num), &v.t) } else { t.or(v.t.clone()) });
            return Ok((l.iter().map(|v| v.x.clone()).collect(), e(X::Null, t.clone(), t)));
        }
        self.dates(&mut l)?;
        let mut kind = C::Nil;
        for v in &l {
            self.solid(v)?;
            let c = cl(&v.s);
            kind = match (kind, c) {
                (C::Nil, c) | (c, C::Nil) => c,
                (a, c) if a == c => c,
                (C::Num | C::Bool, C::Num | C::Bool) => C::Num,
                (a, c) => return Err(format!("mezcla {} y {} en {what}", word(a), word(c))),
            };
        }
        let mixed = matches!(kind, C::Num | C::Bool) && l.iter().any(|v| cl(&v.t) == C::Bool) && l.iter().any(|v| cl(&v.t) == C::Num);
        let enums = kind == C::Text && l.iter().any(|v| matches!(v.t, Some(Kind::Enum(_))) && v.t != l[0].t || v.lit.is_none() && v.t != l[0].t);
        let mut frac = None;
        for (i, v) in l.iter_mut().enumerate() {
            if mixed {
                v.x = self.num(v, "calcula")?;
                if cl(&v.t) == C::Bool {
                    v.t = Some(Kind::Int(4));
                }
            } else if enums {
                v.x = self.text(v)?;
            }
            if kind == C::Moment && self.to == Sqlite && i > 0 && frac != v.frac && cl(&v.s) != C::Nil {
                return Err(format!("mezcla en {what} fechas con distintos decimales de segundo"));
            }
            if cl(&v.s) != C::Nil {
                frac = v.frac;
            }
        }
        let some: Vec<&E> = l.iter().filter(|v| cl(&v.s) != C::Nil).collect();
        let same = |f: &dyn Fn(&E) -> Option<Kind>| {
            // Un texto escrito toma el tipo de lo demás
            let k = some.iter().find(|v| v.lit.is_none()).or(some.first()).and_then(|v| f(v));
            if matches!(cl(&k), C::Num | C::Bool) {
                some.iter().fold(None, |t, v| if t == f(v) { t } else { wide(&t, &f(v)) })
            } else if some.iter().any(|v| v.lit.is_none() && f(v) != k) && cl(&k) == C::Text {
                Some(Kind::Text)
            } else {
                k
            }
        };
        let r = E {
            ci: some.iter().any(|v| v.ci),
            tci: some.iter().any(|v| v.tci),
            div: some.iter().any(|v| v.div),
            frac,
            ..e(X::Null, same(&|v| v.s.clone()), same(&|v| v.t.clone()))
        };
        Ok((l.into_iter().map(|v| v.x).collect(), r))
    }

    /// PostgreSQL escribe las conversiones entre números que hace solo: se quitan las que no cambian el tipo de la operación.
    fn even(&self, l: Vec<E>) -> Vec<E> {
        if self.to != Postgres || !l.iter().all(|v| matches!(cl(&v.t), C::Num | C::Nil)) {
            return l;
        }
        let base: Vec<E> = l
            .iter()
            .map(|v| match &v.x {
                X::Cast(x, t) if matches!(t.as_str(), "numeric" | "double precision" | "bigint" | "integer") => match self.kind_of(x) {
                    k if cl(&k) == C::Num && wide(&k, &v.t) == v.t => E { x: (**x).clone(), t: k, ..v.clone() },
                    _ => v.clone(),
                },
                _ => v.clone(),
            })
            .collect();
        let rank = |k: &Option<Kind>| match k { Some(Kind::Dec(_)) => 10, Some(Kind::Real) => 11, Some(Kind::Double) => 12, Some(Kind::Int(n)) => u32::from(*n), _ => 0 };
        let top = |l: &[E]| l.iter().map(|v| rank(&v.t)).max().unwrap_or(0);
        let want = top(&l);
        if top(&base) == want {
            return base;
        }
        let name = match want { 10 => "numeric", 12 => "double precision", 8 => "bigint", 4 => "integer", _ => return l };
        base.into_iter().map(|v| if rank(&v.t) == want || v.t.is_none() { v } else { E { t: Some(translate::parse(Postgres, name, &Enums::new())), x: cast(v.x, name), ..v } }).collect()
    }

    /// Tipo de una expresión ya resuelta de PostgreSQL, si se sabe.
    fn kind_of(&self, x: &X) -> Option<Kind> {
        match x {
            X::Col(t, c) => self.scopes.iter().rev().flat_map(|s| &s.srcs).find(|s| s.out == *t).and_then(|s| s.cols.iter().find(|d| d.to == *c)).and_then(|c| c.t.clone()),
            X::Num(v) => number(Postgres, v),
            X::Cast(_, t) => Some(translate::parse(Postgres, t, &self.c.enums.1)),
            X::Neg(x) => self.kind_of(x),
            X::Bin(o, a, c) if !truth(x) => {
                let _ = o;
                let (a, c) = (self.kind_of(a), self.kind_of(c));
                if cl(&a) == C::Num && cl(&c) == C::Num { wide(&a, &c) } else { None }
            }
            X::Case(_, l, o) => l.iter().map(|x| &x.1).chain(o.as_deref()).map(|x| self.kind_of(x)).reduce(|a, c| wide(&a, &c)).flatten(),
            X::Call(c) => result(&c.name, &c.args.iter().map(|x| self.kind_of(x)).collect::<Vec<_>>()),
            X::Sub(q) => match &q.body { Body::Select(s) if s.items.len() == 1 => None.or_else(|| match &s.items[0].x { X::Call(c) if c.name == "count" => Some(Kind::Int(8)), _ => None }), _ => None },
            _ => None,
        }
    }
}

/// Partes de una cadena de uniones que se pueden escribir seguidas.
fn arms(q: Query, op: &str, out: &mut Vec<Query>) {
    let bare = q.with.is_empty() && q.order.is_empty() && q.limit.is_none() && q.offset.is_none();
    match q.body {
        Body::Set(k, l, r) if bare && (k == "UNION ALL" || k == op) => {
            arms(*l, op, out);
            arms(*r, op, out);
        }
        body => out.push(Query { body, ..q }),
    }
}

/// Tipo de un número escrito en la consulta.
fn number(e: Engine, v: &str) -> Option<Kind> {
    Some(if v.contains(['e', 'E']) {
        if e == Postgres { Kind::Dec(None) } else { Kind::Double }
    } else if let Some((i, d)) = v.split_once('.') {
        if e == Sqlite { Kind::Double } else { Kind::Dec(Some(((i.len() + d.len()) as u32, d.len() as u32))) }
    } else if v.parse::<i32>().is_ok() {
        Kind::Int(4)
    } else if v.parse::<i64>().is_ok() {
        Kind::Int(8)
    } else {
        Kind::Dec(None)
    })
}

/// Tipo que da una función de PostgreSQL.
fn result(name: &str, a: &[Option<Kind>]) -> Option<Kind> {
    use Kind::*;
    let first = a.first().cloned().flatten();
    match name {
        "count" | "row_number" | "rank" | "dense_rank" => Some(Int(8)),
        "sum" => match first { Some(Int(8)) => Some(Dec(None)), Some(Int(_)) => Some(Int(8)), k => k },
        "avg" => match first { Some(Int(_) | Dec(_)) => Some(Dec(None)), Some(_) => Some(Double), None => None },
        "round" | "trunc" | "ceil" | "floor" => match first { Some(Dec(_)) => Some(Dec(None)), Some(_) => Some(Double), None => None },
        "abs" | "min" | "max" | "lag" | "lead" | "first_value" | "last_value" | "nullif" => first,
        "coalesce" if a.iter().all(|k| cl(k) == C::Text) => Some(Text),
        "coalesce" | "greatest" | "least" => a.iter().cloned().reduce(|a, c| wide(&a, &c)).flatten(),
        "extract" => Some(Dec(None)),
        "date_part" => Some(Double),
        "char_length" | "octet_length" | "instr" | "ntile" => Some(Int(4)),
        "upper" | "lower" | "trim" | "ltrim" | "rtrim" | "replace" | "substr" | "left" | "right" | "lpad" | "rpad" | "repeat" | "reverse" | "string_agg" | "to_char" | "concat" | "concat_ws" | "split_part" | "md5" => Some(Text),
        "now" => Some(Zoned),
        "localtimestamp" => Some(DateTime),
        "curdate" => Some(Date),
        "date_trunc" => a.get(1).cloned().flatten(),
        "bool_and" | "bool_or" => Some(Bool),
        _ => None,
    }
}

/// Condición suelta: ahí NULL y falso son lo mismo, y MySQL escribe `(x) is false` por NOT x.
fn top(x: X) -> X {
    match x {
        X::Logic(a, l) => logic(a, l.into_iter().map(top).collect()),
        X::Is(x, What::True) if truth(&x) => top(*x),
        X::Is(x, What::False) if truth(&x) => top(neg(*x)),
        x => x,
    }
}

/// Lo contrario de una condición, metiendo el NOT hasta dentro. Con NULL da lo mismo que NOT.
fn neg(x: X) -> X {
    match x {
        X::Not(y) if truth(&y) => *y,
        X::Bool(v) => X::Bool(!v),
        X::Logic(a, l) => logic(!a, l.into_iter().map(neg).collect()),
        X::Bin(o, a, c) if CMP[..6].contains(&o.as_str()) => X::Bin(match o.as_str() { "=" => "<>", "<>" => "=", "<" => ">=", ">=" => "<", ">" => "<=", _ => ">" }.into(), a, c),
        x => not(x),
    }
}

/// Cambia `OVER w` por la ventana que se llama así.
fn named(x: &X, l: &[(String, Over)]) -> R {
    let f = |x: &X| named(x, l);
    let v = |x: &[X]| x.iter().map(f).collect::<Res<Vec<_>>>();
    let one = |x: &X| f(x).map(b);
    Ok(match x {
        X::Call(c) => {
            let mut c = (**c).clone();
            c.args = v(&c.args)?;
            if let Some(o) = c.over.as_mut().filter(|o| !o.name.is_empty()) {
                *o = l.iter().find(|w| w.0.eq_ignore_ascii_case(&o.name)).map(|w| w.1.clone()).ok_or("usa una ventana que no existe")?;
            }
            X::Call(Box::new(c))
        }
        X::Neg(a) => X::Neg(one(a)?),
        X::Not(a) => X::Not(one(a)?),
        X::Is(a, w) => X::Is(one(a)?, *w),
        X::Cast(a, t) => X::Cast(one(a)?, t.clone()),
        X::Logic(a, l) => X::Logic(*a, v(l)?),
        X::Concat(l) => X::Concat(v(l)?),
        X::Bin(o, a, c) => X::Bin(o.clone(), one(a)?, one(c)?),
        X::Between(a, c, d) => X::Between(one(a)?, one(c)?, one(d)?),
        X::In(a, l) => X::In(one(a)?, v(l)?),
        X::Case(a, l, o) => {
            let l = l.iter().map(|(a, c)| Ok((f(a)?, f(c)?))).collect::<Res<_>>()?;
            X::Case(a.as_ref().map(|x| one(x)).transpose()?, l, o.as_ref().map(|x| one(x)).transpose()?)
        }
        x => x.clone(),
    })
}

// ---------------------------------------------------------------- expresiones

const ZERO: &str = "Una división entre cero da un error en un motor y NULL en el otro.";
const HALF: &str = "Los números en coma flotante (y todos los decimales en SQLite) se redondean distinto cuando el valor queda justo a la mitad, como 0.125.";
const JSON: &str = "lee datos JSON, y cada motor los devuelve de otra forma";

impl Tr<'_> {
    fn many(&mut self, l: &[X]) -> Res<Vec<E>> {
        l.iter().map(|x| self.x(x)).collect()
    }

    fn x(&mut self, x: &X) -> Res<E> {
        let from = self.from;
        Ok(match x {
            X::Null => e(X::Null, None, None),
            X::Bool(v) => E { nn: true, ..if self.to == Postgres || self.same { yes(X::Bool(*v)) } else { yes(X::Num(u8::from(*v).to_string())) } },
            X::Num(v) => {
                let s = number(from, v);
                let float = from == Sqlite && is_float(&s) && !self.same;
                let x = match self.to {
                    // Con coma, SQLite calcula en coma flotante y los demás con decimales exactos
                    Postgres if float => cast(x.clone(), "double precision"),
                    Mysql if float && !v.contains(['e', 'E']) => X::Num(format!("{v}e0")),
                    _ if self.same && v.contains(['e', 'E']) => X::Num(v.parse::<f64>().map(|f| format!("{f:e}")).unwrap_or(v.clone())),
                    _ => x.clone(),
                };
                let t = if float { Some(Kind::Double) } else { number(self.to, v) };
                E { nn: true, ..e(x, s, t) }
            }
            X::Str(v) => E { nn: true, lit: Some(v.clone()), ..e(x.clone(), Some(Kind::Text), Some(Kind::Text)) },
            X::Hex(_) => E { nn: true, ..e(x.clone(), Some(Kind::Bytes), Some(Kind::Bytes)) },
            X::Var(v) => {
                if !self.c.vars.iter().any(|x| x.name.eq_ignore_ascii_case(v)) {
                    return Err(format!("usa la variable {v}"));
                }
                self.find(std::slice::from_ref(v))?
            }
            X::Raw(_) | X::Col(..) => return Err("ya estaba traducida".into()),
            X::Path(p) => self.find(p)?,
            X::Neg(a) => {
                let v = self.x(a)?;
                let x = if self.same { v.x.clone() } else { self.num(&v, "cambia el signo")? };
                E { x: X::Neg(b(x)), ..v }
            }
            X::Not(a) => {
                let v = self.x(a)?;
                let nn = v.nn;
                let x = self.cond(v)?;
                let x = match (self.same, truth(&x)) {
                    (true, true) => neg(x),
                    (true, false) if self.to == Mysql => bin("=", x, n(0)),
                    _ => not(x),
                };
                E { nn, ..yes(x) }
            }
            X::Logic(and, l) => {
                let l = self.many(l)?;
                let nn = l.iter().all(|v| v.nn);
                E { nn, ..yes(logic(*and, l.into_iter().map(|v| self.cond(v)).collect::<Res<_>>()?)) }
            }
            X::Is(a, w) => {
                let v = self.x(a)?;
                let x = if *w == What::Null { v.x } else { self.cond(v)? };
                E { nn: true, ..yes(X::Is(b(x), *w)) }
            }
            X::Like(k, a, p, esc) => self.like(k, a, p, esc)?,
            X::Between(a, l, h) => {
                let (v, l, h) = (self.x(a)?, self.x(l)?, self.x(h)?);
                let nn = v.nn && l.nn && h.nn;
                let (l, h) = (self.compare(">=", v.clone(), l)?, self.compare("<=", v, h)?);
                // Si los dos lados quedaron igual se vuelve a escribir como BETWEEN
                let x = match (l.x, h.x) {
                    (X::Bin(_, a, l), X::Bin(_, c, h)) if a == c && !self.same => X::Between(a, l, h),
                    (l, h) => logic(true, vec![l, h]),
                };
                E { nn, ..yes(x) }
            }
            X::In(a, l) => {
                let v = self.x(a)?;
                let mut l = self.many(l)?;
                if self.same && l.len() == 1 {
                    return self.compare("=", v, l.remove(0));
                }
                let nn = v.nn && l.iter().all(|v| v.nn);
                if self.same {
                    let mut l: Vec<X> = self.even([vec![v], l].concat()).into_iter().map(|v| v.x).collect();
                    return Ok(E { nn, ..yes(X::In(b(l.remove(0)), l)) });
                }
                let mut of = v.x.clone();
                let mut out = vec![];
                for (i, r) in l.into_iter().enumerate() {
                    let (mut l, mut r) = (v.clone(), r);
                    self.pair("=", &mut l, &mut r)?;
                    if i > 0 && l.x != of {
                        return Err("usa IN con valores de tipos distintos".into());
                    }
                    of = l.x;
                    out.push(r.x);
                }
                E { nn, ..yes(X::In(b(of), out)) }
            }
            X::InQ(a, q) => {
                let mut v = self.x(a)?;
                let (q, cols) = self.query(q, None, true, None)?;
                let [c] = &cols[..] else { return Err("usa IN con una consulta de varias columnas".into()) };
                let mut r = self.column(c, None);
                if !self.same {
                    let was = r.x.clone();
                    if self.to == Postgres && cl(&v.t) != cl(&r.t) && cl(&r.t) == C::Bool {
                        return Err("compara con IN un número y un verdadero/falso".into());
                    }
                    self.pair("=", &mut v, &mut r)?;
                    if r.x != was {
                        return Err("usa IN con una consulta que devuelve otro tipo de dato".into());
                    }
                }
                yes(X::InQ(b(v.x), Box::new(q)))
            }
            X::Exists(q) => {
                let mut q = (**q).clone();
                if let Body::Select(s) = &mut q.body {
                    // Da igual qué columnas lea
                    if s.group.is_empty() && s.having.is_none() && !s.distinct && !s.items.iter().any(|i| has_agg(&i.x)) {
                        s.items = vec![Item { x: n(1), alias: None, text: "1".into() }];
                        if q.limit.is_none() {
                            q.order.clear();
                        }
                    }
                }
                E { nn: true, ..yes(X::Exists(Box::new(self.query(&q, None, true, None)?.0))) }
            }
            X::Sub(q) => {
                let (q, cols) = self.query(q, None, true, None)?;
                let [c] = &cols[..] else { return Err("usa como valor una consulta de varias columnas".into()) };
                E { nn: false, x: X::Sub(Box::new(q)), ..self.column(c, None) }
            }
            X::Case(of, l, other) => self.case(of, l, other)?,
            X::Cast(a, t) => self.cast(a, t)?,
            X::Concat(l) => {
                let l = self.many(l)?;
                let nn = l.iter().all(|v| v.nn);
                let (ci, tci) = (l.iter().any(|v| v.ci), l.iter().any(|v| v.tci));
                let x = if self.same { l.into_iter().map(|v| v.x).collect() } else { l.iter().map(|v| self.text(v)).collect::<Res<_>>()? };
                let t = Some(Kind::Text);
                E { nn, ci, tci, ..e(concat(x), t.clone(), t) }
            }
            X::Interval(a, u) if self.same => {
                let x = self.x(a)?.x;
                e(X::Interval(b(x), u.clone()), Some(Kind::Interval), Some(Kind::Interval))
            }
            X::Interval(..) => return Err("usa INTERVAL fuera de una suma o resta de fechas".into()),
            X::Zone(a, z) => match (&**a, &**z) {
                (a, z) if self.same => {
                    let (a, z) = (self.x(a)?, self.x(z)?);
                    e(X::Zone(b(a.x), b(z.x)), None, None)
                }
                (X::Call(c), X::Str(z)) if c.name == "now" && z.eq_ignore_ascii_case("utc") => {
                    let x = if self.to == Mysql { call("utc_timestamp", vec![n(6)]) } else { call("strftime", vec![s("%Y-%m-%d %H:%M:%f"), s("now")]) };
                    E { nn: true, frac: None, ..e(x, Some(Kind::DateTime), Some(Kind::DateTime)) }
                }
                _ => return Err("cambia de zona horaria con AT TIME ZONE".into()),
            },
            X::Bin(o, a, c) => self.bin(o, a, c)?,
            X::Call(c) => {
                let v = if self.same { self.keep(c)? } else { self.func(c)? };
                if c.over.is_some() && v.nn && !matches!(c.name.as_str(), "count" | "row_number" | "rank" | "dense_rank" | "ntile") { E { nn: false, ..v } } else { v }
            }
        })
    }

    fn like(&mut self, k: &str, a: &X, p: &X, esc: &Option<String>) -> Res<E> {
        let (v, p) = (self.x(a)?, self.x(p)?);
        let nn = v.nn && p.nn;
        self.padded(&v, k)?;
        if self.same {
            return Ok(E { nn, ..yes(X::Like(k.into(), b(v.x), b(p.x), esc.clone())) });
        }
        let ci = match (self.from, k) { (Mysql, _) => v.ci || cl(&v.s) != C::Text, (Postgres, k) => k == "ILIKE", (Sqlite, k) => k == "LIKE" };
        let Some(pat) = &p.lit else {
            if self.from == Sqlite || esc.is_some() || k == "GLOB" {
                return Err(format!("usa {k} con un patrón que no está escrito en la consulta"));
            }
            let (x, y) = (self.text(&v)?, self.text(&p)?);
            return Ok(E { nn, ..yes(self.pattern(ci, &v, x, y, (self.to == Sqlite).then(|| "\\".into()))) });
        };
        // Patrón por piezas: % (Some(true)), _ (Some(false)) o una letra
        let mut l: Vec<Result<char, bool>> = vec![];
        let esc = match (esc, self.from) { (Some(c), _) if c.chars().count() == 1 => c.chars().next(), (None, Sqlite) => None, (None, _) => Some('\\'), _ => return Err("usa un ESCAPE que no es una sola letra".into()) };
        let mut it = pat.chars();
        while let Some(c) = it.next() {
            l.push(match c {
                '*' if k == "GLOB" => Err(true),
                '?' if k == "GLOB" => Err(false),
                '[' if k == "GLOB" => return Err("usa GLOB con corchetes".into()),
                c if k == "GLOB" => Ok(c),
                c if Some(c) == esc => Ok(it.next().ok_or("usa un LIKE que acaba en su carácter de escape")?),
                '%' => Err(true),
                '_' => Err(false),
                c => Ok(c),
            });
        }
        let x = self.text(&v)?;
        if self.to == Sqlite && !ci {
            let pat = l.iter().map(|c| match c { Err(true) => "*".into(), Err(false) => "?".into(), Ok(c @ ('*' | '?' | '[')) => format!("[{c}]"), Ok(c) => c.to_string() }).collect::<String>();
            return Ok(E { nn, ..yes(X::Like("GLOB".into(), b(x), b(X::Str(pat)), None)) });
        }
        let special = |c: &char| matches!(c, '%' | '_' | '\\');
        let esc = self.to == Sqlite && l.iter().any(|c| matches!(c, Ok(c) if special(c)));
        let pat = l.iter().map(|c| match c { Err(true) => "%".into(), Err(false) => "_".into(), Ok(c) if special(c) && (esc || self.to != Sqlite) => format!("\\{c}"), Ok(c) => c.to_string() }).collect::<String>();
        Ok(E { nn, ..yes(self.pattern(ci, &v, x, X::Str(pat), esc.then(|| "\\".into()))) })
    }

    /// Texto de un valor dentro de CONCAT: PostgreSQL escribe ahí «t» y «f», y no quita el relleno de un CHAR.
    fn plain(&mut self, v: &E) -> R {
        self.padded(v, "CONCAT")?;
        if self.from == Postgres && cl(&v.s) == C::Bool {
            return Ok(X::Case(None, vec![(v.x.clone(), s("t")), (not(v.x.clone()), s("f"))], None));
        }
        self.text(v)
    }

    /// En PostgreSQL, los espacios de relleno de un CHAR cuentan solo para algunas funciones.
    fn padded(&self, v: &E, what: &str) -> Res<()> {
        if !self.same && self.from == Postgres && matches!(v.s, Some(Kind::Char(_))) { Err(format!("usa {what} con un CHAR, que PostgreSQL rellena con espacios")) } else { Ok(()) }
    }

    fn pattern(&mut self, ci: bool, v: &E, x: X, p: X, esc: Option<String>) -> X {
        let tci = match self.to { Mysql => v.tci || cl(&v.s) != C::Text, Postgres => ci, Sqlite => true };
        if ci != tci {
            self.note(CASE);
        } else if ci {
            self.note("LIKE sin distinguir mayúsculas trata los acentos de otra forma en cada motor.");
        }
        X::Like(if self.to == Postgres && ci { "ILIKE" } else { "LIKE" }.into(), b(x), b(p), esc)
    }

    fn case(&mut self, of: &Option<Box<X>>, l: &[(X, X)], other: &Option<Box<X>>) -> Res<E> {
        let of = of.as_ref().map(|x| self.x(x)).transpose()?;
        let (mut conds, mut vals) = (vec![], vec![]);
        let mut left = of.as_ref().map(|v| v.x.clone());
        for (c, v) in l {
            let c = self.x(c)?;
            conds.push(match &of {
                Some(o) => {
                    let (mut o, mut c) = (o.clone(), c);
                    let was = o.x.clone();
                    self.pair("=", &mut o, &mut c)?;
                    if o.x != was && !self.same {
                        if conds.is_empty() || left.as_ref() == Some(&o.x) {
                            left = Some(o.x);
                        } else {
                            return Err("usa CASE con valores de tipos distintos".into());
                        }
                    }
                    c.x
                }
                None => {
                    let x = self.cond(c)?;
                    if self.same { top(x) } else { x }
                }
            });
            vals.push(self.x(v)?);
        }
        let last = other.as_ref().map(|x| self.x(x)).transpose()?.filter(|v| v.x != X::Null);
        let some = last.is_some();
        vals.extend(last);
        let nn = some && vals.iter().all(|v| v.nn);
        let (mut vals, t) = self.unify(vals, "un CASE o IF")?;
        let other = if some { vals.pop().map(b) } else { None };
        Ok(E { nn, x: X::Case(left.map(b), conds.into_iter().zip(vals).collect(), other), ..t })
    }

    fn cast(&mut self, a: &X, ty: &str) -> Res<E> {
        if let (Sqlite, false, "integer" | "int", X::Call(c)) = (self.from, self.same, ty, a) {
            // Así se saca el año en SQLite
            if let (true, Some(X::Str(f))) = (c.name == "strftime" && c.args.len() > 1, c.args.first()) {
                let f = match f.as_str() { "%Y" => "year", "%m" => "month", "%d" => "day", "%H" => "hour", "%M" => "minute", "%S" => "second", "%j" => "doy", "%w" => "dow", _ => return Err(format!("convierte en número una fecha escrita como «{f}»")) };
                let v = self.lite_date(&c.args[1..])?;
                return self.part(f, v);
            }
        }
        let to = Some(if ty == "signed" { Kind::Int(8) } else { translate::parse(self.from, ty, &self.c.enums.0) });
        let v = self.x(a)?;
        if self.same {
            let text = |k: &Option<Kind>| cl(k) == C::Text;
            // PostgreSQL enseña sus propias conversiones entre textos
            let free = text(&to) && !ty.contains('(') && (v.lit.is_some() || text(&v.t) && !matches!(v.t, Some(Kind::Enum(_))));
            if v.x == X::Null || free && self.to == Postgres {
                return Ok(v);
            }
            let k = to.filter(|k| *k != Kind::Other);
            return Ok(E { nn: v.nn, ..e(cast(v.x, ty), k.clone(), k) });
        }
        if ty == "interval" {
            return Err("usa un intervalo fuera de una suma o resta de fechas".into());
        }
        if ty.ends_with("[]") {
            return Err("usa listas (arrays)".into());
        }
        self.solid(&v)?;
        let dates = |k: &Kind| Some(k.clone());
        let what = || format!("convierte {} a {}", word(cl(&v.s)), ty.to_uppercase());
        let (a, c) = (cl(&v.s), cl(&to));
        let size = match &to { Some(Kind::Char(n) | Kind::Var(n)) if ty.contains('(') => Some(*n), _ => None };
        let x = v.x.clone();
        Ok(match (a, c) {
            (C::Nil, _) => v,
            (C::Text, C::Text) if matches!(to, Some(Kind::Enum(_))) => v,
            // «character(5)» de PostgreSQL rellena con espacios
            (_, C::Text) if self.from == Postgres && ty.starts_with("character(") => return Err(what()),
            (_, C::Text) => {
                let x = self.text(&v)?;
                let x = match size {
                    Some(k) if self.to == Sqlite => call("substr", vec![x, n(1), n(k.into())]),
                    Some(k) if self.to == Mysql => cast(x, &format!("char({k})")),
                    Some(k) => cast(x, &format!("character varying({k})")),
                    None => x,
                };
                let lit = v.lit.clone().filter(|_| size.is_none() && a == C::Text);
                E { x, s: Some(Kind::Text), t: Some(Kind::Text), lit, div: false, ..v }
            }
            (C::Num | C::Bool, C::Bool) => {
                let x = self.cond(v.clone())?;
                E { x, s: Some(Kind::Bool), t: Some(Kind::Bool), ..v }
            }
            (C::Num | C::Bool, C::Num) => {
                let x = self.num(&v, "opera")?;
                let to = to.unwrap();
                let t = if cl(&v.t) == C::Bool { Some(Kind::Int(4)) } else { v.t.clone() };
                match to {
                    Kind::Int(_) if is_int(&v.s) => E { x, s: Some(to), t, ..v },
                    Kind::Int(_) if self.from == Sqlite && !is_int(&v.s) => {
                        // SQLite corta los decimales; los demás redondean
                        let x = if self.to == Mysql { cast(call("truncate", vec![x, n(0)]), "signed") } else { cast(call("trunc", vec![x]), "bigint") };
                        E { x, s: Some(Kind::Int(8)), t: Some(Kind::Int(8)), div: false, ..v }
                    }
                    Kind::Int(_) if is_dec(&v.s) => {
                        let x = match self.to { Mysql => cast(x, "signed"), Postgres => cast(x, "bigint"), Sqlite => cast(call("round", vec![x]), "integer") };
                        E { x, s: Some(Kind::Int(8)), t: Some(Kind::Int(8)), div: false, ..v }
                    }
                    // Sin esto, SQLite dividiría enteros
                    Kind::Dec(None) if self.from == Postgres && self.to == Sqlite && is_int(&t) => {
                        self.note(FLOAT);
                        E { x: cast(x, "real"), s: Some(Kind::Dec(None)), t: Some(Kind::Double), ..v }
                    }
                    Kind::Dec(None) if self.from == Postgres && !is_float(&v.s) => E { x, s: Some(Kind::Dec(None)), t: if self.to == Sqlite { t } else { Some(Kind::Dec(None)) }, ..v },
                    Kind::Dec(Some((p, k))) if self.from != Sqlite => {
                        let x = match self.to { Mysql => cast(x, &format!("decimal({p},{k})")), Postgres => cast(x, &format!("numeric({p},{k})")), Sqlite => { self.note(FLOAT); call("round", vec![x, n(k.into())]) } };
                        E { x, s: Some(to.clone()), t: if self.to == Sqlite { Some(Kind::Double) } else { Some(to) }, div: false, ..v }
                    }
                    Kind::Double => {
                        let x = cast(x, match self.to { Mysql => "double", Postgres => "double precision", Sqlite => "real" });
                        E { x, s: Some(Kind::Double), t: Some(Kind::Double), div: false, ..v }
                    }
                    _ => return Err(what()),
                }
            }
            (C::Text, C::Num) if self.from == Postgres && v.lit.is_none() && matches!(to, Some(Kind::Int(_))) => {
                E { x: cast(x, if self.to == Mysql { "signed" } else { "integer" }), s: to, t: Some(Kind::Int(8)), ..v }
            }
            (C::Text, C::Date | C::Moment | C::Zoned | C::Time) if v.lit.is_some() && self.from != Sqlite => {
                let lit = v.lit.clone().unwrap();
                let like = E { frac: if self.from == Mysql { Some(0) } else { None }, ..e(X::Null, to.clone(), to.clone()) };
                let whole = if c == C::Date { lit.get(..10).unwrap_or(&lit).to_string() } else { lit.clone() };
                let x = self.date_lit(&whole, &like, ">=")?;
                E { nn: true, frac: like.frac, lit: Some(whole), ..e(x, to.clone(), to) }
            }
            (C::Date, C::Date) => v,
            (C::Moment | C::Zoned, C::Date) if self.from != Sqlite => {
                let x = self.day(&v);
                E { x, s: dates(&Kind::Date), t: dates(&Kind::Date), ..v }
            }
            (C::Date, C::Moment | C::Zoned) if self.from != Sqlite => {
                if c == C::Zoned {
                    self.note(TZ);
                }
                let x = self.moment(&v);
                E { x, s: to, t: dates(&Kind::DateTime), frac: Some(0), lit: None, ..v }
            }
            (C::Moment, C::Moment) if self.from == Postgres && !ty.contains('(') => v,
            _ => return Err(what()),
        })
    }

    /// La fecha, sin la hora.
    fn day(&mut self, v: &E) -> X {
        if cl(&v.s) == C::Zoned {
            self.note(TZ);
        }
        match (cl(&v.t), self.to) {
            (C::Date, _) => v.x.clone(),
            (_, Sqlite) => call("date", vec![v.x.clone()]),
            _ => cast(v.x.clone(), "date"),
        }
    }
    /// La fecha a las 00:00:00.
    fn moment(&self, v: &E) -> X {
        match (cl(&v.t), self.to) {
            (C::Date, Mysql) => cast(v.x.clone(), "datetime"),
            (C::Date, Postgres) => cast(v.x.clone(), "timestamp"),
            (C::Date, Sqlite) => call("datetime", vec![v.x.clone()]),
            _ => v.x.clone(),
        }
    }

    /// Divisor que da NULL en vez de un error si es cero.
    fn nonzero(&mut self, x: X) -> X {
        if self.same || matches!(&x, X::Num(v) if v.parse::<f64>().is_ok_and(|f| f != 0.0)) {
            return x;
        }
        // Dentro de un programa, MySQL da un error si el resultado se guarda, y PostgreSQL siempre
        match (self.from, self.to, self.store) {
            (Postgres, Mysql, Some(true)) | (Mysql, Postgres, Some(true)) => return x,
            (Postgres, _, Some(_)) | (Mysql, Sqlite, Some(true)) => self.note(ZERO),
            _ => {}
        }
        if self.from != Postgres && (self.to == Postgres || self.store == Some(true) && self.to == Mysql) { call("nullif", vec![x, n(0)]) } else { x }
    }

    fn bin(&mut self, o: &str, a: &X, c: &X) -> Res<E> {
        if CMP.contains(&o) {
            let (l, r) = (self.x(a)?, self.x(c)?);
            return self.compare(o, l, r);
        }
        if o == "XOR" {
            let (l, r) = (self.x(a)?, self.x(c)?);
            let (l, r) = (self.cond(l)?, self.cond(r)?);
            // Fuera de MySQL se comparan dos condiciones
            let strict = |x: X| if self.to == Sqlite && !truth(&x) { bin("<>", x, n(0)) } else { x };
            return Ok(yes(if self.to == Mysql { bin("XOR", l, r) } else { bin("<>", strict(l), strict(r)) }));
        }
        if !self.same && matches!(o, "+" | "-") {
            if let Some(l) = steps(c) {
                let v = self.x(a)?;
                return self.shift(v, if o == "-" { -1 } else { 1 }, l);
            }
            if let (Some(l), "+") = (steps(a), o) {
                let v = self.x(c)?;
                return self.shift(v, 1, l);
            }
        }
        let (l, r) = (self.x(a)?, self.x(c)?);
        if self.same {
            let mut v = self.even(vec![l, r]);
            let (r, l) = (v.pop().unwrap(), v.pop().unwrap());
            let t = if cl(&l.t) == C::Num && cl(&r.t) == C::Num { wide(&l.t, &r.t) } else if cl(&r.t) == C::Num { l.t.clone() } else { None };
            return Ok(e(bin(o, l.x, r.x), t.clone(), t));
        }
        // Fecha ± días y fecha − fecha, de PostgreSQL
        if self.from == Postgres && cl(&l.s) == C::Date {
            if is_int(&r.s) && matches!(o, "+" | "-") {
                return self.shift_by(l, if o == "-" { -1 } else { 1 }, vec![(r, "day".into())], true);
            }
            if o == "-" && cl(&r.s) == C::Date {
                return self.days(l, r);
            }
        }
        let dated = |v: &E| matches!(cl(&v.s), C::Date | C::Moment | C::Zoned | C::Time | C::Other);
        if dated(&l) || dated(&r) {
            return Err(format!("calcula {} {o} {}", word(cl(&l.s)), word(cl(&r.s))));
        }
        self.arith(o, l, r)
    }

    fn arith(&mut self, o: &str, l: E, r: E) -> Res<E> {
        let (x, y) = (self.num(&l, "hace cuentas")?, self.num(&r, "hace cuentas")?);
        let flat = |k: &Option<Kind>| if cl(k) == C::Bool { Some(Kind::Int(4)) } else { k.clone() };
        let (ls, rs, lt, rt) = (flat(&l.s), flat(&r.s), flat(&l.t), flat(&r.t));
        let ints = is_int(&ls) && is_int(&rs);
        let float = is_float(&ls) || is_float(&rs);
        // SUM de enteros es DECIMAL sin decimales en MySQL
        let whole = |k: &Option<Kind>| is_int(k) || self.to == Mysql && matches!(k, Some(Kind::Dec(Some((_, 0)))));
        if ints != (whole(&lt) && whole(&rt)) && self.from != Mysql {
            return Err("hace cuentas con números que en el destino tienen otro tipo".into());
        }
        let div = l.div || r.div;
        let nn = l.nn && r.nn;
        if self.to == Sqlite && !ints && !float {
            self.note(FLOAT);
        }
        let done = |x: X, s: Option<Kind>, t: Option<Kind>, div: bool, nn: bool| Ok(E { div, nn, ..e(x, s, t) });
        match o {
            "+" | "-" | "*" => {
                let s = match (scale(&ls), scale(&rs)) {
                    (Some(a), Some(c)) if !ints && o == "*" => Some(Kind::Dec(Some((65, (a + c).min(30))))),
                    _ => wide(&ls, &rs),
                };
                // MySQL y SQLite multiplican enteros en 64 bits
                let big = o == "*" && self.to == Postgres && ints && literal(&x).is_none() && literal(&y).is_none() && !matches!(lt, Some(Kind::Int(8)));
                let x = if big { cast(x, "bigint") } else { x };
                let t = if big { Some(Kind::Int(8)) } else { wide(&lt, &rt) };
                done(bin(o, x, y), s, t, div, nn)
            }
            "%" => {
                if self.to == Sqlite && !ints || self.from == Sqlite && !ints || float {
                    return Err("calcula el resto (%) de números con decimales".into());
                }
                let y = self.nonzero(y);
                done(bin("%", x, y), wide(&ls, &rs), wide(&lt, &rt), div, false)
            }
            "DIV" if !ints => Err("usa DIV con números con decimales".into()),
            "DIV" | "/" if ints && (o == "DIV" || self.from != Mysql) => {
                // Entre enteros, sin decimales
                let y = self.nonzero(y);
                done(bin(if self.to == Mysql { "DIV" } else { "/" }, x, y), wide(&ls, &rs), wide(&lt, &rt), false, false)
            }
            "/" => {
                if self.from == Sqlite && !float {
                    return Err("divide un número con decimales, que SQLite puede guardar como entero".into());
                }
                let y = self.nonzero(y);
                let s = if float { Some(Kind::Double) } else { scale(&ls).filter(|_| self.from == Mysql).map(|k| Kind::Dec(Some((65, (k + 4).min(30))))).or(Some(Kind::Dec(None))) };
                if self.from == Mysql && !float && scale(&s).is_none() {
                    return Err("divide un número cuyos decimales no se conocen".into());
                }
                let (x, t) = match self.to {
                    Postgres if is_int(&lt) && is_int(&rt) => (cast(x, "numeric"), Some(Kind::Dec(None))),
                    Sqlite if !float || is_int(&lt) => (cast(x, "real"), Some(Kind::Double)),
                    // MySQL solo añade cuatro decimales a los del dividendo
                    Mysql if !float => {
                        self.note("MySQL da las divisiones con menos decimales que PostgreSQL: pueden variar las últimas cifras.");
                        (cast(x, "decimal(65,16)"), Some(Kind::Dec(None)))
                    }
                    _ => (x, wide(&lt, &rt)),
                };
                if (l.div || r.div) && !float {
                    self.note("Una división dentro de otra puede variar en las últimas cifras.");
                }
                done(bin("/", x, y), s, t, !float, false)
            }
            _ => Err(format!("usa el operador {o}")),
        }
    }

    // ------------------------------------------------ fechas

    fn dated(&mut self, v: E, what: &str) -> Res<E> {
        let v = match (&v.lit, cl(&v.s)) {
            (Some(l), C::Text) => {
                let l = l.clone();
                let k = if l.len() == 10 { Kind::Date } else { Kind::DateTime };
                let like = E { frac: Some(0), ..e(X::Null, Some(k.clone()), Some(k)) };
                let x = self.date_lit(&l, &like, ">=")?;
                E { x, ..like }
            }
            _ => v,
        };
        self.solid(&v)?;
        match cl(&v.s) {
            C::Zoned => self.note(if self.to == Sqlite { "SQLite calcula en UTC las partes de una fecha con zona horaria." } else { TZ }),
            C::Date | C::Moment => {}
            c => return Err(format!("usa {what} con {}", word(c))),
        }
        Ok(v)
    }

    fn shift(&mut self, v: E, sign: i64, l: Vec<(X, String)>) -> Res<E> {
        let l = l.into_iter().map(|(x, u)| Ok((self.x(&x)?, u))).collect::<Res<Vec<_>>>()?;
        self.shift_by(v, sign, l, self.from == Mysql)
    }

    /// Suma a una fecha cantidades de tiempo. `keep`: una fecha sin hora lo sigue siendo si se le suman días.
    fn shift_by(&mut self, v: E, sign: i64, l: Vec<(E, String)>, keep: bool) -> Res<E> {
        let v = self.dated(v, "una suma de tiempo")?;
        let long = l.iter().all(|x| iv_unit(&x.1).is_some_and(|u| u.0 < 2));
        let date = cl(&v.s) == C::Date;
        let stay = date && keep && long;
        let mut x = if date && !stay { self.moment(&v) } else { v.x.clone() };
        for (q, unit) in l {
            let (part, k) = iv_unit(&unit).ok_or_else(|| format!("suma un intervalo de tipo {}", unit.to_uppercase()))?;
            let nq = self.num(&q, "suma tiempo")?;
            if !is_int(&q.s) && !matches!(&nq, X::Num(v) if v.parse::<i64>().is_ok()) {
                return Err("suma a una fecha una cantidad con decimales".into());
            }
            let fixed = literal(&nq).map(|n| n * sign);
            let op = |neg: bool| if neg { "-" } else { "+" };
            x = match self.to {
                Mysql => match fixed {
                    Some(f) => bin(op(f < 0), x, X::Interval(b(n(f.abs())), unit)),
                    None => bin(op(sign < 0), x, X::Interval(b(nq), unit)),
                },
                Postgres if stay && part == 1 => match fixed {
                    Some(f) => bin(op(f < 0), x, n(f.abs() * k)),
                    None if k == 1 => bin(op(sign < 0), x, nq),
                    None => bin(op(sign < 0), x, bin("*", nq, n(k))),
                },
                Postgres => {
                    let iv = |n: i64| {
                        let mut l = [0; 3];
                        l[part] = n * k;
                        cast(X::Str(iv_text(&l)), "interval")
                    };
                    let y = match fixed {
                        Some(f) => bin(op(f < 0), x, iv(f.abs())),
                        None => bin(op(sign < 0), x, bin("*", cast(nq, "double precision"), iv(1))),
                    };
                    if stay { cast(y, "date") } else { y }
                }
                Sqlite => {
                    let unit = ["months", "days", "seconds"][part];
                    let step = match fixed {
                        Some(f) => X::Str(format!("{}{} {unit}", if f < 0 { "" } else { "+" }, f * k)),
                        None => {
                            let q = if k == 1 { nq } else { bin("*", nq, n(k)) };
                            concat(vec![if sign < 0 { X::Neg(b(q)) } else { q }, X::Str(format!(" {unit}"))])
                        }
                    };
                    let mut a = vec![x, step];
                    if part == 0 {
                        // Sin esto, el 31 de enero más un mes sería el 2 de marzo
                        a.push(s("floor"));
                    }
                    if cl(&v.s) == C::Zoned {
                        a.insert(0, s("%Y-%m-%d %H:%M:%f+00:00"));
                        call("strftime", a)
                    } else {
                        if cl(&v.s) == C::Moment && v.frac != Some(0) {
                            self.note("SQLite pierde los decimales de segundo al sumar tiempo a una fecha.");
                        }
                        call(if stay { "date" } else { "datetime" }, a)
                    }
                }
            };
        }
        let k = if stay { Kind::Date } else if cl(&v.s) == C::Zoned { Kind::Zoned } else { Kind::DateTime };
        let t = if stay { Kind::Date } else if cl(&v.t) == C::Zoned { Kind::Zoned } else { Kind::DateTime };
        Ok(E { frac: if self.to == Sqlite { Some(0) } else { v.frac }, ..e(x, Some(k), Some(t)) })
    }

    /// Días entre dos fechas.
    fn days(&mut self, l: E, r: E) -> Res<E> {
        let (l, r) = (self.dated(l, "una resta de fechas")?, self.dated(r, "una resta de fechas")?);
        let (x, y) = (self.day(&l), self.day(&r));
        Ok(int(match self.to {
            Mysql => call("datediff", vec![x, y]),
            Postgres => bin("-", x, y),
            Sqlite => cast(bin("-", call("julianday", vec![x]), call("julianday", vec![y])), "integer"),
        }))
    }

    /// Parte de una fecha como número entero. `dow` cuenta desde el domingo (0) e `isodow` desde el lunes (1).
    fn part(&mut self, f: &str, v: E) -> Res<E> {
        let v = self.dated(v, "una parte de la fecha")?;
        if cl(&v.s) == C::Date && matches!(f, "hour" | "minute" | "second") {
            return Err("lee la hora de una fecha que no la tiene".into());
        }
        let x = v.x.clone();
        let lite = |f: &str| cast(call("strftime", vec![s(f), x.clone()]), "integer");
        let my = |f: &str| call(f, vec![x.clone()]);
        let r = match self.to {
            Postgres => {
                let y = call("extract", vec![s(f), x]);
                cast(if f == "second" { call("floor", vec![y]) } else { y }, "integer")
            }
            Mysql => match f {
                "dow" => bin("-", my("dayofweek"), n(1)),
                "isodow" => bin("+", my("weekday"), n(1)),
                "doy" => my("dayofyear"),
                "week" => my("weekofyear"),
                f => my(f),
            },
            Sqlite => match f {
                "year" => lite("%Y"), "month" => lite("%m"), "day" => lite("%d"), "hour" => lite("%H"), "minute" => lite("%M"), "second" => lite("%S"),
                "doy" => lite("%j"), "dow" => lite("%w"), "week" => lite("%V"), "isodow" => lite("%u"),
                _ => bin("/", bin("+", lite("%m"), n(2)), n(3)),
            },
        };
        Ok(E { nn: v.nn && self.to != Sqlite, ..int(r) })
    }

    fn format(&mut self, v: E, l: &[(bool, char)]) -> Res<X> {
        let v = self.dated(v, "un formato de fecha")?;
        if cl(&v.s) == C::Date && self.to != Postgres && l.iter().any(|(k, c)| *k && "Hhkisp".contains(*c)) && self.from == Sqlite {
            return Err("escribe la hora de una fecha que no la tiene".into());
        }
        let f = X::Str(fmt_show(self.to, l)?);
        Ok(match self.to {
            Mysql => call("date_format", vec![v.x, f]),
            Postgres => call("to_char", vec![self.moment(&v), f]),
            Sqlite => call("strftime", vec![f, v.x]),
        })
    }

    /// Principio del año, mes, día, hora, minuto o segundo.
    fn trunc(&mut self, unit: &str, v: E) -> Res<E> {
        let v = self.dated(v, "DATE_TRUNC")?;
        let f = match unit {
            "year" => "Y-01-01 00:00:00", "month" => "Y-m-01 00:00:00", "day" => "Y-m-d 00:00:00", "hour" => "Y-m-d H:00:00", "minute" => "Y-m-d H:i:00", "second" => "Y-m-d H:i:s",
            _ => return Err(format!("usa DATE_TRUNC con «{unit}»")),
        };
        let l: Vec<_> = f.chars().map(|c| (c.is_ascii_alphabetic(), c)).collect();
        let x = match self.to {
            Postgres => call("date_trunc", vec![s(unit), self.moment(&v)]),
            _ => self.format(v.clone(), &l)?,
        };
        let x = if self.to == Mysql { cast(x, "datetime") } else { x };
        let s = if cl(&v.s) == C::Zoned { Kind::Zoned } else { Kind::DateTime };
        let t = if cl(&v.t) == C::Zoned && self.to == Postgres { Kind::Zoned } else { Kind::DateTime };
        Ok(e(x, Some(s), Some(t)))
    }

    /// `date`, `datetime` y `strftime` de SQLite, con sus modificadores.
    fn lite_date(&mut self, a: &[X]) -> Res<E> {
        let mut mods = vec![];
        for m in &a[1..] {
            match m {
                X::Str(m) => mods.push(m.trim().to_lowercase()),
                _ => return Err("cambia una fecha con un modificador que no está escrito en la consulta".into()),
            }
        }
        let now = matches!(&a[0], X::Str(v) if v.eq_ignore_ascii_case("now"));
        let mut v = if now {
            let local = mods.first().is_some_and(|m| m == "localtime");
            if local {
                mods.remove(0);
            }
            self.note(NOW);
            let x = match (self.to, local) {
                (Mysql, true) => call("now", vec![]),
                (Mysql, false) => call("utc_timestamp", vec![]),
                (_, true) => call("date_trunc", vec![s("second"), call("localtimestamp", vec![])]),
                (_, false) => call("date_trunc", vec![s("second"), X::Zone(b(call("now", vec![])), b(s("utc")))]),
            };
            E { nn: true, ..e(x, Some(Kind::DateTime), Some(Kind::DateTime)) }
        } else {
            let v = self.x(&a[0])?;
            if cl(&v.s) == C::Zoned {
                return Err("calcula con una fecha con zona horaria, que SQLite pasa a UTC".into());
            }
            self.dated(v, "una función de fecha")?
        };
        // Con el día 1, sumar meses nunca se pasa de mes
        let mut first = false;
        for (i, m) in mods.iter().enumerate() {
            if let Some(u) = m.strip_prefix("start of ") {
                first |= u != "day";
                v = self.trunc(u, v)?;
                continue;
            }
            let bad = || format!("cambia una fecha con «{m}»");
            let (k, u) = m.split_once(' ').ok_or_else(bad)?;
            let k: i64 = k.parse().map_err(|_| bad())?;
            let u = u.trim_end_matches('s');
            let (part, _) = iv_unit(u).filter(|_| u != "quarter" && u != "week").ok_or_else(bad)?;
            if part == 0 && !first && mods.get(i + 1).map(String::as_str) != Some("floor") {
                return Err("suma meses o años a una fecha, y SQLite se pasa al mes siguiente si ese día no existe".into());
            }
            first &= part == 0;
            v = self.shift_by(v, 1, vec![(int(n(k)), u.into())], true)?;
        }
        Ok(E { nn: now, ..v })
    }

    // ------------------------------------------------ funciones

    fn call_parts(&mut self, c: &Call) -> Res<(Vec<Ord>, Option<X>, Option<Over>)> {
        let mut order = vec![];
        for o in &c.order {
            let v = self.x(&o.x)?;
            order.extend(self.sorted(v, o, false)?);
        }
        let filter = c.filter.as_ref().map(|x| self.filter(x)).transpose()?;
        let over = match &c.over {
            None => None,
            Some(w) => {
                let mut o = Over { frame: w.frame.clone(), ..Default::default() };
                for x in &w.part {
                    let v = self.x(x)?;
                    if cl(&v.s) == C::Text && v.ci != v.tci {
                        self.note(CASE);
                    }
                    o.part.push(v.x);
                }
                for x in &w.order {
                    let v = self.x(&x.x)?;
                    o.order.extend(self.sorted(v, x, false)?);
                }
                Some(o)
            }
        };
        Ok((order, filter, over))
    }

    /// Mismo motor: la función se queda como está.
    fn keep(&mut self, c: &Call) -> Res<E> {
        let mut a = self.many(&c.args)?;
        // Los servidores quitan o ponen delante el esquema de las funciones del usuario
        if let Some((_, f)) = c.name.split_once('.').filter(|(d, _)| *d == "public" || *d == self.c.dbs.0) {
            return Ok(e(call(f, a.into_iter().map(|v| v.x).collect()), None, None));
        }
        if ["coalesce", "greatest", "least", "nullif"].contains(&c.name.as_str()) {
            a = self.even(a);
        } else if ["lag", "lead"].contains(&c.name.as_str()) && a.len() == 3 {
            let l = self.even(vec![a[0].clone(), a[2].clone()]);
            (a[0], a[2]) = (l[0].clone(), l[1].clone());
        }
        let (mut order, filter, over) = self.call_parts(c)?;
        if c.name == "string_agg" && c.distinct && order.len() == 1 && order[0].x == a[0].x && !order[0].desc {
            order.clear(); // con DISTINCT ya salen en ese orden
        }
        let t = if self.to == Postgres { result(&c.name, &a.iter().map(|v| v.t.clone()).collect::<Vec<_>>()) } else { None };
        Ok(e(X::Call(Box::new(Call { name: c.name.clone(), args: a.into_iter().map(|v| v.x).collect(), star: c.star, distinct: c.distinct, order, filter, over })), t.clone(), t))
    }

    fn func(&mut self, c: &Call) -> Res<E> {
        let k = c.args.len();
        let name = c.name.as_str();
        if let Some(v) = self.own_call(c)? {
            return Ok(v);
        }
        let to = match self.to { Mysql => "MySQL", Postgres => "PostgreSQL", Sqlite => "SQLite" };
        let what = || format!("usa {}(){}, que no se sabe escribir igual en {to}", c.name.trim_end_matches('*').to_uppercase(), if k == 0 { String::new() } else { format!(" con {k} valor{}", if k == 1 { "" } else { "es" }) });
        const WINDOW: [&str; 8] = ["row_number", "rank", "dense_rank", "ntile", "lag", "lead", "first_value", "last_value"];
        if AGG.contains(&name) || WINDOW.contains(&name) {
            if c.over.is_none() && WINDOW.contains(&name) {
                return Err(what());
            }
            return self.aggregate(c);
        }
        if c.star || c.distinct || !c.order.is_empty() || c.filter.is_some() || c.over.is_some() {
            return Err(what());
        }
        if name.starts_with("timestamp") {
            return Err(what());
        }
        if name.contains("json") {
            return Err(JSON.into());
        }
        // Fechas de SQLite: sus argumentos no son valores normales
        if self.from == Sqlite && k > 0 {
            match name {
                "date" => {
                    let v = self.lite_date(&c.args)?;
                    let x = self.day(&v);
                    return Ok(E { x, s: Some(Kind::Date), t: Some(Kind::Date), ..v });
                }
                "datetime" => {
                    let v = self.lite_date(&c.args)?;
                    let x = match (cl(&v.t), &c.args[0]) {
                        (C::Date, _) => self.moment(&v),
                        // datetime() quita los decimales de segundo
                        (_, X::Path(_)) if k == 1 => self.trunc("second", v.clone())?.x,
                        _ => v.x.clone(),
                    };
                    return Ok(E { x, s: Some(Kind::DateTime), t: Some(Kind::DateTime), ..v });
                }
                "strftime" if k > 1 => {
                    let X::Str(f) = &c.args[0] else { return Err("da formato a una fecha con un texto que no está en la consulta".into()) };
                    let l = fmt_parse(Sqlite, f)?;
                    let v = self.lite_date(&c.args[1..])?;
                    let nn = v.nn;
                    let v = if cl(&v.t) == C::Date { E { x: self.moment(&v), s: Some(Kind::DateTime), t: Some(Kind::DateTime), ..v } } else { v };
                    return Ok(E { nn, ..e(self.format(v, &l)?, Some(Kind::Text), Some(Kind::Text)) });
                }
                _ => {}
            }
        }
        if name == "extract" || name == "date_part" {
            let X::Str(f) = &c.args[0] else { return Err(what()) };
            if !["year", "month", "day", "hour", "minute", "quarter", "doy", "dow", "isodow", "week"].contains(&f.as_str()) {
                return Err(format!("usa EXTRACT({} …)", f.to_uppercase()));
            }
            let v = self.x(&c.args[1])?;
            let v = self.part(f, v)?;
            return Ok(E { s: Some(Kind::Dec(None)), ..v });
        }
        let a = self.many(&c.args)?;
        let nn = a.iter().all(|v| v.nn);
        let lit = |i: usize| a.get(i).and_then(|v| literal(&v.x));
        let txt = Some(Kind::Text);
        let (ci, tci) = (a.iter().any(|v| v.ci), a.iter().any(|v| v.tci));
        let str = |x: X| E { nn, ci, tci, ..e(x, txt.clone(), txt.clone()) };
        let lite = self.from == Sqlite || self.to == Sqlite;
        let words = |t: &Self| -> Res<()> {
            for v in &a {
                t.solid(v)?;
                if !matches!(cl(&v.s), C::Text | C::Nil) {
                    return Err(format!("usa {}() con {}", c.name.to_uppercase(), word(cl(&v.s))));
                }
            }
            Ok(())
        };
        Ok(match (name, k) {
            ("coalesce", 1) if self.from == Postgres => a[0].clone(),
            ("coalesce", _) if k > 1 => {
                let nn = a.iter().any(|v| v.nn);
                let (x, t) = self.unify(a, "COALESCE")?;
                E { nn, x: call("coalesce", x), ..t }
            }
            ("nullif", 2) => {
                let (mut l, mut r) = (a[0].clone(), a[1].clone());
                self.pair("=", &mut l, &mut r)?;
                E { x: call("nullif", vec![l.x, r.x]), nn: false, ..l }
            }
            ("greatest" | "least", _) if k > 1 => {
                let mut a = a;
                self.dates(&mut a)?;
                for v in &a {
                    self.no_enum(v, "compara")?;
                    if cl(&v.s) == C::Text {
                        return Err(format!("usa {}() con textos, que cada motor ordena de otra forma", name.to_uppercase()));
                    }
                }
                if self.from == Postgres && !nn {
                    return Err(format!("usa {}() con columnas que admiten NULL, que PostgreSQL salta y los demás no", name.to_uppercase()));
                }
                let nulls: Vec<X> = a.iter().filter(|v| !v.nn).map(|v| X::Is(b(v.x.clone()), What::Null)).collect();
                let (x, t) = self.unify(a, name)?;
                let x = call(name, x);
                let x = if self.to == Postgres && !nulls.is_empty() { X::Case(None, vec![(logic(false, nulls), X::Null)], Some(b(x))) } else { x };
                E { nn, x, ..t }
            }
            ("upper" | "lower", 1) => {
                words(self)?;
                self.note(if lite { "SQLite solo cambia a mayúsculas o minúsculas las letras sin acento." } else { "PostgreSQL cambia a mayúsculas o minúsculas las letras con acento según el idioma de la base de datos." });
                str(call(name, vec![a[0].x.clone()]))
            }
            ("trim" | "ltrim" | "rtrim", 1) => { words(self)?; str(call(name, vec![a[0].x.clone()])) }
            ("trim" | "ltrim" | "rtrim", 2) => {
                words(self)?;
                // MySQL quita un texto entero; los demás, cualquiera de sus letras
                let one = a[1].lit.as_ref().is_some_and(|l| l.chars().count() == 1);
                if !one && (self.from == Mysql || self.to == Mysql) {
                    return Err(format!("usa {}() con más de una letra", name.to_uppercase()));
                }
                str(call(name, vec![a[0].x.clone(), a[1].x.clone()]))
            }
            ("replace", 3) => {
                words(self)?;
                let x = a.iter().map(|v| self.text(v)).collect::<Res<_>>()?;
                str(call(name, x))
            }
            ("char_length" | "octet_length", 1) => {
                words(self)?;
                if name == "octet_length" {
                    self.padded(&a[0], "OCTET_LENGTH")?;
                }
                let x = self.text(&a[0])?;
                E { nn, ..int(call(name, vec![x])) }
            }
            ("reverse" | "md5", 1) if !lite => { words(self)?; let x = self.text(&a[0])?; str(call(name, vec![x])) }
            ("repeat", 2) if !lite && is_int(&a[1].s) => { let x = self.text(&a[0])?; str(call(name, vec![x, a[1].x.clone()])) }
            ("lpad" | "rpad", 2 | 3) if !lite && lit(1).is_some_and(|n| n >= 0) && (k == 3 || self.from == Postgres) => {
                let fill = match a.get(2) { Some(v) if v.lit.as_ref().is_some_and(|l| !l.is_empty()) => v.x.clone(), None => s(" "), _ => return Err(what()) };
                let x = self.text(&a[0])?;
                str(call(name, vec![x, a[1].x.clone(), fill]))
            }
            ("substr", 2 | 3) => {
                if cl(&a[1].s) == C::Text {
                    return Err("usa SUBSTRING con una expresión regular".into());
                }
                if let (Sqlite, 2, Some(m @ ..=-1)) = (self.from, k, lit(1)) {
                    let x = self.text(&a[0])?;
                    return Ok(str(call("right", vec![x, n(-m)])));
                }
                if !positive(&a[1].x) || !is_int(&a[1].s) {
                    return Err("usa SUBSTRING desde una posición que puede no ser positiva, y cada motor la cuenta de otra forma".into());
                }
                let mut x = vec![self.text(&a[0])?, a[1].x.clone()];
                if k == 3 {
                    let l = a[2].x.clone();
                    if !is_int(&a[2].s) {
                        return Err(what());
                    }
                    x.push(if literal(&l).is_some_and(|n| n >= 0) || positive(&l) {
                        l
                    } else if self.from == Sqlite {
                        return Err("usa SUBSTRING con una longitud que puede ser negativa".into());
                    } else {
                        let y = call("greatest", vec![l.clone(), n(0)]);
                        // GREATEST de PostgreSQL salta los NULL
                        if self.to == Postgres && !a[2].nn { X::Case(None, vec![(not(X::Is(b(l), What::Null)), y)], None) } else { y }
                    });
                }
                str(call(name, x))
            }
            ("left" | "right", 2) => {
                let m = lit(1).filter(|n| *n >= 0).ok_or("usa LEFT o RIGHT con una longitud que no está escrita en la consulta")?;
                let x = self.text(&a[0])?;
                str(match (self.to, name) {
                    (Sqlite, "left") => call("substr", vec![x, n(1), n(m)]),
                    (Sqlite, _) if m == 0 => return Err(what()),
                    (Sqlite, _) => call("substr", vec![x, n(-m)]),
                    _ => call(name, vec![x, n(m)]),
                })
            }
            ("instr", 2) => {
                words(self)?;
                if a[0].ci != a[0].tci {
                    self.note(CASE);
                }
                let (x, y) = (self.text(&a[0])?, self.text(&a[1])?);
                E { nn, ..int(call(name, vec![x, y])) }
            }
            ("substring_index", 3) if matches!(lit(2), Some(1)) => { words2(&a[..2])?; self.before(&a, str)? }
            ("split_part", 3) if matches!(lit(2), Some(1)) => { words2(&a[..2])?; self.before(&a, str)? }
            // PostgreSQL salta los NULL en CONCAT
            ("concat", _) if self.from == Postgres && k > 0 => {
                let l = a.iter().map(|v| self.plain(v)).collect::<Res<Vec<_>>>()?;
                let l = l.into_iter().zip(&a).map(|(x, v)| if v.nn { x } else { call("coalesce", vec![x, s("")]) }).collect();
                E { nn: true, ..str(concat(l)) }
            }
            ("concat_ws", _) if k > 1 && !(self.to == Sqlite && !a[0].nn) => {
                let nn = a[0].nn;
                let l = a.iter().map(|v| self.plain(v)).collect::<Res<_>>()?;
                E { nn, ..str(call(name, l)) }
            }
            ("regexp" | "regexp_c", 2) => {
                if lite {
                    return Err("busca con una expresión regular, que SQLite no trae".into());
                }
                words(self)?;
                self.padded(&a[0], "una expresión regular")?;
                let p = a[1].lit.as_deref().ok_or("busca con una expresión regular que no está escrita en la consulta")?;
                if p.contains(['\\', '{', '\n']) || p.contains("[:") || p.contains("(?") || p.contains("[.") || p.contains("[=") {
                    return Err("busca con una expresión regular que cada motor puede leer de otra forma".into());
                }
                // Sin más datos, MySQL sigue a la columna
                let cs = name == "regexp_c" || self.from == Mysql && !a[0].ci;
                if !cs {
                    self.note(CASE);
                }
                let x = self.text(&a[0])?;
                E { nn, ..yes(call(if cs { "regexp_c" } else if self.to == Mysql { "regexp" } else { "regexp" }, vec![x, a[1].x.clone()])) }
            }
            ("abs", 1) => { let x = self.num(&a[0], "usa ABS")?; E { x: call(name, vec![x]), lit: None, ..a[0].clone() } }
            ("sign", 1) => { let x = self.num(&a[0], "usa SIGN")?; E { nn, ..e(call(name, vec![x]), Some(Kind::Int(4)), a[0].t.clone()) } }
            ("ceil" | "floor", 1) => {
                let x = self.num(&a[0], "redondea")?;
                if is_int(&a[0].s) {
                    return Ok(E { x, ..a[0].clone() });
                }
                let k = Some(if is_dec(&a[0].s) { Kind::Dec(Some((65, 0))) } else { Kind::Double });
                let x = if self.to == Sqlite {
                    // shortcut: el SQLite de la aplicación no trae floor() ni ceil(); así solo vale para números de menos de 19 cifras
                    let i = cast(x.clone(), "integer");
                    if name == "floor" { bin("-", i.clone(), bin("<", x, i)) } else { bin("+", i.clone(), bin(">", x, i)) }
                } else {
                    call(name, vec![x])
                };
                E { nn, ..e(x, k, a[0].t.clone()) }
            }
            ("round", 1 | 2) => {
                let d = if k == 1 { 0 } else { lit(1).filter(|d| (0..=30).contains(d)).ok_or("redondea con un número de decimales negativo o que no está escrito en la consulta")? };
                let x = self.num(&a[0], "redondea")?;
                if is_int(&a[0].s) {
                    return Ok(E { x, ..a[0].clone() });
                }
                if lite || is_float(&a[0].s) {
                    self.note(HALF);
                }
                // PostgreSQL y MySQL redondean los FLOAT y DOUBLE al par más cercano
                if is_float(&a[0].s) && k == 1 && !lite {
                    return Ok(E { nn, ..e(call(name, vec![x]), a[0].s.clone(), a[0].t.clone()) });
                }
                let float = is_float(&a[0].t);
                let x = if self.to == Postgres && float { cast(x, "numeric") } else { x };
                let s = if is_float(&a[0].s) { Some(Kind::Double) } else { Some(Kind::Dec(Some((65, d as u32)))) };
                let x = call(name, if d == 0 && self.to != Mysql { vec![x] } else { vec![x, n(d)] });
                E { nn, ..e(x, s, if self.to == Postgres { Some(Kind::Dec(None)) } else { a[0].t.clone() }) }
            }
            ("truncate" | "trunc", 1 | 2) if self.from != Sqlite => {
                let d = if k == 1 { 0 } else { lit(1).filter(|d| (0..=30).contains(d)).ok_or_else(what)? };
                if !is_dec(&a[0].s) || !is_dec(&a[0].t) && self.to != Sqlite {
                    return Err(what());
                }
                if self.to == Sqlite {
                    if d > 0 {
                        return Err("corta decimales con TRUNCATE, que SQLite no tiene".into());
                    }
                    return Ok(int(cast(a[0].x.clone(), "integer")));
                }
                E { nn, ..e(call(if self.to == Mysql { "truncate" } else { "trunc" }, vec![a[0].x.clone(), n(d)]), Some(Kind::Dec(Some((65, d as u32)))), Some(Kind::Dec(None))) }
            }
            ("power", 2) | ("sqrt", 1) if self.to != Sqlite && (self.from != Postgres || a.iter().any(|v| is_float(&v.s))) => {
                let mut l = vec![];
                for v in &a {
                    let x = self.num(v, "usa una potencia")?;
                    l.push(if self.to == Postgres && !is_float(&v.t) { cast(x, "double precision") } else { x });
                }
                if name == "sqrt" && !matches!(lit(0), Some(0..)) && self.to == Postgres {
                    // La raíz de un negativo es NULL en MySQL y un error en PostgreSQL
                    let x = l[0].clone();
                    return Ok(E { nn: false, ..e(X::Case(None, vec![(bin(">=", x.clone(), n(0)), call(name, vec![x]))], None), Some(Kind::Double), Some(Kind::Double)) });
                }
                E { nn, ..e(call(name, l), Some(Kind::Double), Some(Kind::Double)) }
            }
            ("now", 0 | 1) => {
                self.note(NOW);
                let d = if self.from == Postgres { 6 } else { lit(0).unwrap_or(0) };
                let (s0, t) = if self.from == Postgres { (Kind::Zoned, if self.to == Mysql { Kind::DateTime } else { Kind::Zoned }) } else { (Kind::DateTime, Kind::DateTime) };
                let local = call("localtimestamp", vec![]);
                let x = match (self.to, d) {
                    _ if self.from == Postgres && k > 0 => return Err(what()),
                    (Mysql, _) => call("now", vec![n(6)]),
                    (Postgres, 0) => call("date_trunc", vec![s("second"), local]),
                    (Postgres, 6) => local,
                    (Sqlite, _) if self.from == Postgres => call("strftime", vec![s("%Y-%m-%d %H:%M:%f+00:00"), s("now")]),
                    (Sqlite, 0) => call("datetime", vec![s("now"), s("localtime")]),
                    _ => return Err("lee la hora con decimales de segundo".into()),
                };
                E { nn: true, frac: Some(0), ..e(x, Some(s0), Some(t)) }
            }
            ("localtimestamp", 0) => {
                self.note(NOW);
                let x = if self.to == Mysql { call("now", vec![n(6)]) } else { call("strftime", vec![s("%Y-%m-%d %H:%M:%f"), s("now"), s("localtime")]) };
                E { nn: true, frac: None, ..e(x, Some(Kind::DateTime), Some(Kind::DateTime)) }
            }
            ("curdate", 0) => {
                self.note(NOW);
                let x = if self.to == Sqlite { call("date", vec![s("now"), s("localtime")]) } else { call(name, vec![]) };
                E { nn: true, ..e(x, Some(Kind::Date), Some(Kind::Date)) }
            }
            ("utc_timestamp" | "utc_date", 0) if self.from == Mysql => {
                let day = name == "utc_date";
                let utc = X::Zone(b(call("now", vec![])), b(s("utc")));
                let x = match (self.to, day) {
                    (Sqlite, true) => call("date", vec![s("now")]),
                    (Sqlite, false) => call("datetime", vec![s("now")]),
                    (_, true) => cast(utc, "date"),
                    (_, false) => call("date_trunc", vec![s("second"), utc]),
                };
                let t = Some(if day { Kind::Date } else { Kind::DateTime });
                E { nn: true, ..e(x, t.clone(), t) }
            }
            ("year" | "month" | "day" | "hour" | "minute" | "second" | "quarter", 1) if self.from == Mysql => self.part(name, a[0].clone())?,
            ("dayofyear", 1) if self.from == Mysql => self.part("doy", a[0].clone())?,
            ("weekofyear", 1) if self.from == Mysql => self.part("week", a[0].clone())?,
            ("dayofweek" | "weekday", 1) if self.from == Mysql => {
                let v = self.part(if name == "weekday" { "isodow" } else { "dow" }, a[0].clone())?;
                E { x: bin(if name == "weekday" { "-" } else { "+" }, v.x.clone(), n(1)), ..v }
            }
            ("date", 1) if self.from != Sqlite => {
                let v = self.dated(a[0].clone(), "DATE()")?;
                let x = self.day(&v);
                E { x, s: Some(Kind::Date), t: Some(Kind::Date), ..v }
            }
            ("last_day", 1) if self.from == Mysql => {
                let v = self.dated(a[0].clone(), "LAST_DAY()")?;
                let x = if self.to == Sqlite {
                    call("date", vec![v.x.clone(), s("start of month"), s("+1 month"), s("-1 day")])
                } else {
                    cast(bin("+", call("date_trunc", vec![s("month"), self.moment(&v)]), cast(X::Str("1 mon -1 days".into()), "interval")), "date")
                };
                E { nn, ..e(x, Some(Kind::Date), Some(Kind::Date)) }
            }
            ("datediff", 2) if self.from == Mysql => E { nn, ..self.days(a[0].clone(), a[1].clone())? },
            ("date_format", 2) if self.from == Mysql => {
                let f = a[1].lit.as_deref().ok_or("da formato a una fecha con un texto que no está en la consulta")?;
                let l = fmt_parse(Mysql, f)?;
                let x = self.format(a[0].clone(), &l)?;
                str(x)
            }
            ("to_char", 2) if self.from == Postgres => {
                let f = a[1].lit.as_deref().ok_or("da formato con un texto que no está en la consulta")?;
                let l = fmt_parse(Postgres, f)?;
                let x = self.format(a[0].clone(), &l)?;
                str(x)
            }
            ("date_trunc", 2) if self.from == Postgres => {
                let u = a[0].lit.clone().ok_or_else(what)?;
                E { nn, ..self.trunc(&u.to_lowercase(), a[1].clone())? }
            }
            _ => return Err(what()),
        })
    }

    /// Lo que hay antes del primer separador, o el texto entero.
    fn before(&mut self, a: &[E], str: impl Fn(X) -> E) -> Res<E> {
        if !a[1].lit.as_ref().is_some_and(|l| !l.is_empty()) {
            return Err("parte un texto por un separador que no está escrito en la consulta".into());
        }
        let (x, d) = (self.text(&a[0])?, a[1].x.clone());
        Ok(str(match self.to {
            Mysql => call("substring_index", vec![x, d, n(1)]),
            Postgres => call("split_part", vec![x, d, n(1)]),
            Sqlite => {
                let at = call("instr", vec![x.clone(), d]);
                X::Case(None, vec![(bin(">", at.clone(), n(0)), call("substr", vec![x.clone(), n(1), bin("-", at, n(1))]))], Some(b(x)))
            }
        }))
    }

    fn aggregate(&mut self, c: &Call) -> Res<E> {
        let name = c.name.as_str();
        let up = name.to_uppercase();
        let mut a = self.many(&c.args)?;
        let (order, mut filter, over) = self.call_parts(c)?;
        let done = |x: Vec<X>, star: bool, name: &str, filter: Option<X>| X::Call(Box::new(Call { name: name.into(), args: x, star, distinct: c.distinct, order: order.clone(), filter, over: over.clone() }));
        if name == "count" && a.len() > 1 {
            return Err("cuenta combinaciones de varias columnas con COUNT(DISTINCT a, b)".into());
        }
        if c.distinct && a.iter().any(|v| cl(&v.s) == C::Text && v.ci != v.tci) || ["min", "max"].contains(&name) && cl(&a.first().and_then(|v| v.s.clone())) == C::Text {
            self.note(CASE);
        }
        // MySQL no tiene FILTER: lo que no cumple se cambia por NULL, que ningún resumen cuenta
        if let (Mysql, Some(_)) = (self.to, &filter) {
            if a.is_empty() {
                a.push(E { nn: true, ..int(n(1)) });
            }
            if !AGG.contains(&name) {
                return Err(format!("usa {up}() con FILTER"));
            }
            a[0].x = X::Case(None, vec![(filter.take().unwrap(), a[0].x.clone())], None);
        }
        let big = |x: X| E { nn: true, ..e(x, Some(Kind::Int(8)), Some(Kind::Int(8))) };
        let Some(v) = a.first().cloned() else {
            return match name {
                "count" => Ok(big(done(vec![], true, name, filter))),
                "row_number" | "rank" | "dense_rank" => Ok(big(done(vec![], false, name, None))),
                _ => Err(format!("usa {up}() sin nada dentro")),
            };
        };
        let k = a.len();
        Ok(match (name, k) {
            ("count", 1) => {
                if c.distinct && cl(&v.s) == C::Json {
                    return Err(JSON.into());
                }
                big(done(vec![v.x], false, name, filter))
            }
            ("ntile", 1) if literal(&v.x).is_some() => big(done(vec![v.x], false, name, None)),
            ("sum", 1) => {
                let x = self.num(&v, "suma")?;
                if is_dec(&v.s) && self.to == Sqlite {
                    self.note(FLOAT);
                }
                let s = if is_float(&v.s) { Some(Kind::Double) } else { Some(Kind::Dec(scale(&v.s).map(|k| (65, k)))) };
                let s = if is_int(&v.s) && self.from != Mysql { Some(Kind::Int(8)) } else { s };
                let t = match (self.to, is_int(&v.t)) { (_, false) => v.t.clone(), (Mysql, _) => Some(Kind::Dec(Some((65, 0)))), (_, true) => Some(Kind::Int(8)) };
                E { div: v.div, ..e(done(vec![x], false, name, filter), s, t) }
            }
            ("avg", 1) => {
                let x = self.num(&v, "calcula la media")?;
                if self.from == Sqlite && !is_int(&v.s) {
                    self.note(FLOAT);
                }
                let float = is_float(&v.s);
                let s = match (self.from, float) { (Sqlite, _) | (_, true) => Some(Kind::Double), (Mysql, _) => Some(Kind::Dec(Some((65, scale(&v.s).ok_or("calcula la media de un número cuyos decimales no se conocen")? + 4)))), _ => Some(Kind::Dec(None)) };
                let (x, t) = match self.to {
                    // SQLite siempre calcula la media en coma flotante
                    Postgres if self.from == Sqlite && !is_float(&v.t) => (cast(x, "double precision"), Kind::Double),
                    Mysql if self.from == Sqlite && !is_float(&v.t) => (cast(x, "double"), Kind::Double),
                    Mysql if !float => {
                        self.note("MySQL da las medias con menos decimales que PostgreSQL: pueden variar las últimas cifras.");
                        (cast(x, "decimal(65,16)"), Kind::Dec(None))
                    }
                    Sqlite => { if !float { self.note(FLOAT) } (x, Kind::Double) }
                    _ => (x, if float { Kind::Double } else { Kind::Dec(None) }),
                };
                E { div: !float && self.from != Sqlite, ..e(done(vec![x], false, name, filter), s, Some(t)) }
            }
            ("min" | "max", 1) | ("first_value" | "last_value", 1) => {
                self.solid(&v)?;
                self.no_enum(&v, "busca el mayor o el menor de")?;
                if matches!(cl(&v.s), C::Json | C::Other | C::Bytes | C::Uuid) {
                    return Err(format!("usa {up}() con {}", word(cl(&v.s))));
                }
                let x = self.num_or(&v)?;
                let t = if cl(&v.t) == C::Bool { Some(Kind::Int(4)) } else { v.t.clone() };
                E { nn: false, lit: None, t, x: done(vec![x], false, name, filter), ..v }
            }
            ("lag" | "lead", 1..=3) => {
                if a.get(1).is_some_and(|v| literal(&v.x).is_none()) {
                    return Err(format!("usa {up}() con una distancia que no está escrita en la consulta"));
                }
                let mut l = vec![v];
                l.extend(a.get(2).cloned());
                let (x, t) = self.unify(l, &up)?;
                let mut l = vec![x[0].clone()];
                l.extend(a.get(1).map(|v| v.x.clone()));
                l.extend(x.get(1).cloned());
                E { x: done(l, false, name, None), ..t }
            }
            ("string_agg", 2) => {
                let sep = a[1].lit.clone().ok_or("une textos con un separador que no está escrito en la consulta")?;
                let x = self.text(&v)?;
                if c.distinct && self.to != Mysql && order.iter().any(|o| o.x != x && o.x != v.x) {
                    return Err("une textos con DISTINCT ordenados por otra cosa".into());
                }
                if c.distinct && self.to == Sqlite && sep != "," {
                    return Err("usa GROUP_CONCAT con DISTINCT y un separador que no es la coma, que SQLite no admite".into());
                }
                if over.is_some() {
                    return Err("une textos en una ventana (OVER)".into());
                }
                let mut order = order.clone();
                if order.is_empty() && c.distinct {
                    // MySQL y PostgreSQL los ordenan para quitar los repetidos
                    order.push(Ord { x: x.clone(), desc: false, first: None });
                } else if order.is_empty() {
                    self.note("Une textos sin decir en qué orden: cada motor puede dar otro.");
                }
                if self.to == Mysql {
                    self.note("MySQL corta los textos unidos con GROUP_CONCAT al llegar a group_concat_max_len (1024 de fábrica).");
                }
                order.iter_mut().filter(|o| o.x == v.x).for_each(|o| o.x = x.clone());
                let y = X::Call(Box::new(Call { name: name.into(), args: vec![x, X::Str(sep)], distinct: c.distinct, order, filter, ..Default::default() }));
                E { ci: v.ci, tci: v.tci, ..e(y, Some(Kind::Text), Some(Kind::Text)) }
            }
            ("bool_and" | "bool_or", 1) => {
                let x = self.cond(v)?;
                yes(done(vec![x], false, if name == "bool_and" { "min" } else { "max" }, filter))
            }
            _ => return Err(format!("usa {up}() con {k} valores")),
        })
    }

    /// Como número si es un verdadero/falso que PostgreSQL no sabe resumir.
    fn num_or(&self, v: &E) -> R {
        if cl(&v.t) == C::Bool { self.num(v, "resume") } else { Ok(v.x.clone()) }
    }
}

fn words2(a: &[E]) -> Res<()> {
    if a.iter().all(|v| cl(&v.s) == C::Text) { Ok(()) } else { Err("parte algo que no es un texto".into()) }
}

/// Seguro que vale 1 o más: un número, o la posición de un texto más algo.
fn positive(x: &X) -> bool {
    match x {
        X::Num(_) => literal(x).is_some_and(|n| n >= 1),
        X::Bin(o, a, c) if o == "+" => matches!(&**a, X::Call(c) if c.name == "instr" || c.name == "char_length") && positive(c),
        _ => false,
    }
}

/// Cantidades de un intervalo: `INTERVAL 7 DAY`, `'1 mon 2 days'::interval` o `n * '1 day'::interval`.
fn steps(x: &X) -> Option<Vec<(X, String)>> {
    let fixed = |x: &X| match x {
        X::Cast(v, t) if t == "interval" => if let X::Str(v) = &**v { iv_parse(v) } else { None },
        _ => None,
    };
    let split = |l: [i64; 3]| {
        let mut out = vec![];
        for (n, u) in l.into_iter().zip(["month", "day", "second"]) {
            if n != 0 {
                out.push((X::Num(n.to_string()), u.to_string()));
            }
        }
        if out.is_empty() {
            out.push((n(0), "day".into()));
        }
        out
    };
    match x {
        X::Interval(q, u) => Some(vec![((**q).clone(), u.clone())]),
        X::Bin(o, a, c) if o == "*" => {
            let (q, l) = match (fixed(a), fixed(c)) { (Some(l), None) => (c, l), (None, Some(l)) => (a, l), _ => return None };
            let q = match &**q { X::Cast(q, t) if t == "double precision" => q, _ => q };
            let mut l = split(l);
            if l.len() != 1 {
                return None;
            }
            let (one, u) = l.remove(0);
            Some(vec![(if one == n(1) { (**q).clone() } else { bin("*", (**q).clone(), one) }, u)])
        }
        x => fixed(x).map(split),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        compare::{model, Side},
        db::{Cell, Config, Conn, Ssl},
        mixed, schema, transfer,
    };

    async fn open(e: Engine, port: u16, db: &str) -> Conn {
        let user = if e == Mysql { "root" } else { "postgres" };
        let cfg = Config { id: String::new(), name: "t".into(), engine: e, host: "127.0.0.1".into(), port, user: user.into(), database: db.into(), ssl: Ssl::Prefer, save_password: false, ..serde_json::from_str("{\"name\":\"\",\"engine\":\"mysql\"}").unwrap() };
        Conn::open(&cfg, "", "").await.unwrap()
    }
    fn port(k: &str) -> Option<u16> {
        std::env::var(if k == "pg" { "CASTORSIN_TEST_PG" } else { "CASTORSIN_TEST_MYSQL" }).ok().map(|p| p.parse().unwrap())
    }
    fn engine(k: &str) -> Engine {
        match k { "my" => Mysql, "pg" => Postgres, _ => Sqlite }
    }
    /// Base vacía y su nombre; `None` si no hay servidor de ese motor.
    pub(super) async fn fresh(k: &str, name: &str) -> Option<(Conn, String)> {
        let db = format!("t_dia_{name}");
        if k == "li" {
            let f = lite(name);
            std::fs::File::create(&f).unwrap();
            return Some((open(Sqlite, 0, &f.to_string_lossy()).await, "main".into()));
        }
        let mut c = open(engine(k), port(k)?, if k == "pg" { "postgres" } else { "" }).await;
        c.exec(&format!("drop database if exists {db}{}", if k == "pg" { " with (force)" } else { "" })).await.unwrap();
        c.exec(&format!("create database {db}")).await.unwrap();
        Some((open(engine(k), port(k)?, &db).await, db))
    }
    fn lite(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("castorsin-t_dia_{name}.db"))
    }
    pub(super) async fn clean(k: &str, name: &str) {
        if k == "li" {
            let _ = std::fs::remove_file(lite(name));
        } else {
            let mut c = open(engine(k), port(k).unwrap(), if k == "pg" { "postgres" } else { "" }).await;
            c.exec(&format!("drop database if exists t_dia_{name}{}", if k == "pg" { " with (force)" } else { "" })).await.unwrap();
        }
    }

    fn seed(k: &str) -> Vec<&'static str> {
        let mut l = match k {
            "my" => vec![
                "create table cli (id int primary key auto_increment, nombre varchar(60) not null, correo varchar(80), activo tinyint(1) not null default 1, saldo decimal(12,2), peso double, nace date, alta datetime not null, visto timestamp null, estado enum('nuevo','fijo','baja') not null, puntos int, nota text)",
                "create table ped (id bigint primary key auto_increment, cli_id int, total decimal(10,2) not null, cant int not null, fecha datetime, dia date, pagado tinyint(1), ref char(8))",
            ],
            "pg" => vec![
                "create table cli (id serial primary key, nombre varchar(60) not null, correo varchar(80), activo boolean not null default true, saldo numeric(12,2), peso double precision, nace date, alta timestamp not null, visto timestamptz, estado varchar(5) not null, puntos int, nota text)",
                "create table ped (id bigserial primary key, cli_id int, total numeric(10,2) not null, cant int not null, fecha timestamp, dia date, pagado boolean, ref char(8))",
            ],
            _ => vec![
                "create table cli (id integer primary key autoincrement, nombre varchar(60) not null, correo varchar(80), activo boolean not null default 1, saldo decimal(12,2), peso real, nace date, alta datetime not null, visto datetime, estado varchar(5) not null, puntos int, nota text)",
                "create table ped (id integer primary key, cli_id int, total decimal(10,2) not null, cant int not null, fecha datetime, dia date, pagado boolean, ref varchar(8))",
            ],
        };
        let (cli, ped) = match k {
            "pg" => (
                "insert into cli (nombre, correo, activo, saldo, peso, nace, alta, visto, estado, puntos, nota) values ('Ana López', 'ana@uno.mx', true, 1500.50, 61.5, '1990-02-28', '2024-01-31 10:15:30', '2024-02-01 08:00:00+00', 'fijo', 10, 'primera'), ('Íñigo Ñandú', 'inigo@dos.mx', true, -20.25, 80.25, '2000-02-29', '2024-02-29 00:00:00', null, 'nuevo', -7, ''), ('beto', null, false, null, null, null, '2023-12-31 23:59:59', '2023-12-31 23:59:59+00', 'baja', null, null), ('Carla_50%', 'carla.sin.arroba', true, 0.00, 0.1, '1985-07-15', '2024-03-31 05:06:07', null, 'fijo', 0, 'a\\b''c'), ('David', 'd@uno.mx', false, 99999.99, 1e10, '1970-01-01', '2024-03-31 12:00:00', '2024-04-01 00:00:00+00', 'nuevo', 7, '  con espacios  ')",
                "insert into ped (cli_id, total, cant, fecha, dia, pagado, ref) values (1, 100.10, 3, '2024-01-31 09:00:00', '2024-01-31', true, 'AB1'), (1, 200.20, 7, '2024-02-29 23:59:59', '2024-02-29', false, 'AB2'), (2, 0.05, 1, null, null, null, null), (4, 33.33, -2, '2023-12-31 00:00:00', '2023-12-31', true, 'X'), (4, 1000.00, 10, '2024-03-10 17:45:01', '2024-03-10', true, 'AB1'), (null, 5.00, 4, '2024-03-31 12:30:00', '2024-03-31', false, 'zz')",
            ),
            _ => (
                "insert into cli (nombre, correo, activo, saldo, peso, nace, alta, visto, estado, puntos, nota) values ('Ana López', 'ana@uno.mx', 1, 1500.50, 61.5, '1990-02-28', '2024-01-31 10:15:30', '2024-02-01 08:00:00', 'fijo', 10, 'primera'), ('Íñigo Ñandú', 'inigo@dos.mx', 1, -20.25, 80.25, '2000-02-29', '2024-02-29 00:00:00', null, 'nuevo', -7, ''), ('beto', null, 0, null, null, null, '2023-12-31 23:59:59', '2023-12-31 23:59:59', 'baja', null, null), ('Carla_50%', 'carla.sin.arroba', 1, 0.00, 0.1, '1985-07-15', '2024-03-31 05:06:07', null, 'fijo', 0, 'a-b''c'), ('David', 'd@uno.mx', 0, 99999.99, 1e10, '1970-01-01', '2024-03-31 12:00:00', '2024-04-01 00:00:00', 'nuevo', 7, '  con espacios  ')",
                "insert into ped (cli_id, total, cant, fecha, dia, pagado, ref) values (1, 100.10, 3, '2024-01-31 09:00:00', '2024-01-31', 1, 'AB1'), (1, 200.20, 7, '2024-02-29 23:59:59', '2024-02-29', 0, 'AB2'), (2, 0.05, 1, null, null, null, null), (4, 33.33, -2, '2023-12-31 00:00:00', '2023-12-31', 1, 'X'), (4, 1000.00, 10, '2024-03-10 17:45:01', '2024-03-10', 1, 'AB1'), (null, 5.00, 4, '2024-03-31 12:30:00', '2024-03-31', 0, 'zz')",
            ),
        };
        l.extend([cli, ped]);
        l
    }

    /// Vistas de cada motor. Delante, separado por «|»: a qué motores no se puede traducir y «!» si importa el orden de las filas.
    fn views(k: &str) -> Vec<&'static str> {
        // Las que se escriben igual en los tres
        let mut l = vec![
            "!|select * from cli order by id",
            "|select c.id, c.nombre as quien, p.total from cli c join ped p on p.cli_id = c.id",
            "|select c.id, p.id as pedido, p.ref from cli c left join ped p on p.cli_id = c.id and p.total > 50",
            "|select p.id, c.nombre from cli c right join ped p on p.cli_id = c.id",
            "|select a.id as x, b.id as y from cli a cross join cli b where a.id < b.id",
            "|select a.id as x, b.id as y from cli a, cli b where a.id = b.id and not (a.id = 2)",
            "|select id, nombre from cli where correo is null or nota is not null and puntos >= 0",
            "|select id from cli where not (puntos > 0 or saldo is null)",
            "|select id from cli where puntos in (10, -7, 0) and id not in (1, 99)",
            "|select id from cli where id in (select cli_id from ped where cli_id is not null)",
            "|select id from cli where id not in (select cli_id from ped where cli_id is not null)",
            "|select id, nombre from cli c where exists (select * from ped p where p.cli_id = c.id and p.cant > 2)",
            "|select id from cli c where not exists (select 1 from ped p where p.cli_id = c.id)",
            "|select id, (select max(total) from ped p where p.cli_id = c.id) as mayor, (select count(*) from ped p where p.cli_id = c.id) as cuantos from cli c",
            "|select cli_id, count(*) as n, sum(total) as suma, min(total) as menor, max(total) as mayor, sum(cant) as piezas from ped group by cli_id",
            "|select cli_id, count(distinct ref) as refs, count(pagado) as con_pago from ped group by cli_id having count(*) > 1",
            "|select id, case when puntos > 5 then 'alto' when puntos >= 0 then 'medio' when puntos is null then null else 'bajo' end as nivel from cli",
            "|select id, case estado when 'nuevo' then 1 when 'fijo' then 2 else 0 end as n from cli",
            "|select id, coalesce(correo, nota, 'nada') as algo, coalesce(puntos, 0) as p, nullif(puntos, 0) as q from cli",
            "|select id, puntos + 1 as a, puntos - 2 as b, puntos * 3 as c, -puntos as d, (puntos + 1) * 2 as e from cli",
            "|select id, saldo * 2 as a, saldo + puntos as b, saldo - 0.25 as c from cli",
            "|select id, puntos % 3 as r from cli",
            "|select id, abs(puntos) as a, abs(saldo) as s from cli",
            "|select id, round(saldo, 1) as r, round(saldo) as e from cli",
            "|select id, upper(correo) as m, lower(estado) as e, trim(nota) as t, ltrim(nota) as l, rtrim(nota) as r from cli",
            "|select id, replace(correo, 'uno', 'tres') as c from cli",
            "|select id, substr(nombre, 1, 3) as ini, substr(nombre, 3) as resto from cli",
            "|select id from cli where nombre like 'C%' or correo like '%@uno.__'",
            "|select id from cli where puntos between -7 and 7",
            "|select id from cli where puntos not between 0 and 7",
            "|select distinct cli_id, pagado from ped",
            "|select id, nombre from cli where id = 1 union select id, ref from ped where id = 2",
            "!|select id, 'c' as de from cli union all select id, 'p' from ped order by id, de",
            "!|select id, puntos from cli order by puntos, id",
            "!|select id, puntos from cli order by puntos desc, id",
            "!|select id, puntos from cli where activo order by puntos desc, id limit 2 offset 1",
            "|with g as (select cli_id, sum(total) as t from ped group by cli_id), h (a, b) as (select id, nombre from cli) select h.b, g.t from h join g on g.cli_id = h.a",
            "|with recursive q (n) as (select 1 union all select n + 1 from q where n < 5) select n, n * n as c from q",
            "|select t.cli_id, t.s from (select cli_id, sum(cant) as s from ped group by cli_id) t where t.s > 5",
            "|select id, row_number() over (order by total desc, id) as n, rank() over (partition by cli_id order by cant) as r, dense_rank() over (order by cant) as d from ped",
            "|select id, sum(cant) over (partition by cli_id order by id) as corrido, lag(cant, 1, 0) over (order by id) as antes, lead(cant) over (order by id) as luego from ped",
            "|select id, sum(cant) over (order by id rows between 1 preceding and current row) as dos, count(*) over () as todos, max(total) over (partition by cli_id) as m from ped",
            "|select id from ped where dia >= '2024-01-31' and dia < '2024-03-10'",
            "|select id from ped where fecha >= '2024-02-29 23:59:59' and fecha < '2024-12-31 00:00:00'",
            "|select id from ped where dia between '2024-01-01' and '2024-02-29'",
            "|select min(dia) as a, max(dia) as b, min(fecha) as c, count(*) as n from ped",
            "|select id, activo from cli where activo",
            "|select id, pagado from ped where not pagado",
            "|select id, pagado is null as sin, pagado is true as si, pagado is not false as nf from ped",
            "|select id, puntos > 0 as positivo, puntos > 0 and activo as ambos from cli",
            "|select cli_id, sum(case when pagado then total else 0 end) as cobrado from ped group by cli_id",
            "|select id, nombre || '' as n from cli",
            "|select id, 'it''s' as a, '50%' as b, 'ñ' as c, 3 as d, -4 as e, 2.50 as f, null as g from cli",
            "|select c.nombre, sum(p.total) as t from cli c join ped p on p.cli_id = c.id group by c.id, c.nombre having sum(p.total) > 10",
            "|select v1.id, v1.nombre from v1 where v1.id > 2",
            "|select count(*) as n, avg(peso) as media from cli",
        ];
        if k != "li" {
            l.retain(|q| !q.contains("puntos % 3"));
            l.push("li|(select id from cli order by id desc limit 2) union all select id from ped where id > 5");
            l.push("|select id, mod(puntos, 3) as r, puntos % 4 as s from cli");
        }
        if k == "my" {
            l.retain(|q| !q.contains("||"));
        }
        l.extend(match k {
            "my" => vec![
                "|select id, concat(nombre, ' <', correo, '>') as a, concat(id, '-', estado) as b, concat_ws(', ', nombre, correo, nota) as c, concat(activo, nace) as d from cli",
                "|select id, if(activo, 'sí', 'no') as a, ifnull(puntos, -1) as p, if(puntos > 0, puntos, null) as q, isnull(nota) as n from cli",
                "|select id, total / cant as unidad, cant / 2 as mitad, cant div 2 as entera, total / 0 as nada from ped",
                "|select cli_id, avg(total) as media, avg(cant) as mc, sum(pagado) as pagados, sum(cant > 2) as muchos from ped group by cli_id",
                "|select id, year(nace) as a, month(nace) as m, day(nace) as d, quarter(nace) as q, dayofweek(nace) as w, weekday(nace) as wd, dayofyear(nace) as y, weekofyear(nace) as wk from cli",
                "|select id, hour(alta) as h, minute(alta) as m, second(alta) as s, date(alta) as d, extract(year from alta) as y, last_day(alta) as u from cli",
                "|select id, date_format(alta, '%Y-%m-%d %H:%i:%s') as a, date_format(alta, '%d/%m/%Y') as b, date_format(nace, '%Y%m') as c from cli",
                "li,pg|select id, date_format(alta, '%W %e de %M de %y, %l') as a from cli",
                "li|select id, date_format(alta, '%W %e de %M de %y, %h %p') as a, date_format(alta, '%b %a %c %k') as b from cli",
                "|select id, date_add(nace, interval 1 month) as a, date_sub(alta, interval 90 minute) as b, nace + interval 1 year as c, alta - interval 1 quarter as d, date_add(nace, interval puntos day) as e, nace - interval 2 week as f from cli",
                "|select id, datediff('2024-12-31', nace) as d, datediff(alta, nace) as e from cli",
                "|select id from cli where alta < now() and nace < curdate() - interval 7 day and alta < utc_timestamp()",
                "|select id from cli where visto > now() - interval 100 year",
                "|select id, visto from cli where visto is not null",
                "|select cli_id, group_concat(ref order by ref) as r, group_concat(distinct ref) as d, group_concat(ref order by id desc separator ' / ') as s from ped group by cli_id",
                "|select id, puntos <=> null as a, puntos <=> 10 as b, not (puntos <=> 10) as c from cli",
                "|select id, left(nombre, 2) as a, right(nombre, 3) as b, char_length(nombre) as c, length(nombre) as d, locate('a', nota) as e, instr(correo, '@') as f, substring(correo, locate('@', correo) + 1) as g, substring_index(correo, '@', 1) as h from cli",
                "li|select id, lpad(ref, 6, '0') as a, rpad(ref, 5, '*') as b, repeat(ref, 2) as c, reverse(ref) as d, md5(ref) as e from ped",
                "|select id, greatest(puntos, 3) as a, least(puntos, saldo) as b, floor(saldo) as f, ceiling(saldo) as c, sign(saldo) as s from cli",
                "li|select id, pow(puntos, 2) as p, sqrt(puntos) as r from cli",
                "|select id, cast(puntos as char) as a, cast(saldo as signed) as b, cast(saldo as decimal(12,1)) as c, cast(alta as date) as d, cast(puntos as double) as e, cast(nombre as char(4)) as f from cli",
                "li|select id from cli where nombre regexp '^[a-d]'",
                "|select id, puntos xor 1 as x, activo xor (puntos > 0) as y from cli",
                "|select id from cli where estado = 'fijo' and activo = 1 and activo <> 0 and puntos = '10'",
                "|select year(fecha) as a, month(fecha) as m, count(*) as n from ped group by a, m",
                "|select date_format(fecha, '%Y-%m') as mes, sum(total) as t from ped group by mes having t > 50",
                "|select nombre, activo + 1 as a, activo * puntos as b from cli where activo + puntos > 3",
                "|select c.*, p.total from cli c natural join ped p",
                "|select id, (total * 1.16) as iva, round(total / cant, 2) as u, truncate(total, 0) as t from ped where cant > 0",
                "li|select id, truncate(total, 1) as t from ped",
                "|select id from cli where visto >= '2024-02-01' and visto < alta + interval 1 year",
                "|select id from cli limit 100",
                "|select id, binary_v.x from (select id, 1 as x from cli) binary_v",
            ],
            "pg" => vec![
                "|select id, nombre || ' <' || correo || '>' as a, concat(nombre, '-', correo, puntos) as b, concat_ws(', ', nombre, correo, nota) as c, id || '-' || nace as d from cli",
                "|select id, cant / 2 as entera, cant % 4 as resto, round(total / nullif(cant, 0), 2) as u from ped",
                "|select cli_id, round(avg(total), 2) as media, count(*) filter (where pagado) as pagados, sum(total) filter (where cant > 2) as s, bool_and(pagado) as todos, bool_or(pagado) as alguno from ped group by cli_id",
                "|select id, extract(year from nace) as a, extract(month from nace)::int as m, date_part('day', nace) as d, extract(dow from nace) as w, extract(isodow from nace) as i, extract(doy from nace) as y, extract(week from nace) as wk, extract(quarter from nace) as q, extract(hour from alta) as h from cli",
                "|select id, to_char(alta, 'YYYY-MM-DD HH24:MI:SS') as a, to_char(nace, 'DD/MM/YYYY') as b from cli",
                "li|select id, to_char(alta, 'FMDay FMDD \"de\" FMMonth, HH12:MI AM') as a, to_char(alta, 'Dy Mon YY') as b from cli",
                "|select id, date_trunc('month', alta) as m, date_trunc('day', alta)::date as d, date_trunc('year', nace)::date as y, date_trunc('hour', alta) as h from cli",
                "|select id, nace + 7 as a, nace - 1 as b, nace + interval '1 month' as c, alta - interval '1 day 2 hours' as d, alta + puntos * interval '1 day' as e, alta::date - nace as f from cli",
                "|select id from cli where alta < now() and nace < current_date - 7 and alta < localtimestamp - interval '1 year'",
                "|select id from cli where visto > now() - interval '100 years'",
                "|select cli_id, string_agg(ref, ',' order by ref) as r, string_agg(distinct ref, ',') as d, string_agg(ref, ' / ' order by id desc) as s from ped group by cli_id",
                "|select id, puntos is distinct from 10 as a, puntos is not distinct from null as b from cli",
                "|select id, left(nombre, 2) as a, right(nombre, 3) as b, length(nombre) as c, octet_length(nombre) as d, position('@' in correo) as e, strpos(correo, 'uno') as f, substring(correo from position('@' in correo) + 1) as g, split_part(correo, '@', 1) as h from cli",
                "li|select id, lpad(ref, 6, '0') as a, rpad(ref, 5) as b, repeat(ref, 2) as c, reverse(ref) as d, md5(ref) as e from ped",
                "|select id, greatest(id, 3) as a, floor(saldo) as f, ceil(saldo) as c, sign(saldo) as s, trunc(cant * 1.5) as t from cli join (select id as pid, cant from ped) x on pid = id",
                "|select id, puntos::text as a, saldo::int as b, saldo::numeric(12,1) as c, alta::date as d, puntos::float8 as e, nombre::varchar(4) as f, activo::int as g, nace::timestamp as h from cli",
                "li|select id from cli where nombre ~* '^[a-d]' or nombre ~ '^Í'",
                "|select id from cli where nombre ilike 'a%' or nombre like '%!_50!%' escape '!' or nota like '%\\\\%'",
                "|select id from cli where nombre not like 'A%' and nombre not ilike '%z%'",
                "|select extract(year from fecha) as a, count(*) as n from ped group by extract(year from fecha)",
                "!|select id, puntos from cli order by puntos nulls first, id desc",
                "!|select id, puntos from cli order by puntos desc nulls last, id",
                "li|select id, power(peso, 2) as p, sqrt(id::float8) as r from cli",
                "my,li|select id from ped where ref like 'AB1'",
                "|select id, length(ref) as l, ref || '.' as c from ped where ref = 'AB1'",
                "|select c.id, p.total from cli c join ped p using (id)",
                "|select c.nombre, c.saldo, count(p.id) as n from cli c left join ped p on p.cli_id = c.id group by c.id",
                "|select id, sum(cant) over w as s, row_number() over w as n from ped window w as (partition by cli_id order by id)",
                "|select id from cli where nombre = any (array['beto', 'David']) and id <> all (array[1, 2])",
                "|select id from ped where fecha between timestamp '2024-01-01 00:00:00' and timestamp '2024-02-29 23:59:59'",
                "|select id, case when activo then puntos else null end as a, activo = true as b, activo and puntos > 1 as c, not activo as d from cli",
                "|select id, activo::text as t, saldo > 5 as g, peso > 5 as h, peso * 1.5 as i from cli",
                "my|select a.id as x, b.id as y from cli a full join (select id from ped where id > 3) b on a.id = b.id",
                "|select id from cli intersect select cli_id from ped",
                "|select id from cli except select cli_id from ped",
            ],
            _ => vec![
                "|select id, nombre || ' <' || correo || '>' as a, id || '-' || estado as b, nombre || nace as c from cli",
                "|select id, iif(activo, 'sí', 'no') as a, ifnull(puntos, -1) as p from cli",
                "|select id, cant / 2 as entera, cant / 2.0 as mitad, peso_v / 3 as t from ped join (select id as cid, peso as peso_v from cli) x on cid = id",
                "|select cli_id, avg(cant) as mc, avg(total) as m, sum(pagado) as pagados from ped group by cli_id",
                "|select id, strftime('%Y', nace) as a, strftime('%Y-%m', alta) as b, strftime('%d/%m/%Y %H:%M:%S', alta) as c, cast(strftime('%m', nace) as text) as d from cli",
                "|select id, date(alta) as a, datetime(nace) as b, date(nace, '+7 days') as c, datetime(alta, '-90 minutes') as d, date(alta, 'start of month') as e, date(alta, 'start of month', '+1 month', '-1 day') as f, date(nace, 'start of year') as g from cli",
                "|select id from cli where alta < datetime('now') and nace < date('now', '-7 days') and alta < datetime('now', 'localtime', '-1 days')",
                "|select cli_id, group_concat(ref, ',' order by ref) as r, group_concat(distinct ref order by ref) as d, group_concat(ref, ' / ' order by id desc) as s from ped group by cli_id",
                "|select id, puntos is null as a, puntos is 10 as b, puntos is not 10 as c from cli",
                "|select id, length(nombre) as c, instr(correo, '@') as e, substr(correo, instr(correo, '@') + 1) as g from cli",
                "|select id, max(puntos, 3) as a, min(puntos, id) as b from cli",
                "|select id, cast(puntos as text) as a, cast(saldo as integer) as b, cast(puntos as real) as e from cli",
                "|select id from cli where nombre glob 'C*' or nombre glob '?avid'",
                "|select id from cli where nombre like '%\\%%' escape '\\'",
                "!|select id, puntos from cli order by puntos nulls last, id desc",
                "|select c.id, p.total from cli c join ped p using (id)",
                "|select id, activo == 1 as a, puntos != 7 as b, activo = 0 as c from cli",
                "|select strftime('%Y', fecha) as a, count(*) from ped group by a",
                "|select id, count(*) filter (where pagado) over (partition by cli_id) as n from ped",
                "|select \"id\", [nombre], `puntos` from cli where 1 = 1",
                "|select id from cli intersect select cli_id from ped",
                "my|select id, trim(ref, 'A') as t, rtrim(ref, '12') as r from ped where ref is null",
            ],
        });
        l
    }

    async fn rows(c: &mut Conn, v: &str, cols: &[Col]) -> Res<Vec<Vec<Cell>>> {
        let r = c.run(&format!("select * from {v}"), usize::MAX).await?;
        let k = |k: &Option<Kind>| k.clone().unwrap_or(Kind::Other);
        Ok(r.rows.into_iter().map(|r| r.into_iter().zip(cols).map(|(v, c)| mixed::canon(&k(&c.s), &k(&c.t), v)).collect()).collect())
    }
    /// Iguales, salvo las últimas cifras si la traducción ya avisó de ello.
    pub(super) fn alike(a: &Cell, b: &Cell, loose: bool, half: bool) -> bool {
        let f = |c: &Cell| c.text().and_then(|s| s.parse::<f64>().ok());
        a.text() == b.text() || matches!((f(a), f(b)), (Some(x), Some(y)) if x == y || loose && (x - y).abs() <= 1e-9 * x.abs().max(1.0) || half && (x - y).abs() < 0.011)
    }

    pub(super) async fn context(a: &mut Conn, da: &str, b: &mut Conn, db: &str) -> Ctx {
        let mut x = Ctx::new(a.engine(), b.engine());
        x.dbs = (da.into(), db.into());
        x.enums = (translate::enums(a).await.unwrap(), translate::enums(b).await.unwrap());
        let (ta, tb) = (schema::tables(a, da).await.unwrap(), schema::tables(b, db).await.unwrap());
        x.there = tb.iter().map(|t| (t.schema.clone(), t.name.clone())).collect();
        for t in &ta {
            if let Some(d) = tb.iter().find(|d| d.name == t.name) {
                x.table((&t.schema, &t.name), &t.columns, (&d.schema, &d.name), &d.columns);
            }
        }
        x
    }


    /// Trampas: cada vista se rechaza o da lo mismo, pero nunca otra cosa en silencio.
    fn traps(k: &str) -> Vec<String> {
        let all = [
        r####"select id, (puntos + 1) * 2 % 5 as a, -puntos - -3 as b, - (puntos - 1) as c, 10 - (puntos - 2) as d from cli"####,
        r####"select id from cli where activo and puntos > 1 or saldo < 0 and not activo"####,
        r####"select id, (puntos > 0) = (id > 1) as a, not (puntos > 0) as b, puntos > 0 or null as c, puntos > 0 and null as d from cli"####,
        r####"select id, case when activo then 1 else 0 end as a, case when puntos > 0 then saldo else 0 end as b, case when puntos > 0 then id end as c from cli"####,
        r####"select id, coalesce(saldo, 0) as a, coalesce(saldo, puntos, 0) as b, coalesce(puntos, saldo) as c, coalesce(peso, 0) as d from cli"####,
        r####"select sum(puntos) as a, sum(saldo) as b, sum(peso) as c, min(peso) as d, max(saldo) as e, count(saldo) as f, count(distinct activo) as g from cli"####,
        r####"select sum(cant) as n from ped where id > 1000"####,
        r####"select count(*) as n from ped where total > 1000 having count(*) = 0"####,
        r####"select id, sum(cant) over (order by dia) as a, count(dia) over (order by dia desc) as b, first_value(id) over (order by dia, id) as c, last_value(id) over (order by dia, id) as d, row_number() over (order by dia desc, id) as e from ped"####,
        r####"select id, lag(dia) over (order by id) as a, lead(total, 2) over (order by id) as b, lag(pagado, 1) over (order by id) as c, ntile(2) over (order by id) as d from ped"####,
        r####"select id, round(peso, 1) as a, round(saldo * 1.5, 1) as c from cli"####,
        r####"select id, 7 % 3 as a, -7 % 3 as b, 7 % -3 as c, 2 * 3 + 4 as d, 2 + 3 * 4 as e, (2 + 3) * 4 as f, 10 - 4 - 3 as g from cli"####,
        r####"select id, nota = '' as a, nota <> '' as b, correo is null and nota = '' as c from cli"####,
        r####"select id from cli where nombre = 'beto' or nombre in ('David', 'Íñigo Ñandú')"####,
        r####"select id from cli where nombre like '%\_%' or nombre like '%ñ%'"####,
        r####"select id as "a b", puntos as "select", nombre as "Ñ" from cli"####,
        r####"select x."a b" from (select id as "a b" from cli) x"####,
        r####"select id from cli where (select count(*) from ped where cli_id = cli.id) > 1"####,
        r####"select a.id, b.cli_id from cli a left join (select distinct cli_id from ped where cli_id is not null) b on a.id = b.cli_id where b.cli_id is null"####,
        r####"select c.id, p.id as p, q.id as q from cli c left join ped p on p.cli_id = c.id left join ped q on q.id = p.id and q.pagado"####,
        r####"select c.id, p.id as p from cli c left join (ped p join cli d on d.id = p.cli_id) on p.cli_id = c.id"####,
        r####"select 1 as uno, 'a' as dos, null as tres"####,
        r####"select max(alta) as a, min(nace) as b, max(visto) as c from cli"####,
        r####"select id from cli where nace = '2000-02-29' or nace <> '1970-01-01' and nace > '1986-01-01'"####,
        r####"select id from cli where alta between '2024-01-31 00:00:00' and '2024-03-31 05:06:07'"####,
        r####"select id from cli where nace < alta"####,
        r####"select id, nace is null as a, coalesce(nace, '2020-01-01') as b from cli"####,
        r####"select cli_id, max(case when pagado then total end) as a, count(case when pagado then 1 end) as b from ped group by cli_id"####,
        r####"select pagado, count(*) as n from ped group by pagado"####,
        r####"select activo, estado, count(*) as n from cli group by activo, estado"####,
        r####"select estado, count(*) as n from cli group by estado having max(puntos) > 0"####,
        r####"select max(estado) as a, min(nombre) as b from cli"####,
        r####"select id from cli order by estado, id"####,
        r####"select id, total from ped union all select id, puntos from cli"####,
        r####"select id, nombre from cli union all select id, null from ped"####,
        r####"select id, activo from cli union select id, pagado from ped"####,
        r####"select id, estado from cli union select id, nombre from cli"####,
        r####"select id from cli union (select id from ped union all select id from ped)"####,
        r####"select id from ped union all select id from cli union select 3"####,
        r####"select total * cant as a, total + cant as b, total - 1 as c, total * total as d from ped"####,
        r####"select id, puntos * 1.5 as a, puntos + 0.5 as b, peso * 2 as c, peso + saldo as d, peso * puntos as e from cli"####,
        r####"select id, abs(-5) as a, abs(peso) as b, nullif(nombre, 'beto') as c, nullif(saldo, 0) as d, nullif(activo, true) as e from cli"####,
        r####"select id from cli where activo = true and puntos is not null"####,
        r####"select id from cli where (activo and puntos > 0) is not true"####,
        r####"select id, saldo > puntos as a, saldo = 0 as b, saldo in (0, 1500.5) as c, peso > 0.1 as d, peso = 0.1 as e from cli"####,
        r####"select id, substr(nombre, 2, 0) as a, substr(nombre, 100) as b, substr(nombre, 1, 100) as c, replace(nombre, ' ', '') as d, replace(nombre, 'a', '*') as e from cli"####,
        r####"select p.* from ped p where p.total = (select max(total) from ped)"####,
        r####"with a as (select id, puntos from cli where activo), b as (select a.id, a.puntos * 2 as d from a) select b.*, a.puntos from b join a on a.id = b.id"####,
        r####"select n.id, n.k from (select id, row_number() over (partition by cli_id order by total desc, id) as k from ped) n where n.k = 1"####,
        r####"select id from cli c where puntos >= (select avg(cant) from ped p where p.cli_id = c.id)"####,
        r####"select avg(cant) as a, avg(total) as b from ped"####,
        r####"select sum(cant) / count(*) as a, sum(total) / count(*) as b from ped"####,
        r####"select cant / 3 as a, total / 3 as b, (cant + 1) / 2 as c, cant * 1.0 / 3 as d from ped"####,
        r####"select id from ped where cant / 2 > 1"####,
        r####"select id from ped where total / 3 > 30"####,
        r####"select id, 1 / 2 as a, 1.0 / 2 as b, 10 / 4 * 2 as c from cli"####,
        r####"select id, upper(nombre) as a, lower(nombre) as b from cli where id in (1, 3, 5)"####,
        r####"select id, cast(id as decimal(10,2)) as a, cast(total as decimal(8,1)) as b from ped"####,
        r####"select id, nombre from cli where nombre > 'C' and nombre < 'E'"####,
        r####"select nombre from cli order by nombre desc"####,
        r####"select id, -saldo as a, +puntos as b, - -puntos as c from cli"####,
        r####"select id from cli where not exists (select 1 from ped where cli_id = cli.id and total > 100) and id <> 3"####,
        r####"select id, pagado = false as a, pagado <> true as b, pagado in (true, false) as c from ped"####,
        r####"select count(*) as n from cli, ped"####,
        r####"select id, ref from ped where ref = 'AB1' or ref < 'AB2'"####,
        r####"select distinct ref from ped order by ref"####,
        r####"select coalesce(ref, 'x') as a, count(*) as n from ped group by coalesce(ref, 'x')"####,
        r####"select id, (id > 1) + 1 as a from cli"####,
        r####"select id, sum(id > 1) as n from cli group by id"####,
        r####"select id, puntos, puntos as puntos2 from cli where puntos = '10'"####,
        ];
        let own: &[&str] = match k {
            "my" => &[
        r####"select id, 5/2*2 as a, 1/3*3 as b, (total/cant)*cant as c, total/cant/3 as d, 1/(cant/3) as e from ped"####,
        r####"select id, puntos/0 is null as a, -7 div 2 as b, -7 % 3 as c, mod(-7,3) as d, puntos div 0 as e, puntos % 0 as f from cli"####,
        r####"select id, round(-2.5) as a, round(2.5) as b, round(saldo) as c, round(saldo, -1) as d from cli"####,
        r####"select id, round(peso) as a from cli"####,
        r####"select sum(puntos)/count(*) as a, avg(puntos) as b, sum(saldo)/count(*) as c, avg(saldo*2) as d, round(avg(saldo), 2) as e from cli"####,
        r####"select id, ifnull(correo,'')='' as a, nota=' ' as b, concat('$', saldo) as c, concat(puntos+1,'x') as d from cli"####,
        r####"select id, case when activo = 1 then 'a' else 0 end as a from cli"####,
        r####"select id, activo = 2 as a, activo in (0,1) as b, activo between 0 and 1 as c, activo > 0 as d, activo <= 0 as e from cli"####,
        r####"select id, not puntos as a, puntos and 1 as b, puntos is true as c, if(puntos,'s','n') as d, puntos or 0 as e from cli"####,
        r####"select id from cli where puntos"####,
        r####"select id, '2' + 3 as a from cli"####,
        r####"select id from cli where puntos = '10abc'"####,
        r####"select id from cli where alta > '2024-01-31'"####,
        r####"select id from cli where date(alta) = '2024-01-31' or alta between '2024-02-01' and '2024-03-31'"####,
        r####"select id from cli where nace < now() and nace = date(nace)"####,
        r####"select year(alta)*100+month(alta) as p, count(*) as n from cli group by year(alta)*100+month(alta)"####,
        r####"select count(distinct year(fecha)) as n, count(distinct date(fecha)) as d from ped"####,
        r####"select id from cli order by id limit 2,1"####,
        r####"select distinct year(fecha) as y from ped order by 1 desc"####,
        r####"select distinct year(fecha) as y from ped order by y"####,
        r####"select id, exists(select 1 from ped where cli_id=cli.id) as a, id in (1,2) as b from cli"####,
        r####"select id, 'a\b' as a, 'tab\tx' as b, 'q\'q' as c, "dq" as d from cli"####,
        r####"select id, left(nombre,0) as a, right(nombre,99) as b, trim(both 'a' from nombre) as c, trim(leading 'A' from nombre) as d from cli"####,
        r####"select id, substring(nombre,-3) as a from cli"####,
        r####"select estado, id, rank() over (partition by estado order by saldo desc) as r from cli"####,
        r####"select id from ped where ref = 'ab1'"####,
        r####"select cli_id, sum(total) as t from ped group by cli_id with rollup"####,
        r####"select cli_id, group_concat(id order by id separator '') as a, group_concat(cant) as b from ped group by cli_id"####,
        r####"select id, if(1,2,3) as a, true as b, 1=1 as c, false as d from cli"####,
        r####"select id, date_add(date_add(alta, interval 1 month), interval 1 month) as a, date_add('2024-01-31', interval 1 month) as b, date_add(alta, interval 1.5 day) as c from cli"####,
        r####"select id, date_add(date_add(alta, interval 1 month), interval 1 month) as a, date_sub(nace, interval 1 year) as b, nace + interval 5 hour as c, alta + interval -3 day as d from cli"####,
        r####"select id, total % 3 as a from ped"####,
        r####"select id, floor(-20.25) as a, ceil(total/cant) as b, floor(cant/2) as c, round(cant/3,2) as d from ped"####,
        r####"select id, dayofweek(alta) as a, hour(visto) as b, date(visto) as c, date_format(visto,'%Y-%m-%d') as d, year(visto) as e from cli"####,
        r####"select id, date_format(nace, '%Y-%m-01') as a, date_format(alta, '%H') as b, date_format(alta, '%j') as c, date_format(alta, 'x%%y') as d, date_format(alta, '%T') as e from cli"####,
        r####"select id, concat(nombre) as a, concat(nombre, null) as b, concat_ws('-', null, nombre) as c, concat_ws(null, nombre, 'x') as d, concat(pagado_, estado) as e from (select cli.*, activo as pagado_ from cli) z"####,
        r####"select id, timestampdiff(year, nace, alta) as a from cli"####,
        r####"select id, unix_timestamp(alta) as a from cli"####,
        r####"select id, format(saldo, 2) as a from cli"####,
        r####"select id, field(estado, 'fijo', 'baja') as a from cli"####,
        r####"select id, estado + 0 as a from cli"####,
        r####"select id, nombre + 0 as a from cli"####,
        r####"select id, bit_count(puntos) as a from cli"####,
        r####"select id, puntos & 3 as a, puntos << 1 as b from cli"####,
        r####"select id, cast(nota as signed) as a from cli"####,
        r####"select id, cast(puntos as unsigned) as a from cli"####,
        r####"select id, cast(saldo as signed) as a, cast(saldo as decimal(10,0)) as b, cast('12' as signed) as c from cli"####,
        r####"select id, nombre collate utf8mb4_bin as a from cli"####,
        r####"select id, binary nombre = 'BETO' as a from cli"####,
        r####"select id, saldo from cli where saldo = '1500.50'"####,
        r####"select id, last_day(nace) as a, last_day(alta) = '2024-02-29' as b, dayname(nace) as c from cli"####,
        r####"select id, last_day(nace) as a, quarter(alta) as b, datediff(now(), alta) >= 0 as c from cli"####,
        r####"select id, coalesce(date(alta), curdate()) as a, coalesce(visto, alta) as b from cli"####,
        r####"select id, greatest(saldo, 5) as a, least(id, 3, puntos) as b, greatest(nace, '1990-01-01') as c from cli"####,
        r####"select id, greatest(saldo, 5) as a, least(id, 3, puntos) as b, greatest(alta, '2024-02-01 00:00:00') as c from cli"####,
        r####"select id, sum(total) over (partition by year(fecha) order by fecha) as a, avg(cant) over (partition by cli_id) as b from ped"####,
        r####"select id from cli where concat(nombre, '%') like 'beto%' or nombre like concat('%', estado, '%')"####,
        r####"select id from cli where nombre like 'BET%'"####,
        r####"select id from cli where correo regexp 'uno|dos'"####,
        r####"select id from cli where nota <=> null or estado <=> 'fijo'"####,
        r####"select id, strcmp(nombre,'a') as a from cli"####,
        r####"select id, space(3) as a, char(65) as b, ascii(nombre) as c, hex(id) as d from cli"####,
        r####"select id, rand() as a from cli where id < 0"####,
        r####"select id, @@version as a from cli"####,
        r####"select id, uuid() as a from cli where id < 0"####,
        r####"select id, version() as a from cli"####,
        r####"select id, if(activo, nombre, id) as a from cli"####,
        r####"select id, sum(distinct cant) as a, std(cant) as b from ped group by id"####,
        r####"select cli_id, sum(distinct cant) as a, avg(distinct cant) as b, bit_or(cant) as c from ped group by cli_id"####,
        r####"select cli_id, sum(distinct cant) as a from ped group by cli_id"####,
        r####"select id, pagado, cli_id from ped group by id"####,
        r####"select id, instr(nombre, 'A') as a, replace(nombre, 'A', 'x') as b, locate('A', nombre) as c from cli"####,
        r####"select id, date(alta) - interval 1 day as a, adddate(nace, 5) as b, datediff(date(alta), '2024-01-01') as c from cli"####,
            ],
            "pg" => &[
        r####"select id, puntos/2.0 as a, -7/2 as b, puntos::numeric/3 as c, (puntos/2)::text as d, id/2*2 as e from cli"####,
        r####"select sum(puntos)/count(*) as a, avg(puntos) as b, avg(saldo) as c, avg(peso) as d from cli"####,
        r####"select id, round(-2.5) as a, round(2.5) as b, round(peso) as c, round(saldo) as d, round(saldo, -1) as e from cli"####,
        r####"select id, (2.5)::int as a, (-2.5)::int as b, saldo::bigint as c, (saldo/2)::int as d from cli"####,
        r####"select id, (2.5::float8)::int as a, peso::int as b from cli where id < 5"####,
        r####"select id, saldo::text as a from cli"####,
        r####"select id, 'a\b' as a, E'x\ty' as b, $$do'l$$ as c, U&'\0041' as d from cli"####,
        r####"select id, 'a\b' as a, E'x\ty' as b, $$do'l$$ as c from cli"####,
        r####"select id, activo || '' as a, activo::text as b, puntos || '%' as c, nombre || null as d from cli"####,
        r####"select id, alta - alta as a from cli"####,
        r####"select id, age(alta) as a from cli"####,
        r####"select id, alta::time as a from cli"####,
        r####"select id, coalesce(activo, false) as a, activo is not true as b, activo is not null as c, not activo is null as d, activo and null as e, min(activo::int) as f from cli group by id"####,
        r####"select a.id, a.activo = p.pagado as x, a.activo <> p.pagado as y, a.activo > p.pagado as z from cli a join ped p on p.id = a.id"####,
        r####"select id, saldo::int % 3 as a, saldo % 3 as b from cli"####,
        r####"select id, saldo::int % 3 as a from cli"####,
        r####"select id, 2 ^ 3 as a from cli"####,
        r####"select id, puntos & 1 as a from cli"####,
        r####"select distinct on (cli_id) id, cli_id from ped order by cli_id, id"####,
        r####"select c.id, x.t from cli c, lateral (select sum(total) as t from ped p where p.cli_id = c.id) x"####,
        r####"select g from generate_series(1, 3) g"####,
        r####"select array_agg(id) as a from cli"####,
        r####"select * from (values (1, 'a'), (2, 'b')) t(x, y)"####,
        r####"select id from cli order by id fetch first 2 rows only"####,
        r####"select id, nombre collate "C" as a from cli"####,
        r####"select id, extract(epoch from alta) as a from cli"####,
        r####"select id, date_part('year', alta) as a, date_part('hour', alta) + 1 as b from cli"####,
        r####"select id, substring(nombre from 2 for 3) as a, substring(nombre for 2) as b, overlay(nombre placing 'x' from 1) as c from cli"####,
        r####"select id, substring(nombre from 2 for 3) as a, substring(nombre for 2) as b, trim(both 'a' from nombre) as c, trim(leading 'An' from nombre) as d from cli"####,
        r####"select id, substr(nombre, -1) as a from cli"####,
        r####"select id, substr(nombre, -1, 4) as a from cli"####,
        r####"select cli_id, string_agg(id::text, ',' order by id) as a, string_agg(ref, '' order by ref desc) as b from ped group by cli_id having bool_and(pagado)"####,
        r####"select id, lag(puntos) over (order by puntos) as a, sum(puntos) over (order by puntos range between unbounded preceding and current row) as b, bool_or(activo) over (order by id) as c from cli"####,
        r####"with m as materialized (select id from cli) select * from m"####,
        r####"select id, nace + interval '1 mon 3 days' as a, alta + interval '1 mon 3 days 4 hours' as b, alta - interval '1 week' as c, interval '2 hours' + alta as d from cli"####,
        r####"select id, nace + interval '1 day' > alta as a, nace = alta as b, (nace + 1) = '1990-03-01' as c from cli"####,
        r####"select id, alta::date as a, visto::date as b, date(alta) as c, alta::timestamptz as d from cli"####,
        r####"select id, alta::date as a, visto::date as b, nace::timestamptz as d from cli"####,
        r####"select id, to_char(saldo, '999.99') as a from cli"####,
        r####"select id, to_char(visto, 'YYYY-MM-DD') as a, to_char(alta, 'HH24:MI') as b, to_char(alta, 'YYYYMMDD') as c, to_char(alta, 'IYYY-IW') as d from cli"####,
        r####"select id, to_char(visto, 'YYYY-MM-DD') as a, to_char(alta, 'HH24:MI') as b, to_char(alta, 'YYYYMMDD') as c, to_char(alta, 'DDD') as d from cli"####,
        r####"select id, date_trunc('week', alta) as a from cli"####,
        r####"select id, date_trunc('quarter', alta) as a from cli"####,
        r####"select id, date_trunc('month', visto) as a from cli"####,
        r####"select id, coalesce(puntos::text, 'sin') as a, coalesce(saldo, 0)::numeric(10,1) as b from cli"####,
        r####"select id, case when puntos > 0 then 'x' end || 'y' as a, concat(nombre, null) as b, concat(activo) as c from cli"####,
        r####"select count(*) filter (where activo) as a, sum(puntos) filter (where activo) as b, avg(puntos) filter (where activo) as c, string_agg(nombre, ',' order by id) filter (where activo) as d, min(nombre) filter (where not activo) as e from cli"####,
        r####"select id, greatest(puntos, 3) as a from cli"####,
        r####"select id, least(id, 3) as a, greatest(id, 2.5) as b, greatest(nombre, 'b') as c from cli"####,
        r####"select id, least(id, 3) as a, greatest(id, 2.5) as b from cli"####,
        r####"select id from cli where nombre similar to 'A%'"####,
        r####"select id from cli where nombre ~ '^A' or nombre !~* 'z$'"####,
        r####"select id from cli where nombre like 'A%' and nombre like '%' || 'z'"####,
        r####"select id from cli where nombre like 'ana%'"####,
        r####"select id from cli where nombre ilike 'ANA%'"####,
        r####"select id from cli where nombre ilike 'íñ%'"####,
        r####"select id from cli where id = any (select cli_id from ped)"####,
        r####"select id from cli where id > all (select cant from ped where cant < 3)"####,
        r####"select id from cli where (id, activo) in (select cli_id, pagado from ped)"####,
        r####"select id from cli where (id, puntos) = (1, 10)"####,
        r####"select id, now() - alta as a from cli"####,
        r####"select id, current_user as a from cli"####,
        r####"select id, random() as a from cli where id < 0"####,
        r####"select id, md5(nombre) as a from cli"####,
        r####"select id, saldo * peso as a, saldo * 1.5::float8 as b, peso / 3 as c, peso / puntos as d from cli where puntos <> 0"####,
        r####"select id, sqrt(id) as a, power(id, 2) as b, exp(id) as c, ln(id) as d from cli"####,
        r####"select id, cbrt(id) as a from cli"####,
        r####"select id, nota like '%\\%' as a, nota like 'a%b' as b from cli"####,
        r####"select id, visto > '2024-01-15' as a from cli"####,
        r####"select id, visto = alta as a from cli"####,
        r####"select id, 1e3 as a, 1.50 as b, .5 as c, 12345678901 as d from cli"####,
        r####"select id, sum(cant) as a, sum(cant)::int as b, count(*)::int as c, sum(total)::int as d from ped group by id"####,
        r####"select id, justify_days(interval '40 days') as a from cli"####,
        r####"select id from cli tablesample system (100)"####,
        r####"select id, puntos from cli where puntos::text = '10' or puntos::text like '-%'"####,
            ],
            _ => &[
        r####"select id, puntos / 0 as a, puntos % 0 as b, 1 / 2 as c, 1 / 2.0 as d from cli"####,
        r####"select id, '5' + 1 as a from cli"####,
        r####"select id, total / cant as a from ped"####,
        r####"select id, cast('12ab' as integer) as a from cli"####,
        r####"select id, cast(nota as integer) as a from cli"####,
        r####"select id from cli where nombre like 'ana%'"####,
        r####"select id from cli where nombre like 'íñ%'"####,
        r####"select id, typeof(puntos) as a from cli"####,
        r####"select total(cant) as a from ped"####,
        r####"select printf('%d', id) as a from cli"####,
        r####"select strftime('%s', alta) as a from cli"####,
        r####"select julianday(alta) as a from cli"####,
        r####"select max(total) as a, id from ped"####,
        r####"select id from cli where nombre = "beto""####,
        r####"select id, round(peso) as a, round(peso, 1) as b, round(puntos) as c, round(2.5) as d, round(saldo * 1.5, 1) as e from cli"####,
        r####"select id, substr(nombre, -2) as a from cli"####,
        r####"select id, substr(nombre, 0, 2) as a from cli"####,
        r####"select min(nombre) as a, max(nombre) as b from cli"####,
        r####"select id from cli order by id limit -1 offset 2"####,
        r####"select id from cli order by id limit 1, 2"####,
        r####"select id, id || '' as a, activo || '' as b from cli"####,
        r####"select id, saldo || '' as a from cli"####,
        r####"select id, true as a, false as b, puntos and activo as c, not puntos as d, puntos or 0 as e from cli"####,
        r####"select id, cast(saldo * 10 as integer) as a, cast(peso as integer) as b, cast(-2.7 as integer) as c from cli"####,
        r####"select id, saldo % 3 as a, peso % 2 as b from cli"####,
        r####"select sum(saldo) / count(*) as a, sum(cant_) as b from (select saldo, id as cant_ from cli)"####,
        r####"select rowid as r from cli"####,
        r####"select id, puntos from cli order by 2, 1"####,
        r####"select estado, count(*) as n from cli group by 1"####,
        r####"select estado as e, count(*) as n from cli group by e having n > 1"####,
        r####"select id from ped where fecha > '2024-01-31'"####,
        r####"select id from ped where date(fecha) = '2024-01-31' or strftime('%Y', fecha) = '2023'"####,
        r####"select id from ped where fecha like '2024%'"####,
        r####"select id from cli where nace = date(alta) or nace < date(alta, '-1 days')"####,
        r####"select id from cli where nace < alta"####,
        r####"select id, case when puntos > 0 then 1 else 'a' end as a from cli"####,
        r####"select id, date(alta, '+1 month') as a from cli"####,
        r####"select id, date(alta, '+1 month', 'floor') as a from cli"####,
        r####"select id, date(nace, '-1 year') as a from cli"####,
        r####"select id, date(alta, 'start of month', '+1 month') as a, date(alta, 'start of year', '+1 year', '-1 day') as b from cli"####,
        r####"select id, datetime(alta, '+1 day', '+2 hours') as a, date(nace, 'weekday 0') as b from cli"####,
        r####"select id, datetime(alta, '+1 day', '+2 hours') as a, time(alta) as b from cli"####,
        r####"select id, datetime(alta, '+1 day', '+2 hours') as a, date(alta, '+36 hours') as b, date(nace, '+36 hours') as c from cli"####,
        r####"select id, strftime('%H:%M', alta) as a, strftime('%w', nace) as b, strftime('%j', nace) as c, strftime('%Y%m%d', alta) as d, strftime('%W', nace) as e from cli"####,
        r####"select id, strftime('%H:%M', alta) as a, strftime('%j', nace) as c, strftime('%Y%m%d', alta) as d, cast(strftime('%Y', nace) as integer) as e from cli"####,
        r####"select id, coalesce(puntos, 'x') as a from cli"####,
        r####"select id, max(puntos, saldo) as a from cli"####,
        r####"select id, max(saldo, 0) as a, max(peso, 0) as b from cli"####,
        r####"select id, nombre is 'beto' as a, nombre is not null as b, nota isnull as c, nota notnull as d from cli"####,
        r####"select id, hex(nombre) as a, quote(nombre) as b, unicode(nombre) as c from cli"####,
        r####"select id, json_extract('{"a":1}', '$.a') as a from cli"####,
        r####"select id, count(*) over (order by id rows 1 preceding) as a, sum(cant) over (order by dia, id groups between 1 preceding and current row) as b from ped"####,
        r####"select id, count(*) over (order by id rows 1 preceding) as a from ped"####,
        r####"select id, cant & 1 as a, ~cant as b from ped"####,
        r####"select id, nombre collate nocase as a from cli"####,
        r####"select id, abs(saldo) as a, abs(puntos) as b, -5 / 2 as c, cant / -2 as d from ped join (select id as i, saldo, puntos from cli) on i = id"####,
        r####"select id from cli where id in (1, '2')"####,
        r####"select id from cli where nombre in (select ref from ped) or 'beto' = nombre"####,
        r####"select id, avg(cant) as a, sum(total) as b from ped group by id"####,
        r####"select id, length(nota) as a, length(puntos) as b from cli"####,
        r####"select id, instr(nombre, 'a') > 0 as a, trim(nota) = '' as b, ltrim(nota) || '|' as c from cli"####,
        r####"select id, datetime('now') > alta as a, date('now') > nace as b, current_timestamp > alta as c, current_date > nace as d from cli"####,
            ],
        };
        let quote = |q: &str| if k == "my" { q.replace('"', "`").replace("`dq`", "'dq'") } else { q.to_string() };
        all.iter().map(|q| quote(q)).chain(own.iter().map(|q| if k == "my" { quote(q) } else { q.to_string() })).map(|q| format!("?|{q}")).collect()
    }
    async fn tour(ka: &str, kb: &str, hard: bool) -> usize {
        let (na, nb) = (format!("{ka}_{kb}_a{}", u8::from(hard)), format!("{ka}_{kb}_b{}", u8::from(hard)));
        let (Some((mut a, da)), Some((mut b, db))) = (fresh(ka, &na).await, fresh(kb, &nb).await) else { return 0 };
        for q in seed(ka) {
            a.exec(q).await.unwrap_or_else(|m| panic!("{q}: {m}"));
        }
        let o: transfer::Options = serde_json::from_str(r#"{"only":[],"structure":true,"data":true,"exists":"append","create":false,"dry":false}"#).unwrap();
        transfer::copy(&mut Side { db: &da, c: &mut a }, &mut Side { db: &db, c: &mut b }, &o, &std::env::temp_dir(), &Default::default(), &|_| Ok(())).await.unwrap_or_else(|m| panic!("{m:?}"));
        let mut bad = vec![];
        let l: Vec<String> = if hard { traps(ka) } else { views(ka).into_iter().map(Into::into).collect() };
        a.exec("create view v1 as select id, nombre from cli").await.unwrap();
        for (i, q) in l.iter().enumerate() {
            let q = q.split_once('|').unwrap().1;
            if let Err(m) = a.exec(&format!("create view w{i:03} as {q}")).await {
                if hard {
                    println!("ORIGEN {q}: {m}");
                } else {
                    bad.push(format!("ORIGEN {q}: {m}"));
                }
            }
        }
        let ma = model(&mut Side { db: &da, c: &mut a }).await.unwrap();
        Side { db: &db, c: &mut b }.prepare().await.unwrap();
        let mut x = context(&mut a, &da, &mut b, &db).await;
        let list: Vec<_> = ma.views.iter().map(|v| (v.0.clone(), v.1.clone(), v.3.clone())).collect();
        let done = x.views(&list);
        let mut made = vec![];
        for (i, r) in done {
            let (_, name, from) = &list[i];
            let (flags, text) = name.strip_prefix('w').map_or(("", ""), |n| l[n.parse::<usize>().unwrap()].split_once('|').unwrap());
            let d = match r {
                Err(m) if flags.contains(kb) || hard => {
                    println!("{ka}→{kb} no: {text}\n      {m}");
                    continue;
                }
                Err(m) => {
                    bad.push(format!("RECHAZADA {m}\n   {from}"));
                    continue;
                }
                Ok(_) if flags.contains(kb) => {
                    bad.push(format!("ACEPTADA {text}"));
                    continue;
                }
                Ok(d) => d,
            };
            if std::env::var("CASTORSIN_SHOW").is_ok() {
                println!("{ka}→{kb} {text}\n{}\n   {:?}", d.sql, d.notes);
            }
            if let Err(m) = b.exec(&d.sql).await {
                bad.push(format!("CREAR {m}\n   {}", d.sql));
                continue;
            }
            let (ra, rb) = (rows(&mut a, name, &d.cols).await, rows(&mut b, name, &d.cols).await);
            let (mut ra, mut rb) = match (ra, rb) {
                (Ok(a), Ok(b)) => (a, b),
                (a, b) => {
                    bad.push(format!("LEER {:?} {:?}\n   {}", a.err(), b.err(), d.sql));
                    continue;
                }
            };
            if !flags.contains('!') {
                ra.sort_by_key(|r| format!("{r:?}"));
                rb.sort_by_key(|r| format!("{r:?}"));
            }
            let loose = d.notes.iter().any(|n| n.contains("cifras"));
            let half = d.notes.iter().any(|n| n.contains("mitad"));
            if ra.len() != rb.len() || ra.iter().zip(&rb).any(|(x, y)| x.len() != y.len() || !x.iter().zip(y).all(|(x, y)| alike(x, y, loose, half))) {
                let diff: Vec<_> = ra.iter().zip(&rb).filter(|(x, y)| format!("{x:?}") != format!("{y:?}")).take(3).collect();
                // Una diferencia avisada vale; una callada, no
                if hard && ["mayúsculas", "mitad", "zona horaria"].iter().any(|w| d.notes.iter().any(|n| n.contains(w))) {
                    println!("AVISADA {text}\n      {diff:?}");
                    made.push((name.clone(), d));
                    continue;
                }
                bad.push(format!("FILAS {} y {}: {diff:?}\n   {text}\n   {}\n   {:?}", ra.len(), rb.len(), d.sql, d.notes));
            }
            made.push((name.clone(), d));
        }
        let mb = model(&mut Side { db: &db, c: &mut b }).await.unwrap();
        for (i, (name, d)) in made.iter().enumerate() {
            let Some(v) = mb.views.iter().find(|v| v.1 == *name) else { continue };
            if !x.same(&d.sql, &v.3) {
                bad.push(format!("FORMA\n   {}\n   {}\n   {}", v.3, x.canon(&d.sql), x.canon(&v.3)));
            }
            // Ninguna se confunde con otra
            for (other, _) in made.iter().skip(i + 1) {
                if let Some(o) = mb.views.iter().find(|v| v.1 == *other) {
                    if x.same(&d.sql, &o.3) {
                        bad.push(format!("CONFUNDE\n   {}\n   {}", d.sql, o.3));
                    }
                }
            }
        }
        let n = made.len();
        println!("{ka}→{kb}: {n} vistas de {}", list.len());
        drop((a, b));
        clean(ka, &na).await;
        clean(kb, &nb).await;
        assert!(bad.is_empty(), "{ka}→{kb}: {} fallos\n{}", bad.len(), bad.join("\n\n"));
        n
    }


    fn cols(l: &[(&str, &str, bool)]) -> Vec<Column> {
        l.iter().map(|c| Column { name: c.0.into(), ty: c.1.into(), nullable: c.2, pk: c.0 == "id", ..Default::default() }).collect()
    }
    /// Una tabla «t» en los dos lados, sin servidores.
    fn small(from: Engine, to: Engine) -> Ctx {
        let make = |e: Engine| match e {
            Mysql => cols(&[("id", "int", false), ("a", "int", true), ("b", "tinyint(1)", true), ("s", "varchar(20)", true), ("d", "date", true), ("m", "decimal(10,2)", true)]),
            Postgres => cols(&[("id", "integer", false), ("a", "integer", true), ("b", "boolean", true), ("s", "character varying(20)", true), ("d", "date", true), ("m", "numeric(10,2)", true)]),
            Sqlite => cols(&[("id", "integer", false), ("a", "int", true), ("b", "boolean", true), ("s", "varchar(20)", true), ("d", "date", true), ("m", "decimal(10,2)", true)]),
        };
        let schema = |e| if e == Postgres { "public" } else { "" };
        let mut c = Ctx::new(from, to);
        c.table((schema(from), "t"), &make(from), (schema(to), "t"), &make(to));
        c
    }

    #[test]
    fn dialect_pieces() {
        let l = |e, s: &str| lex(e, s).unwrap().into_iter().map(|t| t.t).collect::<Vec<_>>();
        assert_eq!(l(Mysql, r"'a\'b' 'c''d' -- x"), [T::Str("a'bc'd".into())]);
        assert_eq!(l(Mysql, r"_utf8mb4'x\%y'"), [T::Str(r"x\%y".into())]);
        assert_eq!(l(Postgres, r"'a\b' E'a\\b' $x$it's$x$"), [T::Str(r"a\b".into()), T::Str(r"a\b".into()), T::Str("it's".into())]);
        assert_eq!(l(Postgres, "a::text $1"), [T::Word("a".into()), T::Op("::".into()), T::Word("text".into()), T::Var("$1".into())]);
        assert_eq!(l(Sqlite, "[a b] == \"c\"\"d\""), [T::Name("a b".into()), T::Op("=".into()), T::Name("c\"d".into())]);
        // Lo que MySQL lee como escape sigue siéndolo al salir
        assert!(small(Mysql, Postgres).select(r"select concat(s, 'a\\b') as x from t").unwrap().sql.contains(r#""t"."s" || E'a\\b'"#));
    }

    #[test]
    fn dialect_exprs() {
        let go = |f, t, q: &str| small(f, t).select(q).map(|d| d.sql.replace(['"', '`', '\n'], " ").split_whitespace().collect::<Vec<_>>().join(" "));
        for (f, t, q, want) in [
            (Mysql, Postgres, "select a / 2 as x from t", "round( t . a ::numeric / 2, 4)"),
            (Mysql, Postgres, "select a from t where b", "WHERE t . b"),
            (Mysql, Postgres, "select a from t where a", "WHERE t . a <> 0"),
            (Mysql, Postgres, "select a from t where b = 1", "t . b = TRUE"),
            (Mysql, Postgres, "select a from t where s || b", "ERR usa un texto como condición"),
            (Postgres, Mysql, "select a / 2 as x from t", "t . a DIV 2"),
            (Postgres, Mysql, "select s || 'x' as x from t", "CONCAT( t . s , 'x')"),
            (Sqlite, Mysql, "select a / 2 as x from t", "t . a DIV 2"),
            (Mysql, Sqlite, "select s from t order by a", "ORDER BY t . a"),
            (Mysql, Postgres, "select s from t order by a", "ORDER BY t . a NULLS FIRST"),
            (Postgres, Mysql, "select s from t order by a", "ORDER BY t . a IS NULL, t . a"),
            (Mysql, Postgres, "select otra(a) from t", "ERR usa OTRA() con 1 valor"),
            (Mysql, Postgres, "select a from nada", "ERR usa «nada»"),
            (Mysql, Postgres, "select a, count(*) from t", "ERR lee «a» sin agrupar"),
            (Mysql, Sqlite, "select s from t where s regexp 'a'", "ERR busca con una expresión regular"),
            (Mysql, Postgres, "select a from t where s = 1", "ERR compara un texto con un número"),
            (Mysql, Postgres, "select json_extract(s, '$.a') from t", "ERR lee datos JSON"),
            (Mysql, Postgres, "select timestampdiff(year, d, now()) from t", "ERR usa TIMESTAMPDIFF()"),
            (Mysql, Postgres, "select a from t for update", "ERR "),
            (Mysql, Postgres, "select a from t; drop table t", "ERR "),
            (Postgres, Sqlite, "select distinct on (a) a from t", "ERR usa DISTINCT ON"),
            (Sqlite, Postgres, "select a from t where s = \"x\"", "ERR usa «x»"),
        ] {
            let r = go(f, t, q).unwrap_or_else(|m| format!("ERR {m}"));
            assert!(if want.starts_with("ERR") { r.starts_with(want) } else { r.contains(want) }, "{q}\n  {r}\n  {want}");
        }
        // Dentro de un trigger o una rutina
        let mut c = small(Mysql, Postgres);
        c.row("NEW", "NEW", ("", "t")).unwrap();
        c.var("total", "v_total", Kind::Int(4), Kind::Int(4));
        assert_eq!(c.expr("NEW.b AND total > new.a", Want::Cond).unwrap().sql, r#"NEW."b" AND v_total > NEW."a""#);
        assert_eq!(c.expr("1", Want::Into(&Kind::Bool, &Kind::Bool)).unwrap().sql.to_uppercase(), "TRUE");
        assert!(c.expr("@x + 1", Want::Any).is_err());
        c.forget();
        assert!(c.expr("total", Want::Any).is_err());
    }

    /// Dos definiciones distintas nunca dan la misma forma.
    #[test]
    fn dialect_same() {
        let my = small(Postgres, Mysql);
        let pg = small(Mysql, Postgres);
        let li = small(Mysql, Sqlite);
        for (a, c) in [
            ("a > 1", "a >= 1"), ("a > 1", "a > 2"), ("a + 1 = 2", "a - 1 = 2"), ("a = 1 and b", "a = 1 or b"), ("a = 1", "a <> 1"), ("a is null", "a is not null"), ("s = 'x'", "s = 'X'"), ("s = 'x'", "s = 'x '"),
            ("s like 'x%'", "s like '%x'"), ("a in (1, 2)", "a in (1, 3)"), ("a in (1, 2)", "a not in (1, 2)"), ("coalesce(a, 0) = 1", "coalesce(a, 1) = 1"), ("not (a = 1 and b)", "not (a = 1) and b"), ("a - (a - 1) = 1", "a - a - 1 = 1"),
            ("a between 1 and 2", "a between 2 and 1"), ("a = id", "id = id"), ("a < id", "id < a"), ("case when b then 1 else 2 end = 1", "case when b then 2 else 1 end = 1"), ("m = 1.5", "m = 1.50001"), ("s is null or b", "s is null"),
            ("round(m, 1) = 1", "round(m, 2) = 1"), ("upper(s) = 'A'", "lower(s) = 'A'"), ("cast(m as decimal(5,1)) = 1", "cast(m as decimal(5,2)) = 1"), ("exists (select 1 from t x where x.id = t.a)", "exists (select 1 from t x where x.a = t.id)"),
        ] {
            for x in [&my, &pg, &li] {
                let v = |w: &str| format!("create view v as select id from t where {w}");
                assert!(!x.same(&v(a), &v(c)), "{a} y {c}: {}", x.canon(&v(a)));
                assert!(x.same(&v(a), &v(a)));
            }
        }
        for (a, c) in [
            ("select a from t", "select b from t"), ("select a from t", "select a as z from t"), ("select a from t", "select distinct a from t"), ("select a, b from t", "select b, a from t"), ("select a from t limit 1", "select a from t limit 2"),
            ("select a from t order by a", "select a from t order by a desc"), ("select a from t order by a", "select a from t"), ("select a from t union select id from t", "select a from t union all select id from t"),
            ("select x.a from t x join t y on x.id = y.a", "select x.a from t x left join t y on x.id = y.a"), ("select x.a from t x left join t y on x.id = y.a", "select y.a from t x left join t y on x.id = y.a"),
            ("select count(a) as n from t", "select count(*) as n from t"), ("select count(a) as n from t", "select count(distinct a) as n from t"), ("select sum(a) as n from t group by b", "select sum(a) as n from t group by id"),
            ("select sum(a) over (order by id) as n from t", "select sum(a) over (order by a) as n from t"), ("select sum(a) as n from t group by b having sum(a) > 1", "select sum(a) as n from t group by b"),
            ("select a from t union select id from t union all select a from t", "select a from t union select id from t union select a from t"),
        ] {
            for x in [&my, &pg, &li] {
                let (a, c) = (format!("create view v as {a}"), format!("create view v as {c}"));
                assert!(!x.same(&a, &c), "{a}\n{c}\n{}", x.canon(&a));
            }
        }
        // Y las que solo cambian en la escritura, sí
        assert!(pg.same("create view v as select id from t where a in (1, 2) and s like 'x%'", "CREATE VIEW public.v AS SELECT t.id\n FROM t WHERE (t.a = ANY (ARRAY[1, 2])) AND t.s::text ~~ 'x%'::text;"));
        assert!(my.same("create view v as select id from t where not (a > 1)", "CREATE ALGORITHM=UNDEFINED DEFINER=`x`@`y` SQL SECURITY DEFINER VIEW `v` AS select `t`.`id` AS `id` from `t` where (`t`.`a` <= 1)"));
    }
    macro_rules! tours {
        ($($n:ident $a:literal $b:literal)*) => { $(#[tokio::test] async fn $n() { let n = tour($a, $b, false).await; assert!(n == 0 || n >= 40); tour($a, $b, true).await; })* };
    }
    tours! { dialect_my_pg "my" "pg" dialect_my_li "my" "li" dialect_pg_my "pg" "my" dialect_pg_li "pg" "li" dialect_li_my "li" "my" dialect_li_pg "li" "pg" }
}
