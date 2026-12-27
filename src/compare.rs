//! Comparación de dos bases y sincronización de la segunda (B) con la primera (A).
use crate::{
    db::{Cell, Col, Conn, Engine, Ev, Res},
    ddl::{self, ident, lit, qualified, Change},
    io::{self, dump_lit},
    mixed,
    routines::{self, Found},
    schema::{self, Column, TableRef},
    sqlite, transfer,
    translate::{self, Kind},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    hash::{DefaultHasher, Hash, Hasher},
    path::Path,
};

pub struct Side<'a> {
    pub db: &'a str,
    pub c: &'a mut Conn,
}

impl Side<'_> {
    fn table(&self, schema: &str, name: &str) -> TableRef {
        TableRef { db: self.db.into(), schema: schema.into(), name: name.into() }
    }

    /// Misma zona horaria y formatos en los dos lados, para comparar valores y no su presentación.
    pub async fn prepare(&mut self) -> Res<()> {
        let _ = self.c.exec("ROLLBACK").await; // por si una operación anterior quedó a medias
        match self.c.engine() {
            Engine::Mysql => {
                for s in ["SET time_zone = '+00:00'", "SET FOREIGN_KEY_CHECKS = 1", "SET sql_mode = 'NO_AUTO_VALUE_ON_ZERO,STRICT_ALL_TABLES,ALLOW_INVALID_DATES'"] {
                    self.c.exec(s).await?;
                }
            }
            Engine::Postgres => self.c.exec("SET TIME ZONE 'UTC'; SET datestyle = 'ISO'; SET intervalstyle = 'postgres'; SET bytea_output = 'hex'").await?,
            Engine::Sqlite => {}
        }
        Ok(())
    }

    /// Lectura estable aunque otros escriban mientras tanto.
    pub async fn snapshot(&mut self) -> Res<()> {
        let s = match self.c.engine() {
            Engine::Mysql => "START TRANSACTION WITH CONSISTENT SNAPSHOT",
            Engine::Postgres => "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY",
            Engine::Sqlite => "BEGIN",
        };
        self.c.exec(s).await
    }
}

// ---------------------------------------------------------------- estructura

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Part {
    pub kind: String,
    pub name: String,
    pub def: String,
    norm: String,
}
impl Part {
    pub fn new(kind: &str, name: &str, def: String) -> Part {
        Part { kind: kind.into(), name: name.into(), norm: def.clone(), def }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Tab {
    pub schema: String,
    pub name: String,
    pub parts: Vec<Part>,
    pub cols: Vec<Column>,
    pub fks: Vec<schema::ForeignKey>,
    pub create: Vec<String>,
    pub owned: Vec<(String, String)>,
}

/// Estructura completa de una base. Se guarda tal cual en las versiones: cambiar sus campos exige seguir leyendo las antiguas.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Model {
    pub tables: Vec<Tab>,
    /// (esquema, nombre, materializada, sentencia)
    pub views: Vec<(String, String, bool, String)>,
    pub triggers: Vec<schema::Trigger>,
    pub enums: Vec<(String, Vec<String>)>,
    /// PostgreSQL: (vista, objeto que usa), cada uno con su esquema.
    uses: Vec<((String, String), (String, String))>,
    /// `None` en las versiones guardadas antes de que se leyeran: no se sabe si había rutinas.
    #[serde(default)]
    pub routines: Option<Found>,
}

impl Model {
    /// Vistas que dependen de un objeto, también a través de otras: PostgreSQL no deja cambiar sus columnas mientras existan.
    pub fn dependents(&self, schema: &str, name: &str) -> Vec<&(String, String, bool, String)> {
        let mut hit: HashSet<(String, String)> = HashSet::from([(schema.into(), name.into())]);
        while let Some((v, _)) = self.uses.iter().find(|(v, u)| hit.contains(u) && !hit.contains(v)) {
            hit.insert(v.clone());
        }
        self.views.iter().filter(|v| (v.0 != schema || v.1 != name) && hit.contains(&(v.0.clone(), v.1.clone()))).collect()
    }
}

/// Diferencia concreta dentro de un objeto. `a` y `b` son las definiciones de cada lado.
#[derive(Clone, Debug, Serialize)]
pub struct Diff {
    pub kind: String,
    pub name: String,
    pub a: Option<String>,
    pub b: Option<String>,
    /// Campo de B cuyos datos desaparecen, o que se recortan o redondean con el tipo nuevo.
    pub loses: bool,
    /// Lo que solo existe en A y hace falta igualar también.
    pub needs: Option<Need>,
    /// Lo demás que hace falta, si es más de una cosa.
    pub also: Vec<Need>,
}

/// Tabla, vista, rutina o tipo de A, con el esquema y el nombre de su `Item`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Need {
    /// «table», «view», «procedure», «function» o «type».
    pub kind: &'static str,
    pub schema: String,
    pub name: String,
    /// La tabla ya está en B y solo le falta este campo.
    pub column: Option<String>,
}
impl Need {
    pub fn new(kind: &'static str, schema: &str, name: &str) -> Need {
        Need { kind, schema: schema.into(), name: name.into(), column: None }
    }
}
pub fn text_diff(kind: &str, name: &str, a: Option<String>, b: Option<String>) -> Vec<Diff> {
    vec![Diff { kind: kind.into(), name: name.into(), a, b, loses: false, needs: None, also: vec![] }]
}

/// Cómo queda una tabla de B tras su cambio, para comprobar las relaciones antes de tocar nada.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct After {
    pub schema: String,
    pub name: String,
    pub gone: bool,
    /// (campo, tipo)
    pub cols: Vec<(String, String)>,
    pub fks: Vec<schema::ForeignKey>,
}
impl After {
    pub fn new<'a>(schema: &str, name: &str, cols: impl Iterator<Item = &'a Column>, fks: &[schema::ForeignKey]) -> After {
        After { schema: schema.into(), name: name.into(), gone: false, cols: cols.map(|c| (c.name.clone(), c.ty.clone())).collect(), fks: fks.to_vec() }
    }
    fn ty(&self, col: &str) -> Option<&String> {
        self.cols.iter().find(|c| c.0.eq_ignore_ascii_case(col)).map(|c| &c.1)
    }
    fn is(&self, schema: &str, name: &str) -> bool {
        self.schema == schema && self.name.eq_ignore_ascii_case(name)
    }
}

/// Sentencia de la sincronización. Se ejecutan por fase; una `weak` cede ante otra con la misma clave.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Stmt {
    pub phase: u8,
    pub sql: String,
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub weak: bool,
    /// MySQL: ajustes de sesión que necesita.
    #[serde(default)]
    pub before: Vec<String>,
    /// MySQL: devuelve lo que otra sentencia borró para hacer sitio a esta, si esta falla. En las que quitan una relación, la vuelve a crear si falla alguna posterior.
    #[serde(default)]
    pub undo: Vec<String>,
    /// Puede depender de otra posterior: si falla, se repite tras las demás.
    #[serde(default)]
    pub needs: bool,
    /// En la primera sentencia de cada tabla.
    #[serde(default)]
    pub after: Option<After>,
    /// Tablas y vistas de B que usa lo que se crea, con los campos que aún faltan: (esquema, nombre, campos).
    #[serde(default)]
    pub uses: Vec<(String, String, Vec<String>)>,
    /// Claves de las rutinas que usa y que B aún no tiene.
    #[serde(default)]
    pub asks: Vec<String>,
    /// Claves de lo que en B usa lo que se quita: tiene que cambiar o quitarse también.
    #[serde(default)]
    pub users: Vec<String>,
}

pub fn st(phase: u8, sql: impl Into<String>) -> Stmt {
    Stmt { phase, sql: sql.into(), ..Default::default() }
}

#[derive(Debug, Serialize)]
pub struct Item {
    pub kind: &'static str,
    pub schema: String,
    pub name: String,
    /// add: falta en B; drop: sobra en B; change: distinto.
    pub status: &'static str,
    pub diffs: Vec<Diff>,
    pub stmts: Vec<Stmt>,
    /// Borra una tabla o una columna con sus datos.
    pub loses: bool,
    pub note: String,
}

#[derive(Debug, Serialize)]
pub struct Shape {
    pub items: Vec<Item>,
    /// Tablas de A, cuyos datos se pueden comparar.
    pub tables: Vec<(String, String)>,
    /// Lo que no se ha podido comparar y por qué.
    pub notes: Vec<String>,
    /// Entre motores distintos: objetos que no se pueden comparar ni se tocan.
    pub skipped: Vec<Skipped>,
}

#[derive(Debug, Serialize)]
pub struct Skipped {
    /// «a» o «b».
    pub side: &'static str,
    pub kind: String,
    pub schema: String,
    pub name: String,
    /// Motivo, si se sabe.
    pub why: Option<String>,
}

/// Diferencias elegidas de una tabla: (`Diff::kind`, `Diff::name`).
#[derive(Debug, Deserialize)]
pub struct Only {
    pub schema: String,
    pub name: String,
    pub parts: Vec<(String, String)>,
}

pub fn stale(name: &str) -> String {
    format!("La estructura de «{name}» cambió desde que se comparó. Vuelve a comparar.")
}

/// Nombre para una sentencia. Sin la base: se ejecutan ya conectados a B.
pub fn sql_name(e: Engine, s: &str, n: &str) -> String {
    if e == Engine::Sqlite { ident(e, n) } else { qualified(e, &TableRef { db: String::new(), schema: s.into(), name: n.into() }) }
}

/// Primer identificador entre acentos graves.
fn tick(s: &str) -> String {
    let Some(p) = s.find('`') else { return String::new() };
    let mut out = String::new();
    let mut it = s[p + 1..].chars().peekable();
    while let Some(c) = it.next() {
        if c == '`' && it.next_if_eq(&'`').is_none() {
            break;
        }
        out.push(c);
    }
    out
}

/// MySQL 5.7 escribe int(11) y MySQL 8 int: es el mismo tipo.
fn no_width(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(p) = rest.find("int(") {
        let after = &rest[p + 4..];
        let n = after.bytes().take_while(u8::is_ascii_digit).count();
        out += &rest[..p + 3];
        let boolean = rest[..p].ends_with("tiny") && &after[..n] == "1";
        rest = if n > 0 && after[n..].starts_with(')') && !boolean && !after.contains("zerofill") { &after[n + 1..] } else { &rest[p + 3..] };
    }
    out + rest
}

/// SHOW CREATE TABLE da una definición exacta por línea.
fn my_parts(sql: &str) -> Vec<Part> {
    let mut out = vec![];
    for l in sql.lines().skip(1) {
        let d = l.trim().trim_end_matches([',', ';']);
        if let Some(o) = d.strip_prefix(')') {
            let def = o.split_whitespace().filter(|w| !w.starts_with("AUTO_INCREMENT=")).collect::<Vec<_>>().join(" ");
            out.push(Part { kind: "options".into(), name: String::new(), norm: def.clone(), def });
            break;
        }
        let kind = if d.starts_with('`') {
            "column"
        } else if d.starts_with("PRIMARY KEY") {
            "primary"
        } else if d.starts_with("CONSTRAINT") && d.contains("` FOREIGN KEY (") {
            "fk"
        } else if d.starts_with("CONSTRAINT") {
            "check"
        } else {
            "index"
        };
        out.push(Part { kind: kind.into(), name: if kind == "primary" { String::new() } else { tick(d) }, def: d.into(), norm: if kind == "column" { no_width(d) } else { d.into() } });
    }
    out
}

pub async fn model(s: &mut Side<'_>) -> Res<Model> {
    s.prepare().await?;
    let e = s.c.engine();
    if e == Engine::Mysql {
        // Si la base ya no existe, information_schema la daría por vacía e igualar borraría la otra
        s.c.exec(&format!("USE {}", ident(e, s.db))).await?;
    }
    let all = schema::tables(s.c, s.db).await?;
    let cat = if e == Engine::Postgres { Some(schema::pg_catalog(s.c, None).await?) } else { None };
    let mut tables = vec![];
    for t in all {
        let r = s.table(&t.schema, &t.name);
        let (mut parts, mut create, mut owned) = (vec![], vec![], vec![]);
        match e {
            Engine::Mysql => {
                let sql = schema::ddl(s.c, &r, false, &t.columns).await?;
                parts = my_parts(&sql);
                create.push(sql.trim_end_matches(';').to_string());
            }
            Engine::Postgres => {
                let p = schema::pg_parts_of(cat.as_ref().unwrap(), &r, &t.columns);
                for ((name, def), c) in p.cols.iter().zip(&t.columns) {
                    let def = if c.comment.is_empty() { def.clone() } else { format!("{def} -- {}", c.comment) };
                    parts.push(Part { kind: "column".into(), name: name.clone(), norm: def.clone(), def });
                }
                for (list, kind) in [(&p.constraints, "check"), (&p.indexes, "index"), (&p.fks, "fk")] {
                    for (n, def, _) in list {
                        let kind = if def.starts_with("PRIMARY KEY") { "primary" } else { kind };
                        parts.push(Part { kind: kind.into(), name: n.clone(), norm: def.clone(), def: def.clone() });
                    }
                }
                create = p.create.iter().map(|x| x.trim_end_matches(';').to_string()).collect();
                owned = p.owned;
            }
            Engine::Sqlite => {
                for (kind, sql) in schema::sqlite_sql(s.c, &t.name).await? {
                    match kind.as_str() {
                        "table" => {
                            // Una tabla virtual no tiene campos que leer: se compara entera
                            let (segs, tail) = sqlite::segments(&sql).unwrap_or_else(|_| (vec![], sql.clone()));
                            for (col, kind, def) in segs {
                                let norm = sqlite::canon(&def);
                                let kind = match kind.as_str() {
                                    _ if !col.is_empty() => "column",
                                    "PRIMARY" => "primary",
                                    "FOREIGN" => "fk",
                                    _ => "check",
                                };
                                parts.push(Part { kind: kind.into(), name: if col.is_empty() { norm.clone() } else { col }, def, norm });
                            }
                            parts.push(Part { kind: "options".into(), name: String::new(), norm: sqlite::canon(&tail), def: tail });
                            create.insert(0, sql);
                        }
                        "index" => {
                            let name = c_name(s.c, &sql).await?;
                            parts.push(Part { kind: "index".into(), name, norm: sqlite::canon(&sql), def: sql.clone() });
                            create.push(sql);
                        }
                        _ => {}
                    }
                }
            }
        }
        tables.push(Tab { schema: t.schema, name: t.name, parts, cols: t.columns, fks: t.fks, create, owned });
    }
    let mut views = vec![];
    let mut objs: Vec<_> = schema::objects(s.c, s.db).await?.into_iter().filter(|o| o.view).collect();
    if e == Engine::Postgres {
        // Por orden de creación: una vista puede usar otra anterior
        let order = s.c.texts("SELECT n.nspname, c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind IN ('v','m') ORDER BY c.oid").await?;
        objs.sort_by_key(|o| order.iter().position(|r| r[0].as_deref() == Some(&o.schema) && r[1].as_deref() == Some(&o.name)));
    }
    for o in objs {
        let r = s.table(&o.schema, &o.name);
        let mut sql = schema::ddl(s.c, &r, true, &[]).await?;
        if e == Engine::Mysql {
            sql = schema::mysql_view(sql);
        }
        if e == Engine::Sqlite {
            // ddl() añade detrás los triggers INSTEAD OF, que aquí van aparte
            sql = schema::sqlite_sql(s.c, &o.name).await?.into_iter().find(|x| x.0 == "view").map(|x| x.1).unwrap_or_default();
        }
        let solid = o.note == "materializada";
        if solid {
            // Los índices de una vista materializada se pierden al recrearla: van con ella
            for r in s.c.texts(&format!("SELECT pg_get_indexdef(indexrelid) FROM pg_index WHERE indrelid = {}::regclass ORDER BY 1", lit(e, &qualified(e, &r)))).await? {
                sql = format!("{};\n\n{}", sql.trim_end_matches(';'), r[0].as_deref().unwrap_or_default());
            }
        }
        views.push((o.schema, o.name, solid, sql.trim_end_matches(';').to_string()));
    }
    let triggers = schema::triggers(s.c).await?;
    let (mut enums, mut uses) = (vec![], vec![]);
    if e == Engine::Postgres {
        for r in s.c.texts("SELECT DISTINCT vn.nspname, v.relname, un.nspname, u.relname FROM pg_depend d JOIN pg_rewrite r ON r.oid = d.objid JOIN pg_class v ON v.oid = r.ev_class JOIN pg_namespace vn ON vn.oid = v.relnamespace JOIN pg_class u ON u.oid = d.refobjid JOIN pg_namespace un ON un.oid = u.relnamespace WHERE d.classid = 'pg_rewrite'::regclass AND d.refclassid = 'pg_class'::regclass AND r.ev_class <> d.refobjid AND un.nspname NOT IN ('pg_catalog', 'information_schema') ORDER BY 1, 2, 3, 4").await? {
            let [a, b, c, d] = [0, 1, 2, 3].map(|i| r[i].clone().unwrap_or_default());
            uses.push(((a, b), (c, d)));
        }
        // La función se nombra con sus argumentos, así que no se confunde con una tabla
        for r in s.c.texts("SELECT DISTINCT vn.nspname, v.relname, pn.nspname, p.proname || '(' || coalesce((SELECT string_agg(format_type(t, NULL), ', ' ORDER BY o) FROM unnest(p.proargtypes) WITH ORDINALITY x(t, o)), '') || ')' FROM pg_depend d JOIN pg_rewrite r ON r.oid = d.objid JOIN pg_class v ON v.oid = r.ev_class JOIN pg_namespace vn ON vn.oid = v.relnamespace JOIN pg_proc p ON p.oid = d.refobjid JOIN pg_namespace pn ON pn.oid = p.pronamespace WHERE d.classid = 'pg_rewrite'::regclass AND d.refclassid = 'pg_proc'::regclass AND pn.nspname <> 'pg_catalog' ORDER BY 1, 2, 3, 4").await? {
            let [a, b, c, d] = [0, 1, 2, 3].map(|i| r[i].clone().unwrap_or_default());
            uses.push(((a, b), (c, d)));
        }
        for r in s.c.texts("SELECT t.oid::regtype::text, json_agg(l.enumlabel ORDER BY l.enumsortorder) FROM pg_type t JOIN pg_enum l ON l.enumtypid = t.oid GROUP BY t.oid ORDER BY 1").await? {
            enums.push((r[0].clone().unwrap_or_default(), serde_json::from_str(r[1].as_deref().unwrap_or("[]")).unwrap_or_default()));
        }
    }
    let found = routines::list(s.c).await?;
    // MariaDB enseña las secuencias también como tablas
    tables.retain(|t| e != Engine::Mysql || !found.list.iter().any(|r| r.kind == "sequence" && r.name == t.name));
    Ok(Model { tables, views, triggers, enums, uses, routines: Some(found) })
}

async fn c_name(c: &mut Conn, sql: &str) -> Res<String> {
    let r = c.texts(&format!("SELECT name FROM sqlite_master WHERE sql = {}", lit(Engine::Sqlite, sql))).await?;
    Ok(r.first().and_then(|r| r[0].clone()).unwrap_or_default())
}

fn diffs(a: &[Part], b: &[Part], fold: bool) -> Vec<Diff> {
    let same = |x: &Part, y: &Part| x.kind == y.kind && (x.name == y.name || fold && x.name.eq_ignore_ascii_case(&y.name));
    let mut out = vec![];
    for x in a {
        let y = b.iter().find(|y| same(x, y));
        if y.map_or(true, |y| y.norm != x.norm) {
            out.push(Diff { kind: x.kind.clone(), name: x.name.clone(), a: Some(x.def.clone()), b: y.map(|y| y.def.clone()), loses: false, needs: None, also: vec![] });
        }
    }
    for y in b.iter().filter(|y| !a.iter().any(|x| same(x, y))) {
        out.push(Diff { kind: y.kind.clone(), name: y.name.clone(), a: None, b: Some(y.def.clone()), loses: y.kind == "column", needs: None, also: vec![] });
    }
    out
}

/// Valor con el que rellenar un campo obligatorio que en B no existía o era NULL.
fn filler(e: Engine, c: &Column) -> Option<String> {
    if let Some(d) = c.default.as_ref().filter(|_| !c.generated) {
        return Some(d.clone());
    }
    let t = c.ty.to_ascii_lowercase();
    let has = |k: &[&str]| k.iter().any(|k| t.contains(k));
    Some(
        match () {
            _ if t.ends_with("[]") => "'{}'",
            _ if has(&["json"]) => "'{}'",
            _ if has(&["interval"]) => "'0'",
            _ if has(&["bool"]) => "false",
            _ if has(&["int", "num", "dec", "real", "float", "double", "money", "bit"]) => "0",
            _ if has(&["char", "text", "blob", "binary", "bytea"]) => "''",
            _ if has(&["timestamp", "datetime"]) => "CURRENT_TIMESTAMP",
            _ if t == "date" => if e == Engine::Mysql { "'1970-01-01'" } else { "CURRENT_DATE" },
            _ if has(&["time"]) => "'00:00:00'",
            _ if t == "uuid" => "gen_random_uuid()",
            _ if t == "year" => "1970",
            _ => return None,
        }
        .into(),
    )
}

/// Un campo que pasa a obligatorio no puede tener NULL.
fn fill_nulls(e: Engine, q: &str, a: &Tab, b: &Tab, name: &str) -> Option<Stmt> {
    let (x, y) = (a.cols.iter().find(|c| c.name == name)?, b.cols.iter().find(|c| c.name == name)?);
    if x.nullable || !y.nullable || x.generated {
        return None;
    }
    let c = ident(e, name);
    Some(st(4, format!("UPDATE {q} SET {c} = {} WHERE {c} IS NULL", filler(e, x)?)))
}

fn my_change(q: &str, a: &Tab, b: &Tab, ds: &[Diff]) -> Vec<Stmt> {
    let e = Engine::Mysql;
    let (mut drop, mut add, mut out) = (vec![], vec![], vec![]);
    for d in ds {
        let n = ident(e, &d.name);
        match d.kind.as_str() {
            "column" => match (&d.a, &d.b) {
                (Some(x), None) => {
                    let i = a.cols.iter().position(|c| c.name == d.name).unwrap_or(0);
                    let at = if i == 0 { "FIRST".into() } else { format!("AFTER {}", ident(e, &a.cols[i - 1].name)) };
                    add.push(format!("ADD COLUMN {x} {at}"));
                }
                (Some(x), Some(_)) => {
                    out.extend(fill_nulls(e, q, a, b, &d.name));
                    add.push(format!("MODIFY COLUMN {x}"));
                }
                _ => drop.push(format!("DROP COLUMN {n}")),
            },
            "options" => add.extend(d.a.clone()),
            "fk" => {
                if let Some(x) = &d.b {
                    out.push(Stmt { undo: vec![format!("ALTER TABLE {q} ADD {x}")], ..st(0, format!("ALTER TABLE {q} DROP FOREIGN KEY {n}")) });
                }
                // Sin definición queda vacía y anula a quien quisiera recrearla
                out.push(Stmt { key: fk_key(q, &d.name), ..st(7, d.a.as_ref().map(|x| format!("ALTER TABLE {q} ADD {x}")).unwrap_or_default()) });
            }
            k => {
                if d.b.is_some() {
                    drop.push(match k {
                        "primary" => "DROP PRIMARY KEY".into(),
                        "index" => format!("DROP INDEX {n}"),
                        _ => format!("DROP CONSTRAINT {n}"),
                    });
                }
                if let Some(x) = &d.a {
                    add.push(format!("ADD {x}"));
                }
            }
        }
    }
    if ds.iter().any(|d| d.kind == "options") {
        // Las columnas sin COLLATE propio heredan el de la tabla solo al redefinirlas
        for c in a.cols.iter().filter(|c| !c.collation.is_empty() && b.cols.iter().any(|x| x.name == c.name) && !ds.iter().any(|d| d.kind == "column" && d.name == c.name)) {
            add.extend(a.parts.iter().find(|p| p.kind == "column" && p.name == c.name).map(|p| format!("MODIFY COLUMN {}", p.def)));
        }
    }
    drop.extend(add);
    if !drop.is_empty() {
        out.push(st(5, format!("ALTER TABLE {q} {}", drop.join(", "))));
    }
    out
}

fn sequences(q: &str, a: &Tab, only: Option<&str>) -> Vec<Stmt> {
    a.owned
        .iter()
        .filter(|o| only.map_or(true, |n| n == o.1))
        .flat_map(|(s, c)| [st(1, format!("CREATE SEQUENCE IF NOT EXISTS {s}")), st(6, format!("ALTER SEQUENCE {s} OWNED BY {q}.{}", ident(Engine::Postgres, c)))])
        .collect()
}

fn fk_key(q: &str, name: &str) -> String {
    format!("fk {q}.{name}")
}

/// Definición de una columna de PostgreSQL sin el comentario que se le añade para compararla.
fn no_comment(t: &Tab, p: &Part) -> String {
    let c = t.cols.iter().find(|c| c.name == p.name).map_or("", |c| &c.comment);
    p.def.strip_suffix(&format!(" -- {c}")).unwrap_or(&p.def).to_string()
}

fn pg_change(t: &TableRef, a: &Tab, b: &Tab, ds: &[Diff], enums: &[(String, Vec<String>)]) -> Res<Vec<Stmt>> {
    let e = Engine::Postgres;
    let q = qualified(e, t);
    // Un campo calculado se quita antes de tocar los que usa y se añade después
    let (mut first, mut out, mut last) = (vec![], vec![], vec![]);
    for d in ds {
        let n = ident(e, &d.name);
        if d.kind == "column" {
            let (x, y) = (a.cols.iter().find(|c| c.name == d.name), b.cols.iter().find(|c| c.name == d.name));
            if y.is_some() && (x.is_none() || x.unwrap().generated || y.unwrap().generated) {
                let to = if y.unwrap().generated { &mut first } else { &mut out };
                to.push(st(5, format!("ALTER TABLE {q} DROP COLUMN {n}")));
            }
            let Some(x) = x else { continue };
            out.extend(sequences(&q, a, Some(&d.name)));
            match y.filter(|y| !y.generated && !x.generated) {
                Some(y) => {
                    out.extend(fill_nulls(e, &q, a, b, &d.name));
                    // «generated always» y «by default» solo se distinguen en la definición
                    if y != x {
                        out.extend(ddl::plan(e, &Change::ChangeColumn { table: t.clone(), old: y.clone(), new: x.clone() })?.into_iter().map(|s| {
                            // Un enumerado solo se convierte en otro pasando por texto
                            let from_enum = enums.iter().any(|t| t.0 == y.base_ty);
                            st(5, if from_enum { s.replace(&format!(" USING {n}::"), &format!(" USING {n}::text::")) } else { s })
                        }));
                    } else {
                        let kind = if d.a.as_deref().unwrap_or("").contains("GENERATED ALWAYS") { "ALWAYS" } else { "BY DEFAULT" };
                        out.push(st(5, format!("ALTER TABLE {q} ALTER COLUMN {n} SET GENERATED {kind}")));
                    }
                }
                None => {
                    let out = if x.generated { &mut last } else { &mut out };
                    let def = a.parts.iter().find(|p| p.kind == "column" && p.name == d.name).map(|p| no_comment(a, p)).unwrap_or_default();
                    let fill = filler(e, x).filter(|_| !x.nullable && !x.auto && !x.generated && x.default.is_none());
                    match fill {
                        Some(f) => {
                            out.push(st(5, format!("ALTER TABLE {q} ADD COLUMN {def} DEFAULT {f}")));
                            out.push(st(5, format!("ALTER TABLE {q} ALTER COLUMN {n} DROP DEFAULT")));
                        }
                        None => out.push(st(5, format!("ALTER TABLE {q} ADD COLUMN {def}"))),
                    }
                    if !x.comment.is_empty() {
                        out.push(st(5, format!("COMMENT ON COLUMN {q}.{n} IS {}", lit(e, &x.comment))));
                    }
                }
            }
            continue;
        }
        let (gone, new) = if d.kind == "fk" { (0, 7) } else { (4, 6) };
        if d.b.is_some() {
            // Un índice o clave de una columna eliminada desaparece con ella, así que se quita antes
            out.push(st(gone, if d.kind == "index" { format!("DROP INDEX {}", qualified(e, &TableRef { name: d.name.clone(), ..t.clone() })) } else { format!("ALTER TABLE {q} DROP CONSTRAINT {n}") }));
        }
        let key = if d.kind == "fk" { fk_key(&q, &d.name) } else { String::new() };
        // Sin definición queda una sentencia vacía que anula a quien quisiera recrear esta clave
        let sql = d.a.as_ref().map(|x| if d.kind == "index" { x.clone() } else { format!("ALTER TABLE {q} ADD CONSTRAINT {n} {x}") }).unwrap_or_default();
        out.push(Stmt { phase: new, sql, key, weak: false, ..Default::default() });
    }
    // Las claves primarias van antes que las foráneas de otras tablas gracias a la fase
    first.append(&mut out);
    first.append(&mut last);
    Ok(first)
}

fn lite_change(a: &Tab, b: &Tab, ds: &[Diff], triggers: &[schema::Trigger]) -> Res<Vec<Stmt>> {
    if ds.iter().all(|d| d.kind == "index") {
        return Ok(ds
            .iter()
            .flat_map(|d| d.b.iter().map(|_| st(4, format!("DROP INDEX {}", ident(Engine::Sqlite, &d.name)))).chain(d.a.iter().map(|x| st(6, x.clone()))).collect::<Vec<_>>())
            .collect());
    }
    let mut out: Vec<Stmt> = sqlite::rebuild(&b.name, &a.create[0], &b.cols, &a.cols, &a.create[1..])?.into_iter().map(|s| st(5, s)).collect();
    // Al reconstruir la tabla se pierden sus triggers
    out.extend(triggers.iter().filter(|t| t.table == b.name).map(|t| Stmt { phase: 9, sql: t.create[0].clone(), key: format!("trigger {}", t.name), weak: true, ..Default::default() }));
    Ok(out)
}

/// Sentencias que dejan la tabla `o` de B como `t`, y un aviso si hace falta.
pub fn alter(e: Engine, t: &Tab, o: &Tab, ds: &[Diff], mb: &Model) -> (Vec<Stmt>, String) {
    let q = sql_name(e, &t.schema, &t.name);
    let (mut stmts, mut note) = match e {
        Engine::Mysql => Ok(my_change(&q, t, o, ds)),
        Engine::Postgres => pg_change(&TableRef { db: String::new(), schema: t.schema.clone(), name: t.name.clone() }, t, o, ds, &mb.enums),
        Engine::Sqlite => lite_change(t, o, ds, &mb.triggers),
    }
    .map_or_else(|m| (vec![], format!("Hay que cambiarla a mano. {m}")), |s| (s, String::new()));
    if e == Engine::Mysql {
        // MySQL no deja cambiar el tipo de un campo que está en una relación: se quita y se vuelve a crear
        let ty = |s: &str| [" NOT NULL", " NULL", " DEFAULT", " AUTO_INCREMENT", " COMMENT", " ON UPDATE"].iter().filter_map(|k| s.find(k)).min().map_or(s.to_string(), |p| s[..p].to_string());
        let moved = |c: &String| ds.iter().any(|d| d.kind == "column" && d.name.eq_ignore_ascii_case(c) && d.a.as_deref().map(ty) != d.b.as_deref().map(ty));
        for x in &mb.tables {
            for f in x.fks.iter().filter(|f| x.name == o.name && f.columns.iter().any(moved) || f.ref_schema.is_empty() && f.ref_table.eq_ignore_ascii_case(&o.name) && f.ref_columns.iter().any(moved)) {
                let Some(def) = x.parts.iter().find(|p| p.kind == "fk" && p.name == f.name) else { continue };
                let xq = sql_name(e, &x.schema, &x.name);
                let add = format!("ALTER TABLE {xq} ADD {}", def.def);
                stmts.push(Stmt { undo: vec![add.clone()], ..st(0, format!("ALTER TABLE {xq} DROP FOREIGN KEY {}", ident(e, &f.name))) });
                stmts.push(Stmt { key: fk_key(&xq, &f.name), weak: true, ..st(7, add) });
            }
        }
    }
    // PostgreSQL no deja quitar una clave única a la que apuntan otras tablas, ni cambiar el tipo de un lado de la relación a otro incompatible: esas relaciones se quitan y se vuelven a crear
    if e == Engine::Postgres {
        let keys = ds.iter().any(|d| d.b.as_ref().is_some_and(|b| d.kind == "primary" || b.contains("UNIQUE")));
        let moved = |c: &String| ds.iter().any(|d| d.kind == "column" && d.name == *c) && t.cols.iter().find(|x| x.name == *c).map(|x| &x.ty) != o.cols.iter().find(|x| x.name == *c).map(|x| &x.ty);
        for x in &mb.tables {
            let xq = sql_name(e, &x.schema, &x.name);
            let own = x.name == o.name && x.schema == o.schema;
            let to = |f: &schema::ForeignKey| f.ref_table == o.name && *(if f.ref_schema.is_empty() { &x.schema } else { &f.ref_schema }) == o.schema;
            for f in x.fks.iter().filter(|f| own && f.columns.iter().any(moved) || to(f) && (keys || f.ref_columns.iter().any(moved))) {
                let Some(def) = x.parts.iter().find(|p| p.kind == "fk" && p.name == f.name) else { continue };
                let n = ident(e, &f.name);
                stmts.push(st(0, format!("ALTER TABLE {xq} DROP CONSTRAINT {n}")));
                stmts.push(Stmt { phase: 7, sql: format!("ALTER TABLE {xq} ADD CONSTRAINT {n} {}", def.def), key: fk_key(&xq, &f.name), weak: true, ..Default::default() });
            }
        }
    }
    if e == Engine::Postgres && stmts.iter().any(|s| s.sql.contains(" DROP COLUMN ") || s.sql.contains(" TYPE ")) {
        // Se recrean en su orden; si la vista también cambia, manda la definición de A
        for v in mb.dependents(&o.schema, &o.name) {
            let n = sql_name(e, &v.0, &v.1);
            stmts.push(st(0, format!("DROP {}VIEW IF EXISTS {n} CASCADE", if v.2 { "MATERIALIZED " } else { "" })));
            stmts.push(Stmt { phase: 8, sql: v.3.clone(), key: format!("view {n}"), weak: true, needs: true, ..Default::default() });
            note = "Las vistas que usan esta tabla se borran y se vuelven a crear; sus permisos propios se pierden.".into();
        }
    }
    if let Some(s) = stmts.first_mut() {
        s.after = Some(After::new(&o.schema, &o.name, t.cols.iter(), &t.fks));
    }
    (stmts, note)
}

/// Tabla que sobra en B.
pub fn drop_table(e: Engine, o: &Tab) -> Item {
    let q = sql_name(e, &o.schema, &o.name);
    let after = Some(After { gone: true, ..After::new(&o.schema, &o.name, [].iter(), &[]) });
    let mut stmts = vec![Stmt { after, ..st(2, format!("DROP TABLE {q}")) }];
    if e == Engine::Postgres {
        // Así da igual el orden en que se borren las tablas relacionadas
        stmts.extend(o.fks.iter().map(|f| st(0, format!("ALTER TABLE {q} DROP CONSTRAINT {}", ident(e, &f.name)))));
    }
    stmts.extend(o.fks.iter().map(|f| Stmt { phase: 7, sql: String::new(), key: fk_key(&q, &f.name), weak: false, ..Default::default() }));
    Item { kind: "table", schema: o.schema.clone(), name: o.name.clone(), status: "drop", diffs: diffs(&[], &o.parts, false), stmts, loses: true, note: String::new() }
}

/// `only`: solo esas tablas y, de cada una, solo las diferencias elegidas.
pub async fn shape(mut a: Side<'_>, mut b: Side<'_>, only: Option<&[Only]>) -> Res<Shape> {
    if a.c.engine() != b.c.engine() {
        return mixed::shape(&mut a, &mut b, only).await;
    }
    let (ma, mb) = tokio::join!(model(&mut a), model(&mut b));
    let (e, ma, mb) = (a.c.engine(), ma.map_err(|m| format!("Base de datos de origen: {m}"))?, mb.map_err(|m| format!("Base de datos de destino: {m}"))?);
    let mut s = between(e, &ma, &mb);
    s.notes.extend(trigger_note(e, &mb, |n| ma.tables.iter().any(|t| t.name.eq_ignore_ascii_case(n))));
    if let Some(l) = only {
        let mut all = std::mem::take(&mut s.items);
        for o in l {
            let i = all.iter().position(|i| i.kind == "table" && i.status != "drop" && i.schema == o.schema && i.name == o.name).ok_or_else(|| stale(&o.name))?;
            s.items.push(part_of(e, &ma, &mb, all.remove(i), &o.parts)?);
        }
    }
    Ok(s)
}

/// MySQL no deja pausar los triggers: los que B ya tiene se ejecutan al copiar.
pub fn trigger_note(e: Engine, mb: &Model, copied: impl Fn(&str) -> bool) -> Option<String> {
    let mut l: Vec<String> = mb.triggers.iter().filter(|t| e == Engine::Mysql && copied(&t.table)).map(|t| format!("«{}»", t.table)).collect();
    l.dedup();
    (!l.is_empty()).then(|| format!("Los triggers que el destino ya tiene en {} también se ejecutan al copiar sus filas.", l.join(", ")))
}

/// El cambio de una tabla reducido a las diferencias elegidas.
fn part_of(e: Engine, ma: &Model, mb: &Model, mut i: Item, parts: &[(String, String)]) -> Res<Item> {
    let is = |d: &Diff, p: &(String, String)| d.kind == p.0 && d.name == p.1;
    if parts.iter().any(|p| !i.diffs.iter().any(|d| is(d, p))) {
        return Err(stale(&i.name));
    }
    let (ds, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut i.diffs).into_iter().partition(|d| parts.iter().any(|p| is(d, p)));
    if !rest.is_empty() {
        let t = ma.tables.iter().find(|t| t.schema == i.schema && t.name == i.name).unwrap();
        let none = Tab { schema: t.schema.clone(), name: t.name.clone(), parts: vec![], cols: vec![], fks: vec![], create: vec![], owned: vec![] };
        let o = twin(e, t, mb);
        let want = merged(e, t, o.unwrap_or(&none), &ds, &rest);
        if want.cols.is_empty() {
            return Err(format!("Marca al menos un campo de «{}»: una tabla no puede quedar sin campos.", i.name));
        }
        let lost = t.cols.iter().chain(o.iter().flat_map(|o| &o.cols)).map(|c| &c.name).filter(|n| !want.cols.iter().any(|c| c.name.eq_ignore_ascii_case(n)));
        // De un campo solo interesa su CHECK o su fórmula
        let uses = |p: &&Part| match p.kind.as_str() {
            "options" | "fk" => false,
            "column" => e == Engine::Sqlite || want.cols.iter().any(|c| c.generated && c.name == p.name),
            _ => true,
        };
        uses_lost(&i.name, lost, want.parts.iter().filter(uses).map(|p| &p.def), &want.fks)?;
        (i.stmts, i.note) = match o {
            Some(o) => alter(e, &want, o, &ds, mb),
            None => (create_table(e, &want), String::new()),
        };
        i.loses = ds.iter().any(|d| d.loses);
    }
    i.diffs = ds;
    Ok(i)
}

/// Un índice, clave o CHECK no puede quedar sin su campo. MySQL ya habría aplicado otros cambios, PostgreSQL lo borraría con el campo
/// y SQLite toma por un texto el nombre entre comillas de un campo que no existe.
pub fn uses_lost<'a>(table: &str, lost: impl Iterator<Item = &'a String>, defs: impl Iterator<Item = &'a String>, fks: &[schema::ForeignKey]) -> Res<()> {
    // Lo que sigue a `::` es un tipo de PostgreSQL
    let defs: Vec<String> = defs.map(|d| sqlite::canon(d).to_lowercase().replace(": : ", "::")).filter(|d| !d.contains(" references ")).collect();
    for n in lost {
        let word = format!(" {} ", n.to_lowercase());
        if defs.iter().any(|d| d.find('(').is_some_and(|p| d[p..].contains(&word))) || fks.iter().any(|f| f.columns.iter().any(|c| c.eq_ignore_ascii_case(n))) {
            return Err(format!("Un índice, una relación o una restricción de «{table}» usa el campo «{n}», que no estaría en la tabla. Marca o desmarca los dos a la vez."));
        }
    }
    Ok(())
}

/// Lista de B con los elementos elegidos como en A; los nuevos van detrás del que los precede en A.
fn blend<T: Clone>(a: &[T], b: &[T], same: impl Fn(&T, &T) -> bool, on: impl Fn(&T) -> bool) -> Vec<T> {
    let mut out: Vec<T> = b.iter().filter_map(|y| if on(y) { a.iter().find(|x| same(x, y)).cloned() } else { Some(y.clone()) }).collect();
    for (i, x) in a.iter().enumerate().filter(|(_, x)| on(x)) {
        if !out.iter().any(|y| same(x, y)) {
            let at = a[..i].iter().rev().find_map(|p| out.iter().position(|y| same(p, y))).map_or(0, |p| p + 1);
            out.insert(at, x.clone());
        }
    }
    out
}

/// La tabla `o` de B con las diferencias `ds` ya resueltas como en `t`, y las de `rest` como están.
fn merged(e: Engine, t: &Tab, o: &Tab, ds: &[Diff], rest: &[Diff]) -> Tab {
    let same = |x: &str, y: &str| x == y || e != Engine::Postgres && x.eq_ignore_ascii_case(y);
    let has = |l: &[Diff], k: &str, n: &str| l.iter().any(|d| d.kind == k && same(&d.name, n));
    let mut cols = blend(&t.cols, &o.cols, |x, y| same(&x.name, &y.name), |c| has(ds, "column", &c.name));
    let key = ds.iter().any(|d| d.kind == "primary");
    // En SQLite la clave puede ir dentro del propio campo
    let inside = !t.parts.iter().any(|p| p.kind == "primary");
    for c in &mut cols {
        let mine = has(ds, "column", &c.name);
        c.pk = if key || mine && inside { &t.cols } else { &o.cols }.iter().any(|x| x.pk && same(&x.name, &c.name));
        if has(rest, "column", &c.name) {
            c.collation.clear(); // así el cambio de opciones de MySQL no lo redefine
        }
    }
    let parts = blend(&t.parts, &o.parts, |x, y| x.kind == y.kind && same(&x.name, &y.name), |p| has(ds, &p.kind, &p.name));
    let owned = t.owned.iter().filter(|x| has(ds, "column", &x.1)).cloned().collect();
    let held = |t: &Tab, f: &schema::ForeignKey| holder(e, t, f).is_some_and(|p| has(ds, &p.kind, &p.name));
    let fks = o.fks.iter().filter(|f| !held(o, f)).chain(t.fks.iter().filter(|f| held(t, f))).cloned().collect();
    let mut out = Tab { schema: t.schema.clone(), name: t.name.clone(), parts, cols, fks, create: vec![], owned };
    out.create = compose(e, &out);
    out
}

/// Pieza de la tabla que contiene esa relación. En SQLite puede estar dentro del campo, y no tiene nombre.
fn holder<'a>(e: Engine, t: &'a Tab, f: &schema::ForeignKey) -> Option<&'a Part> {
    if e != Engine::Sqlite {
        return t.parts.iter().find(|p| p.kind == "fk" && p.name == f.name);
    }
    let text = format!("foreign key ( {} ) references {}", f.columns.join(" , "), f.ref_table).to_lowercase();
    let inside = |p: &&Part| p.kind == "column" && f.columns.len() == 1 && p.name.eq_ignore_ascii_case(&f.columns[0]) && p.norm.contains("REFERENCES");
    t.parts.iter().find(|p| p.kind == "fk" && p.norm.to_lowercase().contains(&text)).or_else(|| t.parts.iter().find(inside))
}

/// Anota en cada relación la tabla a la que apunta, si falta en B.
fn mark_needs(e: Engine, ma: &Model, mb: &Model, t: &Tab, ds: &mut [Diff]) {
    for f in &t.fks {
        let schema = if f.ref_schema.is_empty() { &t.schema } else { &f.ref_schema };
        let parent = ma.tables.iter().find(|x| x.schema == *schema && (x.name == f.ref_table || e == Engine::Sqlite && x.name.eq_ignore_ascii_case(&f.ref_table)));
        if let (Some(p), Some(h)) = (parent.filter(|p| twin(e, p, mb).is_none() && !same_table(e, p, t)), holder(e, t, f)) {
            ds.iter_mut().filter(|d| d.a.is_some() && d.kind == h.kind && d.name == h.name).for_each(|d| d.needs = Some(Need::new("table", &p.schema, &p.name)));
        }
    }
    for d in ds.iter_mut().filter(|d| e == Engine::Postgres && d.kind == "column" && d.a.is_some()) {
        let ty = t.cols.iter().find(|c| c.name == d.name).map_or("", |c| c.ty.trim_end_matches("[]"));
        if ma.enums.iter().any(|x| x.0 == ty) && !mb.enums.iter().any(|x| x.0 == ty) {
            d.needs = Some(Need::new("type", "", ty));
        }
    }
}

/// CREATE TABLE y sus índices a partir de las piezas. En PostgreSQL las claves foráneas van aparte.
fn compose(e: Engine, t: &Tab) -> Vec<String> {
    let q = sql_name(e, &t.schema, &t.name);
    let pg = e == Engine::Postgres;
    let of = |k: &'static str| t.parts.iter().filter(move |p| p.kind == k);
    let mut lines: Vec<String> = of("column").map(|p| if pg { no_comment(t, p) } else { p.def.clone() }).collect();
    for k in ["primary", "index", "check", "fk"] {
        if k == "index" && e != Engine::Mysql || k == "fk" && pg {
            continue;
        }
        lines.extend(of(k).map(|p| if pg { format!("CONSTRAINT {} {}", ident(e, &p.name), p.def) } else { p.def.clone() }));
    }
    let mut out = vec![format!("CREATE TABLE {q} (\n  {}\n) {}", lines.join(",\n  "), of("options").next().map_or("", |p| &p.def)).trim_end().to_string()];
    if e != Engine::Mysql {
        out.extend(of("index").map(|p| p.def.clone()));
    }
    if pg {
        out.extend(t.cols.iter().filter(|c| !c.comment.is_empty()).map(|c| format!("COMMENT ON COLUMN {q}.{} IS {}", ident(e, &c.name), lit(e, &c.comment))));
    }
    out
}

/// Tabla que falta en B.
fn create_table(e: Engine, t: &Tab) -> Vec<Stmt> {
    let q = sql_name(e, &t.schema, &t.name);
    let mut stmts = vec![];
    if e == Engine::Postgres && t.schema != "public" {
        stmts.push(st(0, format!("CREATE SCHEMA IF NOT EXISTS {}", ident(e, &t.schema))));
    }
    stmts.extend(sequences(&q, t, None));
    stmts.extend(t.create.iter().map(|s| st(3, s.clone())));
    if e == Engine::Postgres {
        stmts.extend(t.parts.iter().filter(|p| p.kind == "fk").map(|p| st(7, format!("ALTER TABLE {q} ADD CONSTRAINT {} {}", ident(e, &p.name), p.def))));
    }
    if let Some(s) = stmts.first_mut() {
        s.after = Some(After::new(&t.schema, &t.name, t.cols.iter(), &t.fks));
    }
    stmts
}

fn same_table(e: Engine, x: &Tab, y: &Tab) -> bool {
    x.schema == y.schema && (x.name == y.name || e == Engine::Sqlite && x.name.eq_ignore_ascii_case(&y.name))
}

/// La tabla de B que corresponde a `t`.
fn twin<'a>(e: Engine, t: &Tab, mb: &'a Model) -> Option<&'a Tab> {
    mb.tables.iter().find(|o| same_table(e, t, o))
}

/// Diferencias entre dos estructuras ya leídas y sentencias que dejan B como A.
/// Sentencias que cambian la vista `o` de B por `new`. `n`: su nombre escrito para el motor.
pub fn view_change(e: Engine, mb: &Model, n: &str, o: Option<&(String, String, bool, String)>, new: Option<&str>) -> Vec<Stmt> {
    let pg = e == Engine::Postgres;
    let mut stmts = vec![];
    if let Some(o) = o {
        stmts.push(st(0, format!("DROP {}VIEW IF EXISTS {n}{}", if o.2 { "MATERIALIZED " } else { "" }, if pg { " CASCADE" } else { "" })));
        if pg {
            // CASCADE se lleva también las vistas que dependen de esta
            stmts.extend(mb.dependents(&o.0, &o.1).into_iter().map(|x| Stmt { phase: 8, sql: x.3.clone(), key: format!("view {}", sql_name(e, &x.0, &x.1)), weak: true, needs: true, ..Default::default() }));
        }
    }
    // Sin definición queda una sentencia vacía que anula a quien quisiera recrearla
    stmts.push(Stmt { phase: 8, sql: new.unwrap_or_default().into(), key: format!("view {n}"), needs: pg, undo: o.iter().map(|o| o.3.clone()).collect(), ..Default::default() });
    stmts
}

pub fn trigger_drop(e: Engine, t: &schema::Trigger) -> String {
    let on = if e == Engine::Postgres { format!(" ON {}", sql_name(e, &t.schema, &t.table)) } else { String::new() };
    format!("DROP TRIGGER IF EXISTS {}{on}", ident(e, &t.name))
}

pub fn trigger_key(e: Engine, schema: &str, table: &str, name: &str) -> String {
    if e == Engine::Postgres { format!("trigger {schema}.{table}.{name}") } else { format!("trigger {name}") }
}

/// Cómo se nombra en un mensaje lo que tiene esa clave.
fn who(key: &str) -> String {
    let (k, n) = key.split_once(' ').unwrap_or(("", key));
    format!("{} {n}", match k { "view" => "la vista", "trigger" => "el trigger", "procedure" => "el procedimiento", _ => "la función" })
}

pub fn between(e: Engine, ma: &Model, mb: &Model) -> Shape {
    let mut items = vec![];
    let sql_name = |s: &str, n: &str| sql_name(e, s, n);

    for (n, la) in &ma.enums {
        let lb = mb.enums.iter().find(|x| x.0 == *n).map(|x| &x.1);
        if lb == Some(la) {
            continue;
        }
        let show = |l: &Vec<String>| l.join(", ");
        let mut stmts = vec![];
        let mut note = String::new();
        match lb {
            None => stmts.push(st(1, format!("CREATE TYPE {n} AS ENUM ({})", la.iter().map(|l| lit(e, l)).collect::<Vec<_>>().join(", ")))),
            Some(lb) => {
                for (i, l) in la.iter().enumerate().filter(|(_, l)| !lb.contains(l)) {
                    let at = if i == 0 { la.iter().find(|x| lb.contains(x)).map(|x| format!(" BEFORE {}", lit(e, x))).unwrap_or_default() } else { format!(" AFTER {}", lit(e, &la[i - 1])) };
                    stmts.push(st(1, format!("ALTER TYPE {n} ADD VALUE IF NOT EXISTS {}{at}", lit(e, l))));
                }
                if stmts.is_empty() || lb.iter().any(|l| !la.contains(l)) {
                    note = "PostgreSQL no permite quitar ni reordenar valores de un enumerado: hay que hacerlo a mano.".into();
                }
            }
        }
        items.push(Item { kind: "type", schema: String::new(), name: n.clone(), status: if lb.is_none() { "add" } else { "change" }, diffs: text_diff("values", "", Some(show(la)), lb.map(show)), stmts, loses: false, note });
    }

    for (n, lb) in mb.enums.iter().filter(|x| !ma.enums.iter().any(|y| y.0 == x.0)) {
        items.push(Item { kind: "type", schema: String::new(), name: n.clone(), status: "drop", diffs: text_diff("values", "", None, Some(lb.join(", "))), stmts: vec![st(10, format!("DROP TYPE {n}"))], loses: false, note: String::new() });
    }

    let enums: translate::Enums = mb.enums.iter().chain(&ma.enums).cloned().collect();
    for t in &ma.tables {
        let Some(o) = twin(e, t, mb) else {
            let mut ds = diffs(&t.parts, &[], false);
            mark_needs(e, ma, mb, t, &mut ds);
            items.push(Item { kind: "table", schema: t.schema.clone(), name: t.name.clone(), status: "add", diffs: ds, stmts: create_table(e, t), loses: false, note: String::new() });
            continue;
        };
        let mut ds = diffs(&t.parts, &o.parts, e != Engine::Postgres);
        if ds.is_empty() {
            continue;
        }
        for d in ds.iter_mut().filter(|d| d.kind == "column" && d.a.is_some() && d.b.is_some()) {
            // Un campo normal que pasa a calculado deja de tener los valores que se escribieron en él
            let calc = |t: &Tab| t.cols.iter().any(|c| c.name.eq_ignore_ascii_case(&d.name) && c.generated);
            let ty = |t: &Tab| t.cols.iter().find(|c| c.name.eq_ignore_ascii_case(&d.name)).map(|c| c.ty.clone()).unwrap_or_default();
            d.loses = calc(t) && !calc(o) || mixed::cuts(e, &ty(o), &ty(t), &enums);
        }
        mark_needs(e, ma, mb, t, &mut ds);
        let (stmts, note) = alter(e, t, o, &ds, mb);
        let loses = ds.iter().any(|d| d.loses);
        items.push(Item { kind: "table", schema: t.schema.clone(), name: t.name.clone(), status: "change", diffs: ds, stmts, loses, note });
    }
    for o in mb.tables.iter().filter(|o| !ma.tables.iter().any(|t| same_table(e, t, o))) {
        items.push(drop_table(e, o));
    }

    for v in &ma.views {
        let o = mb.views.iter().find(|o| o.0 == v.0 && o.1 == v.1);
        if o.is_some_and(|o| o.2 == v.2 && o.3 == v.3) {
            continue;
        }
        let n = sql_name(&v.0, &v.1);
        let stmts = view_change(e, mb, &n, o, Some(&v.3));
        items.push(Item { kind: "view", schema: v.0.clone(), name: v.1.clone(), status: if o.is_some() { "change" } else { "add" }, diffs: text_diff("sql", "", Some(v.3.clone()), o.map(|o| o.3.clone())), stmts, loses: false, note: String::new() });
    }
    for o in mb.views.iter().filter(|o| !ma.views.iter().any(|v| o.0 == v.0 && o.1 == v.1)) {
        let n = sql_name(&o.0, &o.1);
        let stmts = view_change(e, mb, &n, Some(o), None);
        items.push(Item { kind: "view", schema: o.0.clone(), name: o.1.clone(), status: "drop", diffs: text_diff("sql", "", None, Some(o.3.clone())), stmts, loses: false, note: String::new() });
    }

    let mut notes = vec![];
    if let (Some(ra), Some(rb)) = (&ma.routines, &mb.routines) {
        let mut list = routines::between(e, ra, rb, &mut notes);
        for i in list.iter_mut().filter(|i| i.stmts.iter().any(|s| s.sql.starts_with("DROP "))) {
            // Las vistas que usan una función que hay que borrar se quitan antes y se vuelven a crear
            let name = if i.name.ends_with(')') { i.name.clone() } else { format!("{}()", i.name) };
            for v in if e == Engine::Postgres { mb.dependents(&i.schema, &name) } else { vec![] } {
                let n = sql_name(&v.0, &v.1);
                i.stmts.push(st(0, format!("DROP {}VIEW IF EXISTS {n} CASCADE", if v.2 { "MATERIALIZED " } else { "" })));
                i.stmts.push(Stmt { phase: 8, sql: v.3.clone(), key: format!("view {n}"), weak: true, needs: true, ..Default::default() });
            }
        }
        items.extend(list);
    } else if [&ma.routines, &mb.routines].into_iter().flatten().any(|f| !f.list.is_empty()) {
        notes.push("Los procedimientos, funciones, eventos y secuencias no se comparan ni se tocan: una de las dos versiones se guardó antes de que Beavon los incluyera.".into());
    }
    // La función de un trigger ya se compara aparte
    let apart = e == Engine::Postgres && ma.routines.is_some() && mb.routines.is_some();
    let body = |t: &schema::Trigger| if apart { t.create[t.create.len() - 1..].to_vec() } else { t.create.clone() };
    let of = |t: &schema::Trigger| (t.schema.clone(), if e == Engine::Postgres { t.table.clone() } else { String::new() }, t.name.clone());
    let kill = |t: &schema::Trigger| st(0, trigger_drop(e, t));
    let key = |t: &schema::Trigger| trigger_key(e, &t.schema, &t.table, &t.name);
    for t in &ma.triggers {
        let o = mb.triggers.iter().find(|o| of(o) == of(t));
        if o.is_some_and(|o| body(o) == body(t) && o.table == t.table) {
            continue;
        }
        let mut stmts: Vec<Stmt> = o.iter().map(|o| kill(o)).collect();
        let last = t.create.len() - 1;
        stmts.extend(t.create.iter().enumerate().map(|(i, s)| Stmt { phase: 9, sql: s.clone(), key: if i == last { key(t) } else { String::new() }, weak: false, ..Default::default() }));
        items.push(Item { kind: "trigger", schema: t.schema.clone(), name: t.name.clone(), status: if o.is_some() { "change" } else { "add" }, diffs: text_diff("sql", &t.table, Some(body(t).join(";\n\n")), o.map(|o| body(o).join(";\n\n"))), stmts, loses: false, note: String::new() });
    }
    for o in mb.triggers.iter().filter(|o| !ma.triggers.iter().any(|t| of(o) == of(t))) {
        let stmts = vec![kill(o), Stmt { phase: 9, sql: String::new(), key: key(o), weak: false, ..Default::default() }];
        items.push(Item { kind: "trigger", schema: o.schema.clone(), name: o.name.clone(), status: "drop", diffs: text_diff("sql", &o.table, None, Some(body(o).join(";\n\n"))), stmts, loses: false, note: String::new() });
    }
    Shape { items, tables: ma.tables.iter().map(|t| (t.schema.clone(), t.name.clone())).collect(), notes, skipped: vec![] }
}

/// Orden definitivo: por fase, sin repetidas y sin las que otra sustituye.
pub fn arrange(mut v: Vec<Stmt>) -> Vec<Stmt> {
    let strong: HashSet<String> = v.iter().filter(|s| !s.weak && !s.key.is_empty()).map(|s| s.key.clone()).collect();
    let mut seen = HashSet::new();
    v.retain(|s| !s.sql.is_empty() && !(s.weak && strong.contains(&s.key)));
    v.sort_by_key(|s| s.phase);
    // En SQLite cada tabla repite sentencias parecidas, pero nunca idénticas
    v.retain(|s| seen.insert(s.sql.clone()));
    v
}

async fn run_shape(c: &mut Conn, stmts: Vec<Stmt>) -> Res<usize> {
    let e = c.engine();
    let v = arrange(stmts);
    if v.is_empty() {
        return Ok(0);
    }
    let fail = |s: &Stmt, m: String| format!("{m}\n\n{}", s.sql.chars().take(400).collect::<String>());
    let n = v.len();
    match e {
        Engine::Mysql => {
            c.exec("SET FOREIGN_KEY_CHECKS = 0").await?;
            let was = c.texts("SELECT @@SESSION.sql_mode, @@SESSION.time_zone").await?.remove(0);
            let r = async {
                let (mut late, now): (Vec<_>, Vec<_>) = v.into_iter().partition(|s| s.phase >= 8);
                for (i, s) in now.iter().enumerate() {
                    // MySQL confirma cada DDL: lo anterior ya está aplicado
                    if let Err(m) = c.exec(&s.sql).await {
                        let mut m = fail(s, format!("Se aplicaron {i} de {n} cambios y falló el siguiente: {m}"));
                        for x in now[..i].iter().flat_map(|s| &s.undo) {
                            // Puede que ya esté de vuelta, o que su tabla se borrara a propósito
                            if c.exec(x).await.is_err_and(|w| !w.contains("Duplicate") && !w.contains("already exists") && !w.contains("doesn't exist")) {
                                m += &format!("\n\nTampoco se pudo volver a crear lo que se había quitado: {x}");
                            }
                        }
                        return Err(m);
                    }
                }
                // Vistas, triggers y rutinas guardan el modo SQL con el que se crean
                const MODE: [&str; 2] = ["SET SESSION sql_mode = @@GLOBAL.sql_mode", "SET SESSION time_zone = '+00:00'"];
                async fn one(c: &mut Conn, s: &Stmt) -> Res<()> {
                    for x in MODE.into_iter().chain(s.before.iter().map(String::as_str)) {
                        c.exec(x).await?;
                    }
                    c.exec(&s.sql).await
                }
                // Una vista puede usar otra que aún no existe: se repite mientras haya avances
                while !late.is_empty() {
                    let (mut left, before, mut last) = (vec![], late.len(), String::new());
                    for s in late {
                        if let Err(m) = one(c, &s).await {
                            last = m;
                            left.push(s);
                        }
                    }
                    if left.len() == before {
                        for x in left.iter().flat_map(|s| &s.undo) {
                            let _ = c.exec(x).await; // si el borrado no llegó a hacerse, falla sin consecuencias
                        }
                        return Err(fail(left.last().unwrap(), format!("Se aplicaron {} de {n} cambios y falló el siguiente: {last}", n - before)));
                    }
                    late = left;
                }
                Ok(())
            }
            .await;
            c.exec("SET FOREIGN_KEY_CHECKS = 1").await?;
            for (k, v) in ["sql_mode", "time_zone"].iter().zip(&was) {
                c.exec(&format!("SET SESSION {k} = {}", lit(e, v.as_deref().unwrap_or_default()))).await?;
            }
            r?;
        }
        _ => {
            // Un valor nuevo de un enumerado no se puede usar en la misma transacción que lo crea
            let (first, rest): (Vec<_>, Vec<_>) = v.into_iter().partition(|s| s.sql.starts_with("ALTER TYPE "));
            for s in &first {
                c.exec(&s.sql).await.map_err(|m| fail(s, m))?;
            }
            let lite = e == Engine::Sqlite;
            // Falla si alguna clave foránea apunta a algo que no es clave
            let sound = lite && sqlite::orphans(c).await.is_ok();
            for s in if lite { &sqlite::BEFORE[..] } else { &["BEGIN"][..] } {
                c.exec(s).await?;
            }
            let mut r = Ok(());
            if rest.iter().any(|s| s.needs) {
                // Funciones, tablas y vistas pueden usarse entre sí en cualquier orden: se repite mientras haya avances
                r = c.exec("SET LOCAL check_function_bodies = off").await;
                let mut left: Vec<&Stmt> = rest.iter().collect();
                while r.is_ok() && !left.is_empty() {
                    let (mut again, mut first) = (vec![], None);
                    for s in &left {
                        c.exec("SAVEPOINT s").await?;
                        if let Err(m) = c.exec(&s.sql).await {
                            c.exec("ROLLBACK TO SAVEPOINT s").await?;
                            first.get_or_insert_with(|| fail(s, m));
                            again.push(*s);
                        } else {
                            c.exec("RELEASE SAVEPOINT s").await?;
                        }
                    }
                    if again.len() == left.len() {
                        r = Err(first.unwrap());
                    }
                    left = again;
                }
            } else {
                for s in &rest {
                    r = c.exec(&s.sql).await.map_err(|m| fail(s, m));
                    if r.is_err() {
                        break;
                    }
                }
            }
            if r.is_ok() && sound {
                r = sqlite::orphans(c).await.map(|_| ()).map_err(|m| format!("Una relación quedaría apuntando a un campo que ya no es clave. No se cambió nada. {m}"));
            }
            if r.is_ok() {
                r = c.exec("COMMIT").await;
            }
            if r.is_err() {
                let _ = c.exec("ROLLBACK").await;
            }
            if lite {
                for s in &sqlite::AFTER[1..] {
                    c.exec(s).await?;
                }
            }
            r?;
        }
    }
    Ok(n)
}

// ---------------------------------------------------------------- datos

/// Fila de muestra: `a` y `b` siguen el orden de `columns`.
#[derive(Debug, Serialize)]
pub struct Sample {
    pub status: &'static str,
    /// Clave completa con la que se elige en `Pick`. Vacía si la tabla solo se puede igualar entera.
    pub id: String,
    pub a: Option<Vec<Cell>>,
    pub b: Option<Vec<Cell>>,
}

#[derive(Debug, Default, Serialize)]
pub struct RowDiff {
    pub add: usize,
    pub change: usize,
    pub drop: usize,
    pub same: usize,
    pub columns: Vec<String>,
    pub key: Vec<String>,
    /// Sin clave primaria no se pueden emparejar filas: se sustituye todo el contenido.
    pub whole: bool,
    pub samples: Vec<Sample>,
    /// Campos que solo tiene B y cuyos valores se pierden en las filas que se sustituyen por no tener clave.
    pub loses: Vec<String>,
    /// De las filas por las que se preguntó, las que ya no tienen ninguna diferencia.
    pub gone: Vec<String>,
    #[serde(skip)]
    ins: HashSet<String>,
    /// Sin clave y con campos que solo tiene B: copias de cada fila que faltan y que sobran.
    #[serde(skip)]
    lacks: HashMap<String, usize>,
    #[serde(skip)]
    extra: HashMap<String, usize>,
    #[serde(skip)]
    upd: HashSet<String>,
    #[serde(skip)]
    del: Vec<String>,
    #[serde(skip)]
    types: Vec<Col>,
    /// Las mismas columnas en B, con sus nombres y tipos.
    #[serde(skip)]
    to: Vec<Col>,
    /// Entre motores: tipo de cada columna en A y en B.
    #[serde(skip)]
    kinds: Vec<(Kind, Kind)>,
    /// Entre motores: clave tal como está escrita en B, si no coincide con la común.
    #[serde(skip)]
    raw: HashMap<String, String>,
    #[serde(skip)]
    replace: bool,
}

/// Tabla cuyas filas se igualan; sin `pick`, todas.
#[derive(Debug, Deserialize)]
pub struct RowsOf {
    pub schema: String,
    pub name: String,
    #[serde(default)]
    pub pick: Option<Pick>,
}

/// Filas elegidas: las de `on`, y las que no estén en `off` si su clase de diferencia está marcada.
#[derive(Debug, Deserialize)]
pub struct Pick {
    pub add: bool,
    pub change: bool,
    pub drop: bool,
    pub on: HashSet<String>,
    pub off: HashSet<String>,
}

impl RowDiff {
    /// Deja solo las filas elegidas. `was`: las de pasadas anteriores, que siguen elegidas aunque un trigger haya cambiado su clase de diferencia.
    fn narrow(&mut self, p: &Pick, was: &mut HashSet<String>, name: &str) -> Res<()> {
        if self.whole {
            return Err(only_whole(name));
        }
        let yes = |id: &String, kind: bool| p.on.contains(id) || kind && !p.off.contains(id) || was.contains(id);
        self.ins.retain(|id| yes(id, p.add));
        self.upd.retain(|id| yes(id, p.change));
        self.del.retain(|id| yes(id, p.drop));
        (self.add, self.change, self.drop) = (self.ins.len(), self.upd.len(), self.del.len());
        was.extend(self.ins.iter().chain(&self.upd).chain(&self.del).cloned());
        Ok(())
    }

    fn unknown<'a>(&self, ids: impl IntoIterator<Item = &'a String>) -> Vec<String> {
        ids.into_iter().filter(|id| !self.ins.contains(*id) && !self.upd.contains(*id) && !self.del.contains(id)).cloned().collect()
    }

    /// Las filas marcadas o desmarcadas a mano deben seguir siendo distintas: si no, se sustituiría algo que nadie ha visto.
    fn check(&self, p: &Pick, name: &str) -> Res<()> {
        if self.whole || self.unknown(p.on.iter().chain(&p.off)).is_empty() {
            return Ok(());
        }
        Err(format!("Las filas de «{name}» cambiaron desde que las comparaste. Vuelve a comparar."))
    }

    fn any(&self) -> bool {
        self.add + self.change + self.drop > 0
    }

    /// Fila en la forma común a los dos motores; con el mismo motor, tal cual.
    fn even(&self, r: Vec<Cell>) -> Vec<Cell> {
        if self.kinds.is_empty() { r } else { r.into_iter().zip(&self.kinds).map(|(v, (a, b))| mixed::canon(a, b, v)).collect() }
    }
}

const SAMPLE: usize = 60;

fn only_whole(name: &str) -> String {
    format!("«{name}» no tiene una clave primaria que distinga sus filas: solo se puede igualar entera. No se cambió ningún dato.")
}

fn digest(r: &[Cell]) -> [u64; 2] {
    let s = serde_json::to_string(r).unwrap();
    [0u8, 1].map(|k| {
        let mut h = DefaultHasher::new();
        (k, &s).hash(&mut h);
        h.finish()
    })
}

fn key_of(r: &[Cell], k: &[usize]) -> String {
    serde_json::to_string(&k.iter().map(|&i| &r[i]).collect::<Vec<_>>()).unwrap()
}

/// `exact`: entre motores. MySQL redondea los FLOAT al mostrarlos; como DOUBLE salen exactos.
fn select(e: Engine, t: &TableRef, cols: &[Column], exact: bool) -> String {
    let one = |c: &Column| if exact && e == Engine::Mysql && c.ty.starts_with("float") { format!("{} + 0e0", ident(e, &c.name)) } else { ident(e, &c.name) };
    format!("SELECT {} FROM {}", cols.iter().map(one).collect::<Vec<_>>().join(", "), qualified(e, t))
}

/// Aviso de avance que además corta el trabajo si se pidió detenerlo.
pub type Say<'a> = &'a (dyn Fn(String) -> Res<()> + Send + Sync);

fn thousands(n: usize) -> String {
    let s = n.to_string();
    s.bytes().enumerate().fold(String::new(), |mut o, (i, c)| {
        if i > 0 && (s.len() - i) % 3 == 0 {
            o.push('.');
        }
        o.push(c as char);
        o
    })
}

fn brief(r: Vec<Cell>) -> Vec<Cell> {
    r.into_iter()
        .map(|c| match c {
            Cell::Blob { b, len } => Cell::Blob { b: b.chars().take(64).collect(), len },
            Cell::Text(s) if s.len() > 600 => Cell::Text(s.chars().take(300).collect::<String>() + "…"),
            c => c,
        })
        .collect()
}

/// Condición que identifica varias filas por su clave.
fn where_keys(e: Engine, d: &RowDiff, keys: &[&String]) -> String {
    let kc: Vec<&Col> = d.key.iter().map(|k| &d.to[d.columns.iter().position(|c| c == k).unwrap()]).collect();
    let cells = |k: &String| serde_json::from_str::<Vec<Cell>>(d.raw.get(k).unwrap_or(k)).unwrap();
    if kc.len() == 1 {
        return format!("{} IN ({})", ident(e, &kc[0].name), keys.iter().map(|k| dump_lit(e, kc[0], &cells(k)[0])).collect::<Vec<_>>().join(", "));
    }
    keys.iter().map(|k| format!("({})", kc.iter().zip(cells(k)).map(|(c, v)| format!("{} = {}", ident(e, &c.name), dump_lit(e, c, &v))).collect::<Vec<_>>().join(" AND "))).collect::<Vec<_>>().join(" OR ")
}

/// shortcut: guarda en memoria la clave y un resumen de cada fila de B; con decenas de millones de filas convendría comparar por tramos.
async fn diff_rows(a: &mut Side<'_>, b: &mut Side<'_>, from: &(String, String), to: &(String, String), sample: usize, tell: &(dyn Fn(usize) -> Res<()> + Send + Sync)) -> Res<RowDiff> {
    let (ea, e) = (a.c.engine(), b.c.engine());
    let mix = ea != e;
    let (schema, name) = to;
    let (ta, tb) = (a.table(&from.0, &from.1), b.table(schema, name));
    let ca = schema::columns(a.c, &ta).await?;
    let exists = schema::objects(b.c, b.db).await?.iter().any(|o| o.schema == *schema && !o.view && (o.name == *name || e == Engine::Sqlite && o.name.eq_ignore_ascii_case(name)));
    let cb = if exists { schema::columns(b.c, &tb).await? } else { ca.clone() };
    let in_b = |n: &str| cb.iter().any(|c| c.name.eq_ignore_ascii_case(n) && !c.generated);
    // Entre motores, un campo calculado de A es uno normal en B
    let mine: Vec<Column> = ca.iter().filter(|c| (mix || !c.generated) && in_b(&c.name)).cloned().collect();
    let theirs: Vec<Column> = mine.iter().map(|c| cb.iter().find(|x| x.name == c.name).or_else(|| cb.iter().find(|x| x.name.eq_ignore_ascii_case(&c.name))).unwrap().clone()).collect();
    let columns: Vec<String> = mine.iter().map(|c| c.name.clone()).collect();
    if columns.is_empty() {
        return Err(format!("«{name}» no tiene columnas en común."));
    }
    // En orden alfabético: la misma fila se nombra igual al comparar en los dos sentidos
    let mut key: Vec<String> = ca.iter().filter(|c| c.pk).map(|c| c.name.clone()).collect();
    key.sort_by_key(|k| k.to_lowercase());
    let mut d = RowDiff { whole: key.is_empty() || key.iter().any(|k| !columns.contains(k)), ..Default::default() };
    d.columns = columns.clone();
    if mix {
        let (na, nb) = (translate::enums(a.c).await?, translate::enums(b.c).await?);
        d.kinds = mine.iter().zip(&theirs).map(|(x, y)| (translate::parse(ea, &x.ty, &na), translate::parse(e, &y.ty, &nb))).collect();
    }
    // Borrar y volver a insertar evita choques al intercambiar valores únicos, pero perdería columnas que solo tiene B
    d.replace = cb.iter().all(|c| c.generated || columns.iter().any(|n| n.eq_ignore_ascii_case(&c.name)));
    let ix = |all: bool| if all { (0..columns.len()).collect::<Vec<_>>() } else { key.iter().map(|k| columns.iter().position(|c| c == k).unwrap()).collect() };
    let mut k = ix(d.whole);
    let mut left: HashMap<String, ([u64; 2], usize)> = HashMap::new();
    loop {
        // Una clave con NULL o repetida (posible en SQLite) no identifica filas
        let mut bad = false;
        left.clear();
        let mut raw = HashMap::new();
        let mut n = 0;
        let mut step = || {
            n += 1;
            if n % 20_000 == 0 { tell(n) } else { Ok(()) }
        };
        if exists {
            b.c.stream(&select(e, &tb, &theirs, mix), true, |ev| {
                if let Ev::Row(r) = ev {
                    step()?;
                    let r = if mix && !(d.whole && d.replace) {
                        let was: Vec<Cell> = k.iter().map(|&i| r[i].clone()).collect();
                        let r = d.even(r);
                        if was.iter().zip(&k).any(|(w, &i)| w.text() != r[i].text()) {
                            raw.insert(key_of(&r, &k), serde_json::to_string(&was).unwrap());
                        }
                        r
                    } else {
                        d.even(r)
                    };
                    bad |= !d.whole && k.iter().any(|&i| r[i] == Cell::Null);
                    let x = left.entry(key_of(&r, &k)).or_insert((digest(&r), 0));
                    x.1 += 1;
                    bad |= !d.whole && x.1 > 1;
                }
                Ok(())
            })
            .await?;
        }
        let (mut add, mut upd, mut same, mut news) = (HashSet::new(), HashSet::new(), 0, 0);
        let (mut samples, mut types, mut lacks) = (vec![], vec![], HashMap::new());
        a.c.stream(&select(ea, &ta, &mine, mix), true, |ev| {
            match ev {
                Ev::Cols(c) => types = c,
                Ev::Row(r) => {
                    step()?;
                    let r = d.even(r);
                    let id = key_of(&r, &k);
                    bad |= !d.whole && k.iter().any(|&i| r[i] == Cell::Null);
                    let hit = left.get_mut(&id).filter(|x| x.1 > 0);
                    let status = match hit {
                        Some(x) => {
                            x.1 -= 1;
                            if x.0 == digest(&r) {
                                same += 1;
                                return Ok(());
                            }
                            upd.insert(id.clone());
                            "change"
                        }
                        None => {
                            news += 1;
                            if !d.whole {
                                bad |= !add.insert(id.clone());
                            } else if !d.replace {
                                *lacks.entry(id.clone()).or_insert(0) += 1;
                            }
                            "add"
                        }
                    };
                    if samples.len() < sample {
                        samples.push(Sample { status, id: if d.whole { String::new() } else { id }, a: Some(brief(r)), b: None });
                    }
                }
                Ev::Done(_) => {}
            }
            Ok(())
        })
        .await?;
        if bad && !d.whole {
            d.whole = true;
            k = ix(true);
            continue;
        }
        d.add = news;
        d.change = upd.len();
        d.same = same;
        d.types = types;
        d.raw = raw;
        d.lacks = lacks;
        d.samples = samples;
        (d.ins, d.upd) = (add, upd);
        break;
    }
    d.drop = left.values().map(|x| x.1).sum();
    d.key = if d.whole { vec![] } else { key };
    if d.whole && !d.replace {
        d.extra = left.iter().filter(|x| x.1 .1 > 0).map(|x| (x.0.clone(), x.1 .1)).collect();
        if sample > 0 && d.add > 0 && d.drop > 0 {
            let own: Vec<&Column> = cb.iter().filter(|c| !c.generated && !columns.iter().any(|n| n.eq_ignore_ascii_case(&c.name))).collect();
            let r = b.c.texts(&format!("SELECT {} FROM {}", own.iter().map(|c| format!("count({})", ident(e, &c.name))).collect::<Vec<_>>().join(", "), qualified(e, &tb))).await?;
            d.loses = own.iter().zip(&r[0]).filter(|x| x.1.as_deref() != Some("0")).map(|x| x.0.name.clone()).collect();
        }
    }
    let mut gone: Vec<String> = left.into_iter().filter(|x| x.1 .1 > 0).map(|x| x.0).collect();
    // Las claves se escriben según el tipo que tienen en B
    d.to = theirs.iter().map(|c| crate::db::col(&c.name, c.ty.split('(').next().unwrap_or(""))).collect();
    if sample > 0 {
        gone.sort_unstable(); // al pedir más filas, las ya vistas siguen saliendo
        let show = gone.iter().take(sample);
        if d.whole {
            d.samples.extend(show.map(|k| Sample { status: "drop", id: String::new(), a: None, b: serde_json::from_str(k).ok().map(brief) }));
        } else {
            let want: Vec<&String> = d.samples.iter().filter(|s| s.status == "change").map(|s| &s.id).chain(show.clone()).collect();
            let mut found = HashMap::new();
            for l in want.chunks(400) {
                let sql = format!("{} WHERE {}", select(e, &tb, &theirs, mix), where_keys(e, &d, l));
                b.c.stream(&sql, true, |ev| {
                    if let Ev::Row(r) = ev {
                        let r = d.even(r);
                        found.insert(key_of(&r, &k), brief(r));
                    }
                    Ok(())
                })
                .await?;
            }
            for s in d.samples.iter_mut().filter(|s| s.status == "change") {
                s.b = found.remove(&s.id);
            }
            d.samples.extend(show.filter_map(|k| Some(Sample { status: "drop", id: k.clone(), a: None, b: Some(found.remove(k)?) })));
        }
    }
    d.del = gone;
    Ok(d)
}

/// `limit`: máximo de filas de muestra nuevas o cambiadas, y otras tantas que sobran. `ids`: filas de las que se quiere saber si siguen siendo distintas.
pub async fn rows(mut a: Side<'_>, mut b: Side<'_>, schema: &str, name: &str, limit: Option<usize>, ids: Option<&[String]>) -> Res<RowDiff> {
    a.prepare().await?;
    b.prepare().await?;
    let from = (schema.to_string(), name.to_string());
    let to = other(&mut a, &mut b, &[from.clone()]).await?.remove(0);
    let mut d = diff_rows(&mut a, &mut b, &from, &to, limit.unwrap_or(SAMPLE).min(10_000), &|_| Ok(())).await?;
    d.gone = d.unknown(ids.unwrap_or_default());
    Ok(d)
}

/// Nombre en B de cada tabla de A.
async fn other(a: &mut Side<'_>, b: &mut Side<'_>, l: &[(String, String)]) -> Res<Vec<(String, String)>> {
    let e = b.c.engine();
    if a.c.engine() == e {
        return Ok(l.to_vec());
    }
    let there = mixed::tables(b).await?;
    Ok(l.iter().map(|t| transfer::twin(e, &there, &t.1).unwrap_or_else(|| (if e == Engine::Postgres { "public".into() } else { String::new() }, t.1.clone()))).collect())
}

#[derive(Debug, Serialize)]
pub struct Synced {
    pub backup: Option<String>,
    pub statements: usize,
    pub rows: usize,
}

/// Padres antes que hijas; los ciclos quedan en el orden original.
pub fn by_dependency(tables: &[(String, String)], all: &[schema::Table]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![];
    let mut left = tables.to_vec();
    while !left.is_empty() {
        let ready = |t: &(String, String)| {
            all.iter().find(|x| x.schema == t.0 && x.name == t.1).map_or(true, |x| {
                x.fks.iter().all(|f| {
                    let p = (if f.ref_schema.is_empty() { t.0.clone() } else { f.ref_schema.clone() }, f.ref_table.clone());
                    p == *t || !left.contains(&p)
                })
            })
        };
        let i = left.iter().position(ready).unwrap_or(0);
        out.push(left.remove(i));
    }
    out
}

/// Filas que apuntan a un padre inexistente, por cada clave foránea de las tablas tocadas.
pub async fn orphans(b: &mut Side<'_>, all: &[schema::Table], touched: &[(String, String)]) -> Res<Vec<(String, u64)>> {
    let e = b.c.engine();
    let mut out = vec![];
    for t in all {
        for f in &t.fks {
            let ps = if f.ref_schema.is_empty() { &t.schema } else { &f.ref_schema };
            let hit = |s: &str, n: &str| touched.iter().any(|x| x.0 == s && x.1 == n);
            if !hit(&t.schema, &t.name) && !hit(ps, &f.ref_table) {
                continue;
            }
            let mut p = b.table(ps, &f.ref_table);
            if e == Engine::Mysql && !f.ref_schema.is_empty() {
                p.db = f.ref_schema.clone();
            }
            let on = f.columns.iter().zip(&f.ref_columns).map(|(x, y)| format!("h.{} = p.{}", ident(e, x), ident(e, y))).collect::<Vec<_>>().join(" AND ");
            let full = f.columns.iter().map(|x| format!("h.{} IS NOT NULL", ident(e, x))).collect::<Vec<_>>().join(" AND ");
            let r = b.c.texts(&format!("SELECT count(*) FROM {} h WHERE {full} AND NOT EXISTS (SELECT 1 FROM {} p WHERE {on})", qualified(e, &b.table(&t.schema, &t.name)), qualified(e, &p))).await?;
            out.push((format!("«{}» apuntan a filas de «{}» que no existen", t.name, f.ref_table), r[0][0].as_deref().unwrap_or("0").parse().unwrap_or(0)));
        }
    }
    Ok(out)
}

/// Sin clave, quita solo las copias que sobran: las demás filas conservan los campos que solo tiene B.
async fn remove_extra(b: &mut Side<'_>, t: &TableRef, d: &RowDiff) -> Res<()> {
    let e = b.c.engine();
    let all = schema::columns(b.c, t).await?;
    let theirs: Vec<Column> = d.to.iter().filter_map(|x| all.iter().find(|c| c.name == x.name).cloned()).collect();
    let made = |n: &str, ty: &str| Column { name: n.into(), ty: ty.into(), ..Default::default() };
    // Lo que distingue una fila de otra igual
    let mut hold: Vec<Column> = all.iter().filter(|c| c.pk).cloned().collect();
    match e {
        Engine::Postgres => hold = vec![made("tableoid", "oid"), made("ctid", "tid")],
        Engine::Sqlite => {
            if let Some(n) = ["rowid", "_rowid_", "oid"].into_iter().find(|n| !all.iter().any(|c| c.name.eq_ignore_ascii_case(n))) {
                // Falla en las tablas WITHOUT ROWID, que siempre tienen clave
                if b.c.texts(&format!("SELECT {n} FROM {} LIMIT 0", qualified(e, t))).await.is_ok() {
                    hold = vec![made(n, "INTEGER")];
                }
            }
        }
        Engine::Mysql => {}
    }
    let mix = !d.kinds.is_empty();
    if !hold.is_empty() {
        let names: Vec<String> = hold.iter().map(|c| c.name.clone()).collect();
        let by = RowDiff { columns: names.clone(), key: names, to: hold.iter().map(|c| crate::db::col(&c.name, c.ty.split('(').next().unwrap_or(""))).collect(), ..Default::default() };
        let (h, mut left, mut keys) = (hold.len(), d.extra.clone(), vec![]);
        let (own, cols): (Vec<usize>, Vec<usize>) = ((0..h).collect(), (0..theirs.len()).collect());
        b.c.stream(&select(e, t, &[hold, theirs].concat(), mix), true, |ev| {
            if let Ev::Row(mut r) = ev {
                let row = d.even(r.split_off(h));
                if let Some(n) = left.get_mut(&key_of(&row, &cols)).filter(|n| **n > 0) {
                    *n -= 1;
                    keys.push(key_of(&r, &own));
                }
            }
            Ok(())
        })
        .await?;
        for k in keys.iter().collect::<Vec<_>>().chunks(400) {
            b.c.exec(&format!("DELETE FROM {} WHERE {}", qualified(e, t), where_keys(e, &by, k))).await?;
        }
        return Ok(());
    }
    // shortcut: MySQL sin clave no da nada que identifique la fila, así que cada fila distinta recorre la tabla; con muchas que sobren conviene una tabla temporal
    for (id, n) in &d.extra {
        let cells: Vec<Cell> = serde_json::from_str(d.raw.get(id).unwrap_or(id)).unwrap();
        let is = |((c, x), v): ((&Column, &Col), &Cell)| {
            let (i, l) = (ident(e, &c.name), dump_lit(e, x, v));
            match v {
                Cell::Null => format!("{i} IS NULL"),
                // Tal como se leyó: un FLOAT no es igual a su texto, y MySQL no distingue mayúsculas ni acentos al comparar
                _ if c.ty.starts_with("float") => if mix { format!("{i} + 0e0 = {l}") } else { format!("CAST({i} AS CHAR) = '{l}'") },
                _ if ["char", "text", "enum", "set", "json"].iter().any(|k| c.ty.contains(k)) => format!("CAST(CONVERT({i} USING utf8mb4) AS BINARY) = CAST(CONVERT({l} USING utf8mb4) AS BINARY)"),
                _ => format!("{i} = {l}"),
            }
        };
        b.c.exec(&format!("DELETE FROM {} WHERE {} LIMIT {n}", qualified(e, t), theirs.iter().zip(&d.to).zip(&cells).map(is).collect::<Vec<_>>().join(" AND "))).await?;
        if b.c.texts("SELECT ROW_COUNT()").await?[0][0].as_deref() != Some(&n.to_string()) {
            return Err("no tiene clave primaria y no se pudo distinguir una de sus filas. Ponle una clave o quita del destino los campos que no están en el origen. No se cambió ningún dato.".into());
        }
    }
    Ok(())
}

async fn remove(b: &mut Side<'_>, t: &TableRef, d: &RowDiff, replace: bool) -> Res<()> {
    let e = b.c.engine();
    if d.whole && !replace {
        return remove_extra(b, t, d).await;
    }
    if d.whole {
        return b.c.exec(&format!("DELETE FROM {}", qualified(e, t))).await;
    }
    let keys: Vec<&String> = d.del.iter().chain(d.upd.iter().filter(|_| replace)).collect();
    for k in keys.chunks(400) {
        b.c.exec(&format!("DELETE FROM {} WHERE {}", qualified(e, t), where_keys(e, d, k))).await?;
    }
    Ok(())
}

/// Copia de A a B las filas nuevas y cambiadas, por bloques.
async fn write(a: &mut Side<'_>, b: &mut Side<'_>, from: &(String, String), to: &(String, String), d: &RowDiff, replace: bool, tell: &(dyn Fn(usize) -> Res<()> + Send + Sync)) -> Res<()> {
    if !(d.whole && replace) && d.ins.is_empty() && d.upd.is_empty() && d.lacks.is_empty() {
        return Ok(());
    }
    let e = b.c.engine();
    let (ta, tb) = (a.table(&from.0, &from.1), b.table(&to.0, &to.1));
    let q = qualified(e, &tb);
    let k: Vec<usize> = if d.whole { (0..d.columns.len()).collect() } else { d.key.iter().map(|k| d.columns.iter().position(|c| c == k).unwrap()).collect() };
    let mut lacks = d.lacks.clone();
    let auto = schema::columns(b.c, &tb).await?.iter().any(|c| c.auto);
    let head = format!("INSERT INTO {q} ({}){} VALUES ", d.to.iter().map(|c| ident(e, &c.name)).collect::<Vec<_>>().join(", "), if e == Engine::Postgres && auto { " OVERRIDING SYSTEM VALUE" } else { "" });
    let (tx, rx) = tokio::sync::mpsc::channel::<Vec<Vec<Cell>>>(4);
    let mine: Vec<Column> = schema::columns(a.c, &ta).await?;
    let mine: Vec<Column> = d.columns.iter().filter_map(|n| mine.iter().find(|c| c.name == *n).cloned()).collect();
    let sql = select(a.c.engine(), &ta, &mine, !d.kinds.is_empty());
    let mut done = 0;
    let put = async {
        let mut rx = rx; // al terminar, también con un fallo, el emisor deja de leer
        while let Some(rows) = rx.recv().await {
            let mut vals = String::new();
            tell(done)?;
            for r in rows {
                let r = d.even(r);
                let id = if d.whole && replace { String::new() } else { key_of(&r, &k) };
                let missing = lacks.get_mut(&id).filter(|n| **n > 0).map(|n| *n -= 1).is_some();
                if !(d.whole && replace || missing || d.ins.contains(&id) || d.upd.contains(&id)) {
                    continue;
                }
                done += 1;
                let v: Vec<String> = if d.kinds.is_empty() { d.types.iter().zip(&r).map(|(c, v)| dump_lit(e, c, v)).collect() } else { d.kinds.iter().zip(&r).map(|(k, v)| translate::value(e, &k.1, v)).collect::<Res<_>>()? };
                if !replace && d.upd.contains(&id) {
                    let set = d.to.iter().zip(&v).enumerate().filter(|(i, _)| !k.contains(i)).map(|(_, (c, v))| format!("{} = {v}", ident(e, &c.name))).collect::<Vec<_>>().join(", ");
                    b.c.exec(&format!("UPDATE {q} SET {set} WHERE {}", where_keys(e, d, &[&id]))).await?;
                } else {
                    vals += &format!("{}({})", if vals.is_empty() { "" } else { "," }, v.join(", "));
                    // Cabe en max_allowed_packet
                    if vals.len() > 500_000 {
                        b.c.exec(&format!("{head}{vals}")).await?;
                        vals.clear();
                    }
                }
            }
            if !vals.is_empty() {
                b.c.exec(&format!("{head}{vals}")).await?;
            }
        }
        Res::Ok(())
    };
    let (r, s) = tokio::join!(put, a.c.feed(&sql, tx));
    r.and(s)
}

/// `check`: comprobar que las filas elegidas siguen siendo distintas.
async fn sync_rows(a: &mut Side<'_>, b: &mut Side<'_>, list: &[RowsOf], check: bool, say: Say<'_>) -> Res<usize> {
    let e = b.c.engine();
    let all = schema::tables(b.c, b.db).await?;
    let from = names(list);
    let tables = &other(a, b, &from).await?[..];
    let mut order: Vec<_> = by_dependency(tables, &all).into_iter().map(|t| {
        let i = tables.iter().position(|x| *x == t).unwrap();
        (from[i].clone(), t, &list[i].pick, HashSet::new())
    }).collect();
    a.snapshot().await?;
    match e {
        Engine::Mysql => b.c.exec("SET FOREIGN_KEY_CHECKS = 0").await?,
        Engine::Sqlite => b.c.exec("PRAGMA foreign_keys = OFF").await?,
        Engine::Postgres => {}
    }
    b.c.exec("BEGIN").await?;
    let mut again = vec![]; // claves foráneas y triggers por recrear
    if e == Engine::Postgres {
        // Solo un superusuario puede pausar las claves foráneas; si no, se quitan y se vuelven a crear en esta transacción
        b.c.exec("SAVEPOINT s").await?;
        if b.c.exec("SET LOCAL session_replication_role = replica").await.is_err() {
            b.c.exec("ROLLBACK TO SAVEPOINT s").await?;
            for t in &all {
                let r = b.table(&t.schema, &t.name);
                let hit = |f: &schema::ForeignKey| tables.iter().any(|x| x.1 == t.name && x.0 == t.schema || x.1 == f.ref_table && x.0 == *(if f.ref_schema.is_empty() { &t.schema } else { &f.ref_schema }));
                if !t.fks.iter().any(hit) {
                    continue;
                }
                for (n, _, add) in schema::pg_parts(b.c, &r, &t.columns).await?.fks {
                    b.c.exec(&format!("ALTER TABLE {} DROP CONSTRAINT {}", qualified(e, &r), ident(e, &n))).await?;
                    again.push(add);
                }
            }
            for r in b.c.texts("SELECT n.nspname, c.relname, t.tgname, t.tgenabled::text FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace WHERE NOT t.tgisinternal AND t.tgenabled <> 'D' ORDER BY t.oid").await? {
                let [s, t, n, mode] = [0, 1, 2, 3].map(|i| r[i].clone().unwrap_or_default());
                if !tables.contains(&(s.clone(), t.clone())) {
                    continue;
                }
                let (q, n) = (qualified(e, &b.table(&s, &t)), ident(e, &n));
                b.c.exec("SAVEPOINT s").await?;
                if b.c.exec(&format!("ALTER TABLE {q} DISABLE TRIGGER {n}")).await.is_ok() {
                    again.push(format!("ALTER TABLE {q} ENABLE {}TRIGGER {n}", match mode.as_str() { "A" => "ALWAYS ", "R" => "REPLICA ", _ => "" }));
                } else {
                    b.c.exec("ROLLBACK TO SAVEPOINT s").await?; // solo puede el dueño de la tabla
                }
            }
        }
    }
    if e == Engine::Sqlite {
        // Se quitan y se vuelven a crear en esta transacción: las filas ya vienen con lo que hicieron en A
        for t in schema::triggers(b.c).await?.into_iter().filter(|t| tables.iter().any(|x| x.1.eq_ignore_ascii_case(&t.table))) {
            b.c.exec(&format!("DROP TRIGGER {}", ident(e, &t.name))).await?;
            again.extend(t.create);
        }
    }
    let before = orphans(b, &all, tables).await?;
    let mut total = 0;
    // Los triggers de B pueden alterar lo ya copiado: se repite hasta que no quede ninguna diferencia
    for pass in 0.. {
        let mut work = vec![];
        let n = order.len();
        for (i, (x, y, pick, was)) in order.iter_mut().enumerate() {
            let text = format!("{} {} ({} de {n})", if pass == 0 { "Comparando" } else { "Comprobando" }, x.1, i + 1);
            say(text.clone())?;
            let mut d = diff_rows(a, b, x, y, 0, &|n| say(format!("{text}: {} filas leídas", thousands(n)))).await?;
            if let Some(p) = pick {
                if check && pass == 0 {
                    d.check(p, &x.1)?;
                }
                d.narrow(p, was, &x.1)?;
            }
            if d.any() {
                work.push((&*x, &*y, d));
            }
        }
        if work.is_empty() {
            break;
        }
        if pass == 3 {
            let n = &work[0].1 .1;
            return Err(if a.c.engine() == e { format!("Un trigger de la base de datos de destino sigue modificando «{n}» mientras se copia. No se cambió ningún dato.") } else { format!("«{n}» no puede guardar exactamente algunos valores del origen, o un trigger los modifica al copiarlos. Iguala también su estructura. No se cambió ningún dato.") });
        }
        for (_, (s, n), d) in work.iter().rev() {
            say(format!("Preparando {n}"))?;
            let t = b.table(s, n);
            remove(b, &t, d, d.replace).await.map_err(|m| format!("{n}: {m}"))?;
        }
        for (x, y, d) in &work {
            let n = &x.1;
            let all = if d.whole && d.replace { d.add + d.same } else { d.add + d.change };
            write(a, b, x, y, d, d.replace, &|i| say(format!("Copiando {n}: {} de {} filas", thousands(i), thousands(all)))).await.map_err(|m| format!("{n}: {m}"))?;
            if pass == 0 {
                total += d.add + d.change + d.drop;
            }
        }
    }
    for ((what, n), (_, was)) in orphans(b, &all, tables).await?.iter().zip(&before) {
        if n > was {
            return Err(format!("{} filas de {what}. Incluye también esa tabla o marca también las filas de las que dependen. No se cambió ningún dato.", n - was));
        }
    }
    if !again.is_empty() {
        if e == Engine::Postgres {
            b.c.exec("SET CONSTRAINTS ALL IMMEDIATE").await?; // no se puede alterar una tabla con comprobaciones pendientes
        }
        for s in &again {
            b.c.exec(s).await?;
        }
    }
    b.c.exec("COMMIT").await?;
    if e == Engine::Postgres {
        for (s, n) in tables {
            let q = qualified(e, &b.table(s, n));
            // Solo se adelanta: si se retrasara, repetiría números que ya se dieron
            for r in b.c.texts(&format!("SELECT a.attname, pg_get_serial_sequence({0}, a.attname) FROM pg_attribute a WHERE a.attrelid = {0}::regclass AND a.attnum > 0 AND NOT a.attisdropped AND pg_get_serial_sequence({0}, a.attname) IS NOT NULL", lit(e, &q))).await? {
                let [col, seq] = [0, 1].map(|i| r[i].clone().unwrap_or_default());
                b.c.exec(&format!("SELECT setval({}, x.m, false) FROM (SELECT COALESCE(MAX({}), 0) + 1 AS m FROM {q}) x, {seq} s WHERE x.m > s.last_value + CASE WHEN s.is_called THEN 1 ELSE 0 END", lit(e, &seq), ident(e, &col))).await?;
            }
        }
    }
    Ok(total)
}

/// Copia de seguridad con datos; devuelve su ruta.
pub async fn copy(b: &mut Side<'_>, dir: &Path, name: &str) -> Res<String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("No se pudo crear la carpeta de copias: {e}"))?;
    let clean: String = name.chars().map(|c| if c.is_alphanumeric() || "-_ ".contains(c) { c } else { '_' }).collect();
    let lite = b.c.engine() == Engine::Sqlite;
    let ext = if lite { "db" } else { "sql" };
    b.prepare().await?;
    // El archivo vacío reserva el nombre: dos copias a la vez no comparten archivo, o la segunda borraría la primera
    let path = (1..)
        .map(|i| dir.join(if i == 1 { format!("{clean}.{ext}") } else { format!("{clean} ({i}).{ext}") }))
        .find_map(|p| match std::fs::File::create_new(&p) {
            Ok(_) => Some(Ok(p)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
            Err(e) => Some(Err(io::io(e))),
        })
        .unwrap()?;
    let r = if lite { b.c.exec(&format!("VACUUM INTO {}", lit(Engine::Sqlite, &path.to_string_lossy()))).await } else { io::dump(b.c, b.db, &path, &[], true, true).await.map(|_| ()) };
    r.map_err(|m| {
        let _ = std::fs::remove_file(&path);
        format!("No se pudo guardar la copia de seguridad, así que no se cambió nada. {m}")
    })?;
    Ok(path.to_string_lossy().into_owned())
}

/// Aplica solo estructura y avisa de las filas que quedan apuntando a otras que no existen.
pub async fn apply(b: &mut Side<'_>, stmts: Vec<Stmt>, touched: &[(String, String)]) -> Res<(usize, Vec<String>)> {
    b.prepare().await?;
    let n = run_shape(b.c, stmts).await?;
    // Lo aplicado ya no se deshace: un fallo al comprobar es otro aviso, no un error
    let bad = async { let all = schema::tables(b.c, b.db).await?; orphans(b, &all, touched).await }.await;
    Ok((n, bad.map_or_else(|m: String| vec![format!("No se pudieron comprobar las relaciones. {m}")], |l| l.into_iter().filter(|x| x.1 > 0).map(|(what, n)| format!("{n} filas de {what}.")).collect())))
}

fn names(l: &[RowsOf]) -> Vec<(String, String)> {
    l.iter().map(|t| (t.schema.clone(), t.name.clone())).collect()
}

/// Cómo se escriben en B las claves de las tablas con filas elegidas una a una: si cambia, las elegidas ya no se reconocen.
/// `after`: cómo quedarán las tablas que cambian de estructura.
async fn key_types(a: &mut Side<'_>, b: &mut Side<'_>, tables: &[RowsOf], after: &[&After]) -> Res<Vec<Vec<String>>> {
    let to = other(a, b, &names(tables)).await?;
    let mut out = vec![];
    for (x, y) in tables.iter().zip(&to) {
        let mut l = vec![];
        if let Some(p) = &x.pick {
            let key: Vec<Column> = schema::columns(a.c, &a.table(&x.schema, &x.name)).await?.into_iter().filter(|c| c.pk).collect();
            if key.is_empty() {
                return Err(only_whole(&x.name));
            }
            let r = b.table(&y.0, &y.1);
            let have = if schema::objects(b.c, b.db).await?.iter().any(|o| o.schema == y.0 && o.name.eq_ignore_ascii_case(&y.1)) { schema::columns(b.c, &r).await? } else { vec![] };
            let end = after.iter().find(|x| x.is(&y.0, &y.1)).map_or_else(|| After::new("", "", have.iter(), &[]), |x| (*x).clone());
            if key.iter().any(|k| end.ty(&k.name).is_none()) {
                let l: Vec<_> = key.iter().map(|k| format!("«{}»", k.name)).collect();
                return Err(format!("Para elegir filas de «{}», el destino necesita los campos de su clave ({}). Márcalos también o iguala todas sus filas. No se cambió nada.", x.name, l.join(", ")));
            }
            if !p.on.is_empty() || !p.off.is_empty() {
                // Alargar un texto o un entero no cambia cómo se escribe
                let form = |t: &str| ["int", "char"].into_iter().find(|k| t.to_ascii_lowercase().contains(k)).map_or(t.to_string(), Into::into);
                l = have.iter().filter(|c| key.iter().any(|k| k.name.eq_ignore_ascii_case(&c.name))).map(|c| form(&c.ty)).collect();
            }
        }
        out.push(l);
    }
    Ok(out)
}

/// Comprueba, antes de tocar nada, que cada relación acabará con su tabla, sus campos y unos tipos compatibles.
async fn links(a: &mut Side<'_>, b: &mut Side<'_>, stmts: &[Stmt], after: &[&After]) -> Res<()> {
    if after.is_empty() && stmts.iter().all(|s| s.uses.is_empty() && s.asks.is_empty() && s.users.is_empty()) {
        return Ok(());
    }
    let e = b.c.engine();
    if e == Engine::Postgres && a.c.engine() == e {
        let (ea, eb) = (translate::enums(a.c).await?, translate::enums(b.c).await?);
        for x in after.iter().filter(|x| !x.gone) {
            for (c, t) in &x.cols {
                let t = t.trim_end_matches("[]");
                if ea.contains_key(t) && !eb.contains_key(t) && !stmts.iter().any(|s| s.sql.starts_with(&format!("CREATE TYPE {t} AS "))) {
                    return Err(format!("El campo «{}.{c}» usa el tipo «{t}», que no existe en el destino. Marca también ese tipo o desmarca el campo. No se cambió nada.", x.name));
                }
            }
        }
    }
    let there = schema::objects(a.c, a.db).await?;
    let changed = |s: &str, n: &str| after.iter().find(|x| x.is(s, n));
    let mut end: Vec<After> = schema::tables(b.c, b.db).await?.iter().filter(|t| changed(&t.schema, &t.name).is_none()).map(|t| After::new(&t.schema, &t.name, t.columns.iter(), &t.fks)).collect();
    end.extend(after.iter().filter(|x| !x.gone).map(|x| (*x).clone()));
    let views: Vec<String> = schema::objects(b.c, b.db).await?.into_iter().filter(|o| o.view).map(|o| format!("view {}", sql_name(e, &o.schema, &o.name))).collect();
    let strong = |k: &String| stmts.iter().filter(|x| !x.weak && x.key == *k).collect::<Vec<_>>();
    for s in stmts {
        let me = who(&s.key);
        if let Some(k) = s.asks.iter().find(|k| strong(k).iter().all(|x| x.sql.is_empty())) {
            return Err(format!("No se puede crear {me}, porque usa {}, que no estaría en el destino. Marca también ese cambio o desmarca este. No se cambió nada.", who(k)));
        }
        if let Some(k) = s.users.iter().find(|k| strong(k).is_empty()) {
            let what = s.after.as_ref().map_or(me.clone(), |t| format!("«{}»{}", t.name, if t.gone { "" } else { " (se le quita un campo)" }));
            return Err(format!("No se puede quitar o cambiar {what}, porque en el destino lo usa {}. Marca también ese cambio, si lo hay, o desmarca este. No se cambió nada.", who(k)));
        }
        for (schema, name, cols) in &s.uses {
            let key = format!("view {}", sql_name(e, schema, name));
            let own = stmts.iter().find(|x| !x.weak && x.key == key);
            if own.map_or(views.contains(&key), |x| !x.sql.is_empty()) {
                continue;
            }
            let Some(t) = end.iter().find(|t| t.is(schema, name)) else {
                return Err(format!("No se puede crear {me}, porque usa «{name}», que no estaría en el destino. Marca también «{name}» o desmarca este cambio. No se cambió nada."));
            };
            if let Some(c) = cols.iter().find(|c| t.ty(c).is_none()) {
                return Err(format!("No se puede crear {me}, porque usa el campo «{name}.{c}», que no estaría en el destino. Marca también ese campo o desmarca este cambio. No se cambió nada."));
            }
        }
    }
    for x in &end {
        for f in x.fks.iter().filter(|f| e != Engine::Mysql || f.ref_schema.is_empty()) {
            let s = if f.ref_schema.is_empty() { &x.schema } else { &f.ref_schema };
            let (child, parent) = (&x.name, &f.ref_table);
            let of = changed(s, parent);
            if of.is_none() && changed(&x.schema, child).is_none() {
                continue;
            }
            let Some(p) = end.iter().find(|p| p.is(s, parent)) else {
                if of.is_some() {
                    return Err(format!("«{child}» tiene una relación con «{parent}», que se borraría. Marca también ese cambio en «{child}» o no borres «{parent}». No se cambió nada."));
                }
                // SQLite deja apuntar a una tabla que no existe: si en A tampoco está, se copia igual
                if there.iter().any(|o| o.name.eq_ignore_ascii_case(parent)) {
                    return Err(format!("La relación de «{child}» apunta a «{parent}», que no existe en el destino. Marca también la tabla «{parent}» o desmarca la relación. No se cambió nada."));
                }
                continue;
            };
            for (c, r) in f.columns.iter().zip(&f.ref_columns).filter(|x| !x.1.is_empty()) {
                let Some(v) = p.ty(r) else {
                    return Err(format!("La relación de «{child}» apunta a «{parent}.{r}», que no estaría en el destino. Marca o desmarca los dos a la vez. No se cambió nada."));
                };
                if let Some(u) = x.ty(c).filter(|u| !mixed::joins(e, u, v)) {
                    return Err(format!("La relación entre «{child}.{c}» ({u}) y «{parent}.{r}» ({v}) no puede existir con tipos distintos. Marca el cambio de tipo en las dos tablas. No se cambió nada."));
                }
            }
        }
    }
    Ok(())
}

pub async fn sync(mut a: Side<'_>, mut b: Side<'_>, stmts: Vec<Stmt>, tables: &[RowsOf], backup: Option<(&Path, &str)>, say: Say<'_>) -> Res<Synced> {
    let mut out = Synced { backup: None, statements: 0, rows: 0 };
    a.prepare().await?;
    b.prepare().await?;
    let after: Vec<&After> = stmts.iter().filter_map(|s| s.after.as_ref()).collect();
    links(&mut a, &mut b, &stmts, &after).await?;
    let was = key_types(&mut a, &mut b, tables, &after).await?;
    let first = stmts.iter().any(|s| !s.sql.is_empty());
    if first {
        // Antes de tocar la estructura, que es como estaban cuando se eligieron
        let to = other(&mut a, &mut b, &names(tables)).await?;
        for (x, y) in tables.iter().zip(&to) {
            if let Some(p) = x.pick.as_ref().filter(|p| !p.on.is_empty() || !p.off.is_empty()) {
                say(format!("Comprobando {}", x.name))?;
                diff_rows(&mut a, &mut b, &(x.schema.clone(), x.name.clone()), y, 0, &|_| say(format!("Comprobando {}", x.name))).await?.check(p, &x.name)?;
            }
        }
    }
    if let Some((dir, name)) = backup {
        say("Guardando una copia de seguridad".into())?;
        out.backup = Some(copy(&mut b, dir, name).await?);
    }
    b.prepare().await?;
    // En MySQL los triggers nuevos esperan a que estén las filas; en los otros motores se pausan al copiarlas
    let (late, stmts): (Vec<_>, Vec<_>) = stmts.into_iter().partition(|s| b.c.engine() == Engine::Mysql && !tables.is_empty() && s.key.starts_with("trigger "));
    if !stmts.is_empty() {
        say("Aplicando la estructura".into())?;
        out.statements = match run_shape(b.c, stmts).await {
            Ok(n) => n,
            Err(m) => {
                // Los triggers que esperaban a las filas ya se quitaron: se crean igualmente
                let t = run_shape(b.c, late).await.err().filter(|t| !t.contains("already exists"));
                return Err(m + &t.map_or(String::new(), |t| format!("\n\nTambién falló un trigger. {t}")));
            }
        };
    }
    if !tables.is_empty() {
        let r = async {
            b.prepare().await?;
            if !was.iter().all(Vec::is_empty) {
                let now = key_types(&mut a, &mut b, tables, &[]).await?;
                if let Some(i) = (0..was.len()).find(|&i| !was[i].is_empty() && was[i] != now[i]) {
                    return Err(format!("La clave de «{}» cambió de tipo: vuelve a comparar sus filas antes de elegirlas.", tables[i].name));
                }
            }
            sync_rows(&mut a, &mut b, tables, !first, say).await
        }
        .await;
        let _ = a.c.exec("ROLLBACK").await;
        if r.is_err() {
            let _ = b.c.exec("ROLLBACK").await;
        }
        if b.c.engine() == Engine::Sqlite {
            b.c.exec("PRAGMA foreign_keys = ON").await?;
        }
        // Aunque las filas fallen: el trigger antiguo ya se borró
        let t = async { b.prepare().await?; run_shape(b.c, late).await }.await;
        let r = r.map_err(|m| if out.statements > 0 { format!("La estructura ya quedó igual, pero los datos no se copiaron. {m}") } else { m });
        (out.rows, out.statements) = match (r, t) {
            (Ok(n), Ok(t)) => (n, out.statements + t),
            (Ok(_), Err(t)) => return Err(format!("Las filas ya se copiaron, pero falló un trigger. {t}")),
            (Err(m), t) => return Err(m + &t.err().map_or(String::new(), |t| format!("\n\nTambién falló un trigger. {t}"))),
        };
    }
    Ok(out)
}
