//! Procedimientos, funciones, eventos y secuencias sueltas: lectura, comparación y texto para el volcado.
use crate::{
    compare::{Diff, Item, Stmt},
    db::{Conn, Engine, Res},
    ddl::{ident, lit, qualified},
    schema::TableRef,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Routine {
    /// procedure, function, event, sequence y, en MariaDB, package o package body.
    pub kind: String,
    pub schema: String,
    pub name: String,
    /// PostgreSQL: tipos de los argumentos, que distinguen las sobrecargas.
    pub args: String,
    /// PostgreSQL: argumentos tal como los pide DROP.
    pub ident: String,
    /// Sentencia sin DEFINER. Vacía solo si `blocked` dice por qué.
    pub create: String,
    /// MySQL: usuario con cuyos permisos se ejecuta, tal como lo escribe el servidor.
    pub definer: String,
    /// MySQL: ajustes de sesión con los que se creó y que cambian su significado.
    pub before: Vec<String>,
    /// Motivo por el que no se conoce su código.
    pub blocked: String,
    /// PostgreSQL: usa tablas en su firma o cuerpo, así que se crea después de ellas.
    #[serde(skip)]
    pub late: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Found {
    pub list: Vec<Routine>,
    /// Clases que esta conexión puede no ver enteras: que falte una no significa que no exista.
    pub hidden: Vec<String>,
    /// Lo que no se guarda, explicado.
    pub notes: Vec<String>,
    /// Usuarios que esta conexión puede poner como DEFINER; el primero es el suyo.
    #[serde(skip)]
    pub definers: Vec<String>,
}

const CODE: [&str; 4] = ["procedure", "function", "package", "package body"];

fn s(r: &[Option<String>], i: usize) -> String {
    r.get(i).cloned().flatten().unwrap_or_default()
}

fn note(l: &mut Vec<String>, n: String) {
    if !l.contains(&n) {
        l.push(n);
    }
}

impl Routine {
    pub fn title(&self) -> String {
        if self.args.is_empty() { self.name.clone() } else { format!("{}({})", self.name, self.args) }
    }

    fn sql_name(&self, e: Engine) -> String {
        qualified(e, &TableRef { db: String::new(), schema: self.schema.clone(), name: self.name.clone() })
    }

    pub fn drop_sql(&self, e: Engine) -> String {
        let args = if e == Engine::Postgres && self.kind != "sequence" { format!("({})", self.ident) } else { String::new() };
        format!("DROP {} IF EXISTS {}{args}", self.kind.to_uppercase(), self.sql_name(e))
    }

    fn same(&self, o: &Routine, e: Engine) -> bool {
        // MySQL no distingue mayúsculas en los nombres de rutinas y eventos
        let name = if e == Engine::Mysql && self.kind != "sequence" { self.name.to_lowercase() == o.name.to_lowercase() } else { self.name == o.name };
        // En PostgreSQL una función y un procedimiento con la misma firma son el mismo objeto
        let kind = self.kind == o.kind || e == Engine::Postgres && self.kind != "sequence" && o.kind != "sequence";
        kind && name && self.schema == o.schema && self.args == o.args
    }

    /// Nombre, argumentos y resultado: lo que PostgreSQL no deja cambiar sin borrar la función.
    fn head(&self) -> &str {
        self.create.split("\n LANGUAGE ").next().unwrap_or("")
    }

    /// Sentencia con el DEFINER si se puede conservar; si no, el aviso de que cambia.
    pub fn with_definer(&self, live: &Found) -> (String, Option<String>) {
        if self.definer.is_empty() || live.definers.is_empty() {
            return (self.create.clone(), None);
        }
        if live.definers.contains(&self.definer) {
            return (self.create.replacen("CREATE ", &format!("CREATE DEFINER={} ", self.definer), 1), None);
        }
        let invoker = self.create.contains("SQL SECURITY INVOKER");
        (self.create.clone(), (!invoker).then(|| format!("«{}» se ejecutaba con los permisos de {} (DEFINER). Aquí no se puede conservar ese usuario, así que se creará con los de {}.", self.name, self.definer, live.definers[0])))
    }

    fn unread(&self) -> String {
        format!("«{}» no se compara ni se toca: {}.", self.title(), self.blocked)
    }
}

/// Quita DEFINER de SHOW CREATE y lo devuelve aparte.
pub fn split_definer(sql: &str, kind: &str) -> (String, String) {
    let Some(rest) = sql.strip_prefix("CREATE DEFINER=") else { return (sql.into(), String::new()) };
    let cut = [format!(" {} ", kind.to_uppercase()), " AGGREGATE ".into()].iter().filter_map(|k| rest.find(k.as_str())).min();
    cut.map_or((sql.into(), String::new()), |p| (format!("CREATE{}", &rest[p..]), rest[..p].into()))
}

/// Permisos de la sesión que alcanzan a la base: (en todo el servidor, permisos).
async fn grants(c: &mut Conn, db: &str) -> Res<Vec<(bool, String)>> {
    let e = Engine::Mysql;
    let role = c.texts("SELECT CURRENT_ROLE()").await.ok().and_then(|r| r[0][0].clone()).filter(|r| r != "NONE" && !r.is_empty());
    let mut rows = c.texts("SHOW GRANTS").await?;
    if let Some(r) = role {
        rows.extend(c.texts(&format!("SHOW GRANTS FOR CURRENT_USER() USING {r}")).await.unwrap_or_default());
    }
    let mut out = vec![];
    for r in rows {
        let l = s(&r, 0);
        let Some((what, rest)) = l.strip_prefix("GRANT ").and_then(|l| l.split_once(" ON ")) else { continue };
        if rest.starts_with("*.* TO") {
            out.push((true, what.to_string()));
        } else if let Some((scope, _)) = rest.strip_prefix('`').and_then(|x| x.split_once("`.* TO")) {
            // El nombre de la base puede ser un patrón
            if c.texts(&format!("SELECT {} LIKE {}", lit(e, db), lit(e, &scope.replace("\\\\", "\\")))).await?.first().is_some_and(|r| s(r, 0) == "1") {
                out.push((false, what.to_string()));
            }
        }
    }
    Ok(out)
}

pub async fn list(c: &mut Conn) -> Res<Found> {
    match c.engine() {
        Engine::Mysql => mysql(c).await,
        Engine::Postgres => postgres(c).await,
        Engine::Sqlite => Ok(Found::default()),
    }
}

/// Permisos con los que MySQL y MariaDB dejan poner a otro usuario como DEFINER.
const SET_DEFINER: [&str; 5] = ["ALL PRIVILEGES", "SUPER", "SET_USER_ID", "SET_ANY_DEFINER", "SET USER"];

/// Usuarios que esta conexión puede poner como DEFINER; el primero es el suyo.
async fn definers(c: &mut Conn, me: &str, any: bool) -> Vec<String> {
    let e = Engine::Mysql;
    let (user, host) = me.rsplit_once('@').unwrap_or((me, ""));
    let mut out = vec![format!("{}@{}", ident(e, user), ident(e, host))];
    if any {
        out.extend(c.texts("SELECT user, host FROM mysql.user").await.unwrap_or_default().iter().map(|r| format!("{}@{}", ident(e, &s(r, 0)), ident(e, &s(r, 1)))));
    }
    out
}

/// Lo mismo, para guardar una sola rutina.
pub async fn my_definers(c: &mut Conn, db: &str) -> Res<Vec<String>> {
    let me = s(&c.texts("SELECT CURRENT_USER()").await?[0], 0);
    let any = grants(c, db).await.unwrap_or_default().iter().any(|(all, w)| *all && SET_DEFINER.iter().any(|k| w.contains(k)));
    Ok(definers(c, &me, any).await)
}

/// Código de una rutina o un evento de MySQL.
pub async fn read(c: &mut Conn, kind: &str, name: &str, maria: bool) -> Routine {
    let e = Engine::Mysql;
    let mut x = Routine { kind: kind.into(), name: name.into(), ..Default::default() };
    let r = c.texts(&format!("SHOW CREATE {} {}", kind.to_uppercase(), ident(e, name))).await;
    let col = match kind { "sequence" => 1, "event" => 3, _ => 2 };
    match r.as_ref().map(|r| r.first().and_then(|r| r[col].clone()).filter(|t| !t.trim().is_empty())) {
        Ok(Some(sql)) => (x.create, x.definer) = split_definer(&sql, kind),
        Ok(None) => x.blocked = "tu usuario no tiene permiso para leer su código (necesita SHOW_ROUTINE o ser su DEFINER)".into(),
        Err(m) => x.blocked = format!("el servidor no dejó leer su código: {m}"),
    }
    if kind == "sequence" {
        // El motor de almacenamiento no forma parte de la secuencia y ALTER SEQUENCE no lo admite
        x.create = x.create.split(" ENGINE=").next().unwrap_or("").to_string();
    } else if let (Ok(r), true) = (&r, x.blocked.is_empty()) {
        // MySQL 8 rechaza un modo que las versiones anteriores guardaban
        let mode = s(&r[0], 1).split(',').filter(|m| maria || *m != "NO_AUTO_CREATE_USER").collect::<Vec<_>>().join(",");
        x.before.push(format!("SET SESSION sql_mode = {}", lit(e, &mode)));
        if kind == "event" {
            x.before.push(format!("SET SESSION time_zone = {}", lit(e, &s(&r[0], 2))));
        }
    }
    x
}

async fn mysql(c: &mut Conn) -> Res<Found> {
    let mut out = Found::default();
    let r = c.texts("SELECT DATABASE(), CURRENT_USER(), VERSION()").await?;
    let (db, me, maria) = (s(&r[0], 0), s(&r[0], 1), s(&r[0], 2).contains("MariaDB"));
    let grants = grants(c, &db).await.unwrap_or_default();
    let may = |all: bool, l: &[&str]| grants.iter().any(|(g, w)| (*g || !all) && l.iter().any(|k| w.contains(k)));
    if !may(false, &["ALL PRIVILEGES", "EXECUTE", "CREATE ROUTINE", "ALTER ROUTINE"]) && !may(true, &["SHOW_ROUTINE", "SELECT"]) {
        out.hidden.extend(CODE.map(String::from));
        out.notes.push("Tu usuario puede no ver todos los procedimientos y funciones de esta base de datos. Para verlos necesita el permiso SHOW_ROUTINE o CREATE ROUTINE.".into());
    }
    out.definers = definers(c, &me, may(true, &SET_DEFINER)).await;
    let mut names: Vec<(String, String)> = c
        .texts("SELECT LOWER(ROUTINE_TYPE), ROUTINE_NAME FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = DATABASE() ORDER BY 1, 2")
        .await?
        .iter()
        .map(|r| (s(r, 0), s(r, 1)))
        .filter(|x| CODE.contains(&x.0.as_str()))
        .collect();
    // Sin permiso, information_schema da cero eventos; SHOW EVENTS sí lo dice
    match c.texts("SHOW EVENTS").await {
        Ok(l) => names.extend(l.iter().map(|r| ("event".into(), s(r, 1)))),
        Err(_) => {
            out.hidden.push("event".into());
            out.notes.push("Tu usuario no puede ver los eventos programados de esta base de datos: necesita el permiso EVENT.".into());
        }
    }
    if maria {
        names.extend(c.texts("SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() AND TABLE_TYPE = 'SEQUENCE' ORDER BY 1").await?.iter().map(|r| ("sequence".into(), s(r, 0))));
    }
    for (kind, name) in names {
        let x = read(c, &kind, &name, maria).await;
        out.list.push(x);
    }
    Ok(out)
}

async fn postgres(c: &mut Conn) -> Res<Found> {
    let e = Engine::Postgres;
    let mut out = Found::default();
    let mine = "n.nspname NOT LIKE 'pg\\_%' AND n.nspname <> 'information_schema'";
    let ext = |class: &str, id: &str| format!("NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid = '{class}'::regclass AND d.objid = {id} AND d.deptype = 'e')");
    let q = format!(
        "SELECT p.prokind, n.nspname, p.proname, coalesce((SELECT string_agg(format_type(t, NULL), ', ' ORDER BY o) FROM unnest(p.proargtypes) WITH ORDINALITY x(t, o)), ''), pg_get_function_identity_arguments(p.oid), CASE WHEN p.prokind <> 'a' THEN pg_get_functiondef(p.oid) END, EXISTS (SELECT 1 FROM pg_depend d LEFT JOIN pg_type t ON d.refclassid = 'pg_type'::regclass AND t.oid = d.refobjid WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid AND (t.typrelid <> 0 OR d.refclassid = 'pg_class'::regclass)) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE {mine} AND {} ORDER BY p.oid",
        ext("pg_proc", "p.oid")
    );
    let mut odd = vec![];
    for r in c.texts(&q).await? {
        let kind = if s(&r, 0) == "p" { "procedure" } else { "function" };
        let x = Routine { kind: kind.into(), schema: s(&r, 1), name: s(&r, 2), args: s(&r, 3), ident: s(&r, 4), create: s(&r, 5).trim_end().into(), late: s(&r, 6) == "true", ..Default::default() };
        if x.create.is_empty() { odd.push(format!("«{}»", x.title())) } else { out.list.push(x) }
    }
    if !odd.is_empty() {
        out.notes.push(format!("Las funciones de agregado no se guardan ni se comparan: {}.", odd.join(", ")));
    }
    // Las secuencias de una columna van con su tabla
    let q = format!(
        "SELECT n.nspname, k.relname, format_type(q.seqtypid, NULL), q.seqstart, q.seqincrement, q.seqmin, q.seqmax, q.seqcache, q.seqcycle FROM pg_sequence q JOIN pg_class k ON k.oid = q.seqrelid JOIN pg_namespace n ON n.oid = k.relnamespace WHERE {mine} AND {} AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_class'::regclass AND d.objid = k.oid AND d.deptype IN ('a', 'i')) ORDER BY 1, 2",
        ext("pg_class", "k.oid")
    );
    for r in c.texts(&q).await? {
        let v = |i: usize| s(&r, i);
        let mut x = Routine { kind: "sequence".into(), schema: v(0), name: v(1), ..Default::default() };
        x.create = format!("CREATE SEQUENCE {} AS {} START WITH {} INCREMENT BY {} MINVALUE {} MAXVALUE {} CACHE {} {}", x.sql_name(e), v(2), v(3), v(4), v(5), v(6), v(7), if v(8) == "true" { "CYCLE" } else { "NO CYCLE" });
        out.list.push(x);
    }
    Ok(out)
}

/// Diferencias que dejan las rutinas de `b` como las de `a`. Lo que no se puede leer no se compara ni se toca.
pub fn between(e: Engine, a: &Found, b: &Found, notes: &mut Vec<String>) -> Vec<Item> {
    let mut out: Vec<Item> = vec![];
    let st = |phase: u8, sql: String| Stmt { phase, sql, needs: true, ..Default::default() };
    let item = |x: &Routine, status: &'static str, a: Option<&Routine>, b: Option<&Routine>| Item {
        kind: ["procedure", "event", "sequence", "package", "package body"].into_iter().find(|k| *k == x.kind).unwrap_or("function"),
        schema: x.schema.clone(),
        name: x.title(),
        status,
        diffs: vec![Diff { kind: "sql".into(), name: String::new(), a: a.map(|x| x.create.clone()), b: b.map(|x| x.create.clone()), loses: false, needs: None, also: vec![] }],
        stmts: vec![],
        loses: false,
        note: String::new(),
    };
    for n in a.notes.iter().chain(&b.notes) {
        note(notes, n.clone());
    }
    let my = e == Engine::Mysql;
    for x in &a.list {
        let o = b.list.iter().find(|o| x.same(o, e));
        if let Some(bad) = [Some(x), o].into_iter().flatten().find(|r| !r.blocked.is_empty()) {
            note(notes, bad.unread());
            continue;
        }
        if o.is_some_and(|o| o.create == x.create && o.kind == x.kind) {
            continue;
        }
        let mut i = item(x, if o.is_some() { "change" } else { "add" }, Some(x), o);
        if e == Engine::Postgres && x.schema != "public" {
            i.stmts.push(st(0, format!("CREATE SCHEMA IF NOT EXISTS {}", ident(e, &x.schema))));
        }
        if x.kind == "sequence" {
            // ALTER conserva el valor por el que va
            i.stmts.push(st(1, if o.is_some() { x.create.replacen("CREATE ", "ALTER ", 1) } else { x.create.clone() }));
            if o.is_none() {
                i.note = "La secuencia se crea de nuevo y empieza por su valor inicial.".into();
            }
            out.push(i);
            continue;
        }
        if o.is_none() && b.hidden.contains(&x.kind) {
            i.note = format!("Tu usuario no ve todas las rutinas del destino: si «{}» ya existe allí, crearla dará un error y no se cambiará.", x.name);
        }
        let (sql, warn) = x.with_definer(b);
        // En MySQL van con las vistas, que pueden usarlas; en PostgreSQL, antes de las tablas que las usen
        let phase = if my { 8 } else { 3 };
        let mut make = Stmt { before: x.before.clone(), ..st(phase, sql) };
        if let Some(o) = o.filter(|o| my || o.head() != x.head()) {
            i.stmts.push(st(phase, o.drop_sql(e)));
            if my {
                // MySQL no puede deshacer el DROP: si falla el CREATE se devuelve la anterior
                make.undo = o.before.iter().cloned().chain([o.with_definer(b).0]).collect();
            }
            i.note = "Se borra y se vuelve a crear, porque el motor no permite cambiarla de otro modo; los permisos dados sobre ella se pierden.".into();
        }
        if let Some(w) = warn {
            i.note = [i.note.as_str(), &w].join(" ").trim().into();
        }
        i.stmts.push(make);
        out.push(i);
    }
    for o in b.list.iter().filter(|o| !a.list.iter().any(|x| x.same(o, e))) {
        if a.hidden.contains(&o.kind) {
            note(notes, format!("«{}» no se toca: no se sabe si existe en el origen, porque ese usuario no ve todas las rutinas.", o.title()));
        } else if !o.blocked.is_empty() {
            // Borrar algo cuyo código no se puede guardar no tendría vuelta atrás
            note(notes, o.unread());
        } else {
            let mut i = item(o, "drop", None, Some(o));
            i.stmts.push(st(10, o.drop_sql(e)));
            out.push(i);
        }
    }
    out
}

/// Texto que crea la rutina en un volcado. Si no se pudo leer, un aviso en su lugar.
pub fn script(e: Engine, x: &Routine, drop: bool) -> String {
    if !x.blocked.is_empty() {
        return format!("-- AVISO: falta «{}» ({}): {}\n\n", x.title(), x.kind, x.blocked.replace('\n', " "));
    }
    let gone = if drop { format!("{};\n", x.drop_sql(e)) } else { String::new() };
    if x.kind == "sequence" {
        return format!("{};\n\n", x.create.replacen("SEQUENCE ", "SEQUENCE IF NOT EXISTS ", 1));
    }
    if e != Engine::Mysql {
        // CREATE OR REPLACE ya sustituye la función, y borrarla fallaría si algo la usa
        return format!("{};\n\n", x.create);
    }
    let d = ["$$", "//", "@@", "$$$$", "@@@@"].into_iter().find(|d| !x.create.contains(d)).unwrap_or("|~|~|");
    let set: String = x.before.iter().map(|s| format!("{s};\n")).collect();
    format!("{gone}SET @MODO = @@SQL_MODE, @ZONA = @@TIME_ZONE;\n{set}DELIMITER {d}\n{}{d}\nDELIMITER ;\nSET SQL_MODE = @MODO, TIME_ZONE = @ZONA;\n\n", x.create)
}

/// Bases propias (r_*) en MySQL, MariaDB y PostgreSQL.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        compare::{self, Side},
        db::{Config, Ssl},
        versions,
    };

    async fn open(engine: Engine, port: u16, user: &str, db: &str) -> Conn {
        let cfg = Config { id: String::new(), name: "t".into(), engine, host: "127.0.0.1".into(), port, user: user.into(), database: db.into(), ssl: Ssl::Prefer, save_password: false, ..serde_json::from_str("{\"name\":\"\",\"engine\":\"mysql\"}").unwrap() };
        Conn::open(&cfg, "", "").await.unwrap()
    }
    async fn all(c: &mut Conn, l: &[&str]) {
        for s in l {
            c.exec(s).await.unwrap_or_else(|m| panic!("{s}: {m}"));
        }
    }
    fn port(k: &str) -> Option<u16> {
        std::env::var(k).ok().map(|p| p.parse().unwrap())
    }
    async fn one(c: &mut Conn, q: &str) -> String {
        c.texts(q).await.unwrap_or_else(|m| panic!("{q}: {m}"))[0][0].clone().unwrap_or_default()
    }

    /// Guarda, cambia, restaura y comprueba que queda igual, en los dos sentidos.
    async fn round(c: &mut Conn, db: &str, dir: &std::path::Path, id: &str, back: &str) {
        for v in [id, back] {
            let p = versions::preview(dir, &mut Side { db, c }, v, &None).await.unwrap();
            assert!(!p.items.is_empty());
            let r = versions::restore(dir, &mut Side { db, c }, v, &None, &p.sql, None).await.unwrap_or_else(|m| panic!("{m}\n{:#?}", p.sql));
            assert!(r.left.is_empty(), "{:?}\n{:#?}", r.left, p.sql);
        }
    }

    async fn my_tour(port: u16, tag: &str) {
        let e = Engine::Mysql;
        let mut k = open(e, port, "root", "").await;
        let (db, low, mid) = (format!("r_{tag}"), format!("r_low_{tag}"), format!("r_mid_{tag}"));
        all(&mut k, &[&format!("drop database if exists {db}"), &format!("create database {db}"), &format!("drop user if exists {low}, {mid}, {tag}_def"), &format!("create user {low}, {mid}, {tag}_def"),
            &format!("grant select, show view, trigger, execute, event on {db}.* to {low}"), &format!("grant select on {db}.* to {mid}")]).await;
        let maria = one(&mut k, "select version()").await.contains("Maria");
        let mut c = open(e, port, "root", &db).await;
        let make = [
            "create table t(id int primary key, n int)",
            "create function f(a varchar(20)) returns varchar(20) deterministic return concat(a, '\\\\', 'ñ;')",
            &format!("create definer=`{tag}_def`@`%` procedure p(in a int, out b varchar(9)) comment 'x' begin set b = 'a;b'; select 1; end"),
            "create definer=`nadie`@`%` procedure q() begin select 2; end",
            "create view v as select f(n) as x from t",
            "create event ev on schedule every 1 day starts '2030-01-01 05:00:00' disable do begin select 1; end",
        ];
        all(&mut c, &make).await;
        // Un modo SQL propio cambia lo que hace la rutina, así que se conserva
        all(&mut c, &["set sql_mode = 'ANSI_QUOTES'", "create procedure modo() select \"id\" from t", "set sql_mode = default"]).await;
        if maria {
            all(&mut c, &["create sequence s1 start with 5 increment by 2", "create table u(id bigint default nextval(s1) primary key)", "select nextval(s1)"]).await;
        }
        let dir = std::env::temp_dir().join(format!("castorsin-r-{}", uuid::Uuid::new_v4()));
        let v1 = versions::snapshot(&dir, &mut Side { db: &db, c: &mut c }, "Inicial", "", false).await.unwrap().unwrap();
        all(&mut c, &["drop view v", "drop function f", "drop procedure p", "create procedure p(in a int) begin select a; end", "drop procedure modo", "drop event ev", "create procedure nueva() select 9", "drop procedure q"]).await;
        if maria {
            all(&mut c, &["drop table u", "alter sequence s1 increment by 7", "create sequence s2"]).await;
        }
        let v2 = versions::snapshot(&dir, &mut Side { db: &db, c: &mut c }, "Cambiada", "", false).await.unwrap().unwrap();
        let p = versions::preview(&dir, &mut Side { db: &db, c: &mut c }, &v1.id, &None).await.unwrap();
        assert_eq!(p.lost_routines, if maria { vec!["nueva", "s2"] } else { vec!["nueva"] });
        assert!(p.items.iter().any(|i| i.name == "q" && i.note.contains("nadie")), "{:#?}", p.items);
        assert!(p.items.iter().all(|i| i.kind != "table" || i.name == "u"), "{:#?}", p.items);
        round(&mut c, &db, &dir, &v1.id, &v2.id).await;
        let p = versions::preview(&dir, &mut Side { db: &db, c: &mut c }, &v1.id, &None).await.unwrap();
        versions::restore(&dir, &mut Side { db: &db, c: &mut c }, &v1.id, &None, &p.sql, None).await.unwrap();
        let f = list(&mut c).await.unwrap();
        let get = |n: &str| f.list.iter().find(|r| r.name == n).unwrap().clone();
        assert_eq!((get("p").definer, get("q").definer), (format!("`{tag}_def`@`%`"), "`root`@`localhost`".to_string()));
        assert!(get("modo").before[0].contains("ANSI_QUOTES"), "{:?}", get("modo"));
        assert_eq!(one(&mut c, "select f('z')").await, "z\\ñ;");
        c.exec("call modo()").await.unwrap();

        // El texto del volcado se puede ejecutar entero en otra base
        let text: String = f.list.iter().map(|r| script(e, r, true)).collect();
        all(&mut k, &[&format!("drop database if exists {db}_b"), &format!("create database {db}_b")]).await;
        let mut b = open(e, port, "root", &format!("{db}_b")).await;
        for _ in 0..2 {
            for (x, y) in crate::split::split(e, &text) {
                b.exec(&text[x..y]).await.unwrap_or_else(|m| panic!("{m}\n{}", &text[x..y]));
            }
        }
        let g = list(&mut b).await.unwrap();
        assert!(between(e, &f, &g, &mut vec![]).is_empty(), "{:#?}", between(e, &f, &g, &mut vec![]));
        assert!(g.list.iter().find(|r| r.name == "modo").unwrap().before == get("modo").before);

        // Si el CREATE falla tras el DROP, vuelve la rutina anterior
        let m = compare::model(&mut Side { db: &db, c: &mut c }).await.unwrap();
        let mut bad = m.clone();
        let l = &mut bad.routines.as_mut().unwrap().list;
        l.iter_mut().find(|r| r.name == "p").unwrap().create = "CREATE PROCEDURE `p`() esto no es SQL".into();
        let st = compare::between(e, &bad, &m).items.into_iter().flat_map(|i| i.stmts).collect();
        assert!(compare::apply(&mut Side { db: &db, c: &mut c }, st, &[]).await.is_err());
        let now = compare::model(&mut Side { db: &db, c: &mut c }).await.unwrap();
        assert!(compare::between(e, &m, &now).items.is_empty(), "la rutina se perdió");

        // Sin permiso para leer el cuerpo: se avisa y no se toca
        let mut l = open(e, port, &low, &db).await;
        let v3 = versions::snapshot(&dir, &mut Side { db: &db, c: &mut l }, "Sin permisos", "", false).await.unwrap().unwrap();
        let f = list(&mut l).await.unwrap();
        assert!(f.list.iter().filter(|r| CODE.contains(&r.kind.as_str())).all(|r| r.create.is_empty() && !r.blocked.is_empty()), "{f:#?}");
        all(&mut c, &["drop procedure p", "create procedure p() select 3"]).await;
        let p3 = versions::preview(&dir, &mut Side { db: &db, c: &mut c }, &v3.id, &None).await.unwrap();
        assert!(p3.sql.is_empty() && p3.notes.iter().any(|n| n.contains("«p»") && n.contains("permiso")), "{p3:#?}");
        // Quien no ve las rutinas no puede hacer que se borren
        let mut m = open(e, port, &mid, &db).await;
        let v4 = versions::snapshot(&dir, &mut Side { db: &db, c: &mut m }, "Ciega", "", false).await;
        if let Ok(Some(v4)) = v4 {
            let p4 = versions::preview(&dir, &mut Side { db: &db, c: &mut c }, &v4.id, &None).await.unwrap();
            assert!(p4.lost_routines.iter().all(|n| n.starts_with('s')) && p4.notes.iter().any(|n| n.contains("EVENT")), "{p4:#?}");
        }

        // Una versión del formato anterior se abre y no toca las rutinas
        let file = versions::file(&dir, &v1.id);
        let mut j: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        j["model"].as_object_mut().unwrap().remove("routines");
        std::fs::write(&file, j.to_string()).unwrap();
        let old = versions::preview(&dir, &mut Side { db: &db, c: &mut c }, &v1.id, &None).await.unwrap();
        assert!(old.sql.is_empty() && old.notes.len() == 1, "{old:#?}");
        assert!(versions::timeline(&dir, e, &None).unwrap().damaged.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
        all(&mut k, &[&format!("drop database {db}"), &format!("drop database {db}_b"), &format!("drop user {low}, {mid}, {tag}_def")]).await;
    }

    #[tokio::test]
    async fn routines_mysql() {
        if let Some(p) = port("CASTORSIN_TEST_MYSQL") {
            my_tour(p, "my").await;
        }
    }

    #[tokio::test]
    async fn routines_mariadb() {
        if let Some(p) = port("CASTORSIN_TEST_MARIA") {
            my_tour(p, "ma").await;
            let mut c = open(Engine::Mysql, p, "root", "").await;
            all(&mut c, &["drop database if exists r_pk", "create database r_pk", "use r_pk", "set sql_mode = 'ORACLE'",
                "create package pk as function uno return int; end", "create package body pk as function uno return int as begin return 1; end; end"]).await;
            let f = list(&mut c).await.unwrap();
            assert_eq!(f.list.iter().map(|r| r.kind.as_str()).collect::<Vec<_>>(), ["package", "package body"]);
            assert!(f.list.iter().all(|r| r.create.starts_with("CREATE PACKAGE")), "{f:#?}");
            all(&mut c, &["drop package pk"]).await;
            let gone = list(&mut c).await.unwrap();
            let st = between(Engine::Mysql, &f, &gone, &mut vec![]).into_iter().flat_map(|i| i.stmts).collect();
            compare::apply(&mut Side { db: "r_pk", c: &mut c }, st, &[]).await.unwrap();
            assert!(between(Engine::Mysql, &f, &list(&mut c).await.unwrap(), &mut vec![]).is_empty());
            all(&mut c, &["drop database r_pk"]).await;
        }
    }

    #[tokio::test]
    async fn routines_postgres() {
        let Some(p) = port("CASTORSIN_TEST_PG") else { return };
        let e = Engine::Postgres;
        let mut k = open(e, p, "postgres", "postgres").await;
        all(&mut k, &["drop database if exists r_pg with (force)", "create database r_pg"]).await;
        let mut c = open(e, p, "postgres", "r_pg").await;
        all(&mut c, &[
            "create schema otro", "create schema solo", "create type animo as enum ('a','b')",
            "create function doble(a int) returns int language sql immutable as $$ select a * 2 $$",
            "create function doble(a text) returns text language plpgsql as $f$ begin return a || $$;$$ || a; end $f$",
            "create table t(id int primary key, n int default doble(4), g int generated always as (doble(id)) stored, e animo)",
            "create function otro.filas(x animo default 'a') returns setof t language sql as $$ select * from t where e = x $$",
            "create function atomica() returns bigint language sql begin atomic select count(*) from t; end",
            "create procedure solo.p(inout a int) language plpgsql as $$ begin a := a + 1; end $$",
            "create view v as select doble(id) as d, doble('x'::text) as s from t", "create view w as select d from v",
            "create function tf() returns trigger language plpgsql as $$ begin new.n := 7; return new; end $$", "create trigger tr before insert on t for each row execute function tf()",
            "create aggregate suma(int) (sfunc = int4pl, stype = int)", "create sequence otro.sec start 10 increment 5", "insert into t(id) values (1)",
        ]).await;
        // Las de una extensión no son del usuario
        let ext = c.exec("create extension if not exists pgcrypto").await.is_ok();
        let f = list(&mut c).await.unwrap();
        assert_eq!(f.list.len(), 7, "{:?}", f.list.iter().map(Routine::title).collect::<Vec<_>>());
        assert!(f.notes[0].contains("suma"), "{ext} {:?}", f.notes);
        let dir = std::env::temp_dir().join(format!("castorsin-r-{}", uuid::Uuid::new_v4()));
        let v1 = versions::snapshot(&dir, &mut Side { db: "r_pg", c: &mut c }, "Inicial", "", false).await.unwrap().unwrap();
        all(&mut c, &[
            // Cambia el resultado: obliga a borrar la función y las vistas que la usan
            "drop view w", "drop view v", "drop function doble(text)", "create function doble(b text) returns int language sql as $$ select 1 $$", "create view v as select doble('x'::text) as s", "create view w as select s from v",
            "drop schema solo cascade", "drop function otro.filas", "drop function atomica", "drop table t", "drop function doble(int)", "drop function tf",
            "create function nueva(a int, variadic b text[]) returns table(x int) language sql as $$ select 1 $$", "alter sequence otro.sec increment 9", "create sequence suelta",
        ]).await;
        let v2 = versions::snapshot(&dir, &mut Side { db: "r_pg", c: &mut c }, "Cambiada", "", false).await.unwrap().unwrap();
        let p = versions::preview(&dir, &mut Side { db: "r_pg", c: &mut c }, &v1.id, &None).await.unwrap();
        assert_eq!(p.lost_routines, ["nueva(integer, text[])", "suelta"]);
        round(&mut c, "r_pg", &dir, &v1.id, &v2.id).await;
        round(&mut c, "r_pg", &dir, &v1.id, &v2.id).await;
        // Restaurar solo la tabla trae la función de su trigger y no toca lo demás
        let p = versions::preview(&dir, &mut Side { db: "r_pg", c: &mut c }, &v1.id, &None).await.unwrap();
        versions::restore(&dir, &mut Side { db: "r_pg", c: &mut c }, &v1.id, &None, &p.sql, None).await.unwrap();
        all(&mut c, &["create or replace function tf() returns trigger language plpgsql as $$ begin return null; end $$", "create or replace function doble(a int) returns int language sql immutable as $$ select a * 3 $$"]).await;
        let only = Some(("public".to_string(), "t".to_string()));
        let p = versions::preview(&dir, &mut Side { db: "r_pg", c: &mut c }, &v1.id, &only).await.unwrap();
        assert_eq!(p.items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["tf"]);
        versions::restore(&dir, &mut Side { db: "r_pg", c: &mut c }, &v1.id, &only, &p.sql, None).await.unwrap();
        all(&mut c, &["insert into t(id) values (5)"]).await;
        assert_eq!(one(&mut c, "select n from t where id = 5").await, "7");
        // Volcado: las que usan tablas van detrás
        let f = list(&mut c).await.unwrap();
        assert_eq!(f.list.iter().filter(|r| r.late).map(|r| r.name.as_str()).collect::<Vec<_>>(), ["filas", "atomica"]);
        std::fs::remove_dir_all(dir).unwrap();
        drop(c);
        all(&mut k, &["drop database if exists r_pg with (force)"]).await;
    }
}
