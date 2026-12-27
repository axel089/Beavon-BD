//! Usuarios del servidor y a qué bases llegan, resumido en niveles.
use crate::{
    db::{Conn, Engine, Res},
    ddl::{comment_lit, ident, lit},
    meta, schema, App, S,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct User {
    pub name: String,
    /// MySQL: desde dónde entra; `%` es cualquier equipo.
    #[serde(default)]
    pub host: String,
}

#[derive(Debug, Serialize)]
pub struct Listed {
    #[serde(flatten)]
    pub user: User,
    pub admin: bool,
    /// Es con el que se ha entrado.
    pub me: bool,
    /// Puede iniciar sesión; si no, es un rol.
    pub login: bool,
    pub note: String,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Access {
    pub db: String,
    /// none, read, write, full o custom.
    pub level: &'static str,
    pub note: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    None,
    Read,
    Write,
    Full,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Act {
    Create { user: User, password: String, admin: bool },
    Password { user: User, password: String },
    Drop { user: User },
    Admin { user: User, on: bool },
    Access { user: User, db: String, level: Level },
}

/// Una orden y la base en la que hay que darla.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub db: String,
    pub sql: String,
}

const READ: [&str; 2] = ["SELECT", "SHOW VIEW"];
const WRITE: [&str; 6] = ["SELECT", "INSERT", "UPDATE", "DELETE", "EXECUTE", "SHOW VIEW"];
/// Lo que tiene quien recibió ALL PRIVILEGES en una base; cada versión añade alguno más.
const FULL: [&str; 12] = ["SELECT", "INSERT", "UPDATE", "DELETE", "CREATE", "DROP", "ALTER", "INDEX", "REFERENCES", "TRIGGER", "EXECUTE", "CREATE VIEW"];
const SYSTEM: [&str; 4] = ["information_schema", "performance_schema", "mysql", "sys"];
const PG_OWN: &str = "n.nspname NOT LIKE 'pg\\_%' AND n.nspname <> 'information_schema'";

fn s(r: &[Option<String>], i: usize) -> String {
    r.get(i).cloned().flatten().unwrap_or_default()
}

impl User {
    fn sql(&self, e: Engine) -> String {
        // lit() puede dar un hexadecimal, que aquí MySQL no admite
        if e == Engine::Mysql { format!("{}@{}", comment_lit(&self.name), comment_lit(&self.host)) } else { ident(e, &self.name) }
    }
    /// Como lo escribe information_schema en GRANTEE.
    fn grantee(&self) -> String {
        format!("'{}'@'{}'", self.name, self.host)
    }
}

pub async fn list(c: &mut Conn) -> Res<Vec<Listed>> {
    if c.engine() == Engine::Postgres {
        let r = c.texts("SELECT rolname, rolsuper, rolcanlogin, rolname = current_user, rolcreatedb, rolcreaterole FROM pg_roles WHERE rolname NOT LIKE 'pg\\_%' ORDER BY rolcanlogin DESC, rolname").await?;
        let yes = |r: &[Option<String>], i| s(r, i) == "true";
        return Ok(r
            .iter()
            .map(|r| Listed {
                user: User { name: s(r, 0), host: String::new() },
                admin: yes(r, 1),
                login: yes(r, 2),
                me: yes(r, 3),
                note: [(4, "crea BD"), (5, "crea usuarios")].iter().filter(|x| !yes(r, 1) && yes(r, x.0)).map(|x| x.1).collect::<Vec<_>>().join(", "),
            })
            .collect());
    }
    let me = s(&c.texts("SELECT CURRENT_USER()").await?[0], 0);
    let r = c.texts("SELECT User, Host FROM mysql.user ORDER BY User, Host").await.map_err(|m| format!("Tu usuario no tiene permiso para ver los usuarios del servidor. {m}"))?;
    let all = c.texts("SELECT GRANTEE, SUM(PRIVILEGE_TYPE IN ('SELECT','INSERT','UPDATE','DELETE','CREATE','DROP','CREATE USER')), SUM(PRIVILEGE_TYPE <> 'USAGE') FROM information_schema.USER_PRIVILEGES GROUP BY GRANTEE").await?;
    Ok(r.iter()
        .map(|r| User { name: s(r, 0), host: s(r, 1) })
        .filter(|u| !u.name.starts_with("mysql.") && u.name != "mariadb.sys")
        .map(|user| {
            let g = all.iter().find(|r| s(r, 0) == user.grantee());
            let n = |i| g.and_then(|r| s(r, i).parse::<f64>().ok()).unwrap_or(0.0);
            let admin = n(1) >= 7.0;
            Listed { me: format!("{}@{}", user.name, user.host) == me, admin, login: true, note: if !admin && n(2) > 0.0 { "tiene permisos sueltos en todo el servidor".into() } else { String::new() }, user }
        })
        .collect())
}

fn unescape(p: &str) -> String {
    p.replace("\\_", "_").replace("\\%", "%")
}

fn level_of(p: &BTreeSet<String>) -> &'static str {
    let has = |l: &[&str]| l.iter().all(|k| p.contains(*k));
    if p.is_empty() {
        "none"
    } else if has(&FULL) {
        "full"
    } else if has(&WRITE) && p.len() == WRITE.len() {
        "write"
    } else if p.contains("SELECT") && p.iter().all(|x| READ.contains(&x.as_str())) {
        "read"
    } else {
        "custom"
    }
}

/// Permisos dados sobre cada nombre de base, tal como están escritos: (patrón, permisos).
async fn my_grants(c: &mut Conn, u: &User) -> Res<Vec<(String, BTreeSet<String>)>> {
    let mut out: Vec<(String, BTreeSet<String>)> = vec![];
    for r in c.texts(&format!("SELECT TABLE_SCHEMA, PRIVILEGE_TYPE FROM information_schema.SCHEMA_PRIVILEGES WHERE GRANTEE = {} ORDER BY TABLE_SCHEMA", lit(Engine::Mysql, &u.grantee()))).await? {
        if out.last().is_none_or(|x| x.0 != s(&r, 0)) {
            out.push((s(&r, 0), Default::default()));
        }
        out.last_mut().unwrap().1.insert(s(&r, 1));
    }
    Ok(out)
}

async fn my_access(c: &mut Conn, u: &User) -> Res<Vec<Access>> {
    let grants = my_grants(c, u).await?;
    let loose = c.texts(&format!("SELECT TABLE_SCHEMA, COUNT(DISTINCT TABLE_NAME) FROM information_schema.TABLE_PRIVILEGES WHERE GRANTEE = {} GROUP BY TABLE_SCHEMA", lit(Engine::Mysql, &u.grantee()))).await?;
    let mut out = vec![];
    for db in schema::databases(c).await?.into_iter().filter(|d| !SYSTEM.contains(&d.as_str())) {
        let all: BTreeSet<String> = grants.iter().filter(|g| unescape(&g.0) == db).flat_map(|g| g.1.clone()).collect();
        let level = level_of(&all);
        let mut note = vec![];
        if level == "custom" {
            note.push(all.iter().map(|x| x.to_lowercase()).collect::<Vec<_>>().join(", "));
        }
        if let Some(r) = loose.iter().find(|r| s(r, 0) == db) {
            note.push(format!("permisos propios en {} tabla(s)", s(r, 1)));
        }
        // Un permiso dado a «app%» alcanza a varias bases
        if let Some(g) = grants.iter().find(|g| unescape(&g.0) != db && g.0.replace("\\%", "").contains('%') && wild(&g.0, &db)) {
            note.push(format!("también le alcanza el permiso dado a «{}»", g.0));
        }
        out.push(Access { db, level, note: note.join("; ") });
    }
    Ok(out)
}

/// Comparación de MySQL para nombres de base: `%` y `_` son comodines salvo tras una barra.
fn wild(p: &str, s: &str) -> bool {
    let mut c = p.chars();
    match c.next() {
        None => s.is_empty(),
        Some('%') => s.char_indices().map(|x| x.0).chain([s.len()]).any(|i| wild(c.as_str(), &s[i..])),
        Some('\\') if p.len() > 1 => {
            let x = c.next().unwrap();
            s.strip_prefix(x).is_some_and(|r| wild(c.as_str(), r))
        }
        Some(x) => {
            let mut t = s.chars();
            t.next().is_some_and(|y| x == '_' || x == y) && wild(c.as_str(), t.as_str())
        }
    }
}

/// Nivel que tiene en la base conectada, contando lo que le llega por sus roles o por ser el dueño.
pub async fn pg_level(c: &mut Conn, u: &User) -> Res<Access> {
    let e = Engine::Postgres;
    let r = lit(e, &u.name);
    let can = |p: &str| format!("has_table_privilege({r}, k.oid, '{p}')");
    let q = format!(
        "SELECT current_database(), count(*), sum(CASE WHEN {0} THEN 1 ELSE 0 END), sum(CASE WHEN {0} AND {1} AND {2} AND {3} THEN 1 ELSE 0 END), sum(CASE WHEN {1} OR {2} OR {3} THEN 1 ELSE 0 END), sum(CASE WHEN {4} THEN 1 ELSE 0 END), has_database_privilege({r}, current_database(), 'CREATE') FROM pg_class k JOIN pg_namespace n ON n.oid = k.relnamespace WHERE k.relkind IN ('r','p') AND {PG_OWN}",
        format!("has_schema_privilege({r}, n.oid, 'USAGE') AND {}", can("SELECT")),
        can("INSERT"),
        can("UPDATE"),
        can("DELETE"),
        can("TRUNCATE")
    );
    let r1 = c.texts(&q).await?.remove(0);
    let n = |i: usize| s(&r1, i).parse::<u64>().unwrap_or(0);
    let (total, read, write, some, full, create) = (n(1), n(2), n(3), n(4), n(5), s(&r1, 6) == "true");
    let (mut level, mut note) = ("none", String::new());
    if total == 0 {
        // Sin tablas solo se puede mirar lo que recibirá en las que vengan
        let d = c.texts(&format!("SELECT a.privilege_type FROM pg_default_acl d, aclexplode(d.defaclacl) a JOIN pg_roles r ON r.oid = a.grantee WHERE d.defaclobjtype = 'r' AND r.rolname = {r}")).await?;
        let has = |k: &str| d.iter().any(|x| s(x, 0) == k);
        level = if create { "full" } else if has("INSERT") { "write" } else if has("SELECT") { "read" } else { "none" };
        note = "la base de datos aún no tiene tablas".into();
    } else if full == total && write == total && create {
        level = "full";
    } else if write == total {
        level = "write";
    } else if read == total && some == 0 {
        level = "read";
    } else if read + some + full > 0 {
        level = "custom";
        note = format!("lee {read} de {total} tablas y escribe en {some}");
    }
    Ok(Access { db: s(&r1, 0), level, note })
}

/// Órdenes para un cambio. En PostgreSQL `c` debe estar en la base de la que se habla.
pub async fn plan(c: &mut Conn, act: &Act) -> Res<Vec<Step>> {
    let e = c.engine();
    let here = |sql: String| Step { db: String::new(), sql };
    let my = e == Engine::Mysql;
    let pass = |p: &str| if my { comment_lit(p) } else { lit(e, p) };
    Ok(match act {
        Act::Create { user, password, admin } => {
            if user.name.trim().is_empty() {
                return Err("Falta el nombre del usuario.".into());
            }
            let u = user.sql(e);
            let mut v = vec![here(if my { format!("CREATE USER {u} IDENTIFIED BY {}", pass(password)) } else { format!("CREATE ROLE {u} LOGIN{} PASSWORD {}", if *admin { " SUPERUSER" } else { "" }, pass(password)) })];
            if my && *admin {
                v.push(here(format!("GRANT ALL PRIVILEGES ON *.* TO {u} WITH GRANT OPTION")));
            }
            v
        }
        Act::Password { user, password } => {
            let u = user.sql(e);
            // MySQL 5.7.6 y MariaDB 10.2 trajeron ALTER USER con contraseña
            let old = my && { c.maria().await?; let v = c.number(); v < 50706 || (100000..100200).contains(&v) };
            vec![here(if old { format!("SET PASSWORD FOR {u} = PASSWORD({})", pass(password)) } else if my { format!("ALTER USER {u} IDENTIFIED BY {}", pass(password)) } else { format!("ALTER ROLE {u} PASSWORD {}", pass(password)) })]
        }
        Act::Admin { user, on } => {
            let u = user.sql(e);
            match (my, on) {
                (true, true) => vec![here(format!("GRANT ALL PRIVILEGES ON *.* TO {u} WITH GRANT OPTION"))],
                (true, false) => {
                    let mut v = vec![here(format!("REVOKE ALL PRIVILEGES ON *.* FROM {u}")), here(format!("REVOKE GRANT OPTION ON *.* FROM {u}"))];
                    // MySQL 8 retira con ello también los permisos de cada base: se vuelven a dar
                    v.extend(c.texts(&format!("SHOW GRANTS FOR {u}")).await?.iter().map(|r| s(r, 0)).filter(|g| g.contains(" ON ") && !g.contains(" ON *.* ")).map(here));
                    v
                }
                (false, _) => vec![here(format!("ALTER ROLE {u} {}SUPERUSER", if *on { "" } else { "NO" }))],
            }
        }
        Act::Drop { user } => {
            let u = user.sql(e);
            if my {
                return Ok(vec![here(format!("DROP USER {u}"))]);
            }
            // PostgreSQL no borra un rol del que dependa algo: sus tablas pasan a quien lo borra y se retiran sus permisos
            let r = c.texts(&format!("SELECT DISTINCT d.datname FROM pg_shdepend s JOIN pg_database d ON d.oid = s.dbid OR (s.dbid = 0 AND d.datname = current_database()) WHERE s.refclassid = 'pg_authid'::regclass AND s.refobjid = (SELECT oid FROM pg_roles WHERE rolname = {}) AND d.datallowconn ORDER BY 1", lit(e, &user.name))).await?;
            let me = ident(e, &s(&c.texts("SELECT current_user").await?[0], 0));
            let mut v: Vec<Step> = r.iter().flat_map(|r| [format!("REASSIGN OWNED BY {u} TO {me}"), format!("DROP OWNED BY {u}")].map(|sql| Step { db: s(r, 0), sql })).collect();
            v.push(here(format!("DROP ROLE {u}")));
            v
        }
        Act::Access { user, db, level } if my => {
            let u = user.sql(e);
            let grants: Vec<_> = my_grants(c, user).await?.into_iter().filter(|g| unescape(&g.0) == *db).collect();
            // En un GRANT, `_` y `%` son comodines salvo que el servidor use revocaciones parciales
            let plain = c.texts("SELECT @@partial_revokes").await.is_ok_and(|r| s(&r[0], 0) == "1");
            let to = if plain { db.clone() } else { db.replace('_', "\\_").replace('%', "\\%") };
            let on = |p: &str| format!("{}.*", ident(e, p));
            let want: &[&str] = match level { Level::None => &[], Level::Read => &READ, Level::Write => &WRITE, Level::Full => &["ALL PRIVILEGES"] };
            let mut v = vec![];
            // Primero se da y luego se quita lo que sobre: si algo falla, no se queda sin nada
            if !want.is_empty() {
                v.push(here(format!("GRANT {} ON {} TO {u}", want.join(", "), on(&to))));
            }
            for (p, have) in &grants {
                if want.is_empty() || *p != to {
                    v.push(here(format!("REVOKE ALL PRIVILEGES ON {} FROM {u}", on(p))));
                } else if *level != Level::Full {
                    let extra: Vec<&str> = have.iter().map(String::as_str).filter(|x| !want.contains(x)).collect();
                    if !extra.is_empty() {
                        v.push(here(format!("REVOKE {} ON {} FROM {u}", extra.join(", "), on(p))));
                    }
                }
            }
            v
        }
        Act::Access { user, db, level } => {
            let u = user.sql(e);
            let d = ident(e, db);
            let now = pg_level(c, user).await?.level;
            let spaces: Vec<String> = c.texts(&format!("SELECT n.nspname FROM pg_namespace n WHERE {PG_OWN} ORDER BY 1")).await?.iter().map(|r| ident(e, &s(r, 0))).collect();
            let mut v = vec![];
            if now != "none" {
                v.push(format!("REVOKE ALL ON DATABASE {d} FROM {u}"));
                for n in &spaces {
                    v.push(format!("REVOKE ALL ON ALL TABLES IN SCHEMA {n} FROM {u}"));
                    v.push(format!("REVOKE ALL ON ALL SEQUENCES IN SCHEMA {n} FROM {u}"));
                    v.push(format!("REVOKE ALL ON SCHEMA {n} FROM {u}"));
                    v.push(format!("ALTER DEFAULT PRIVILEGES IN SCHEMA {n} REVOKE ALL ON TABLES FROM {u}"));
                    v.push(format!("ALTER DEFAULT PRIVILEGES IN SCHEMA {n} REVOKE ALL ON SEQUENCES FROM {u}"));
                }
            }
            let (on_db, on_schema, on_tables, on_seq) = match level {
                Level::None => ("", "", "", ""),
                Level::Read => ("CONNECT", "USAGE", "SELECT", "SELECT"),
                Level::Write => ("CONNECT, TEMPORARY", "USAGE", "SELECT, INSERT, UPDATE, DELETE", "USAGE, SELECT"),
                Level::Full => ("ALL", "ALL", "ALL", "ALL"),
            };
            if !on_db.is_empty() {
                v.push(format!("GRANT {on_db} ON DATABASE {d} TO {u}"));
                for n in &spaces {
                    v.push(format!("GRANT {on_schema} ON SCHEMA {n} TO {u}"));
                    v.push(format!("GRANT {on_tables} ON ALL TABLES IN SCHEMA {n} TO {u}"));
                    v.push(format!("GRANT {on_seq} ON ALL SEQUENCES IN SCHEMA {n} TO {u}"));
                    // Las tablas que se creen después con este usuario
                    v.push(format!("ALTER DEFAULT PRIVILEGES IN SCHEMA {n} GRANT {on_tables} ON TABLES TO {u}"));
                    v.push(format!("ALTER DEFAULT PRIVILEGES IN SCHEMA {n} GRANT {on_seq} ON SEQUENCES TO {u}"));
                }
            }
            v.into_iter().map(|sql| Step { db: db.clone(), sql }).collect()
        }
    })
}

/// Base desde la que se planea: en PostgreSQL los permisos solo se ven desde dentro.
fn place(e: Engine, act: &Act) -> &str {
    match act {
        Act::Access { db, .. } if e == Engine::Postgres => db,
        _ => "",
    }
}

/// Da las órdenes de una misma base; en PostgreSQL, todas o ninguna.
pub async fn run(c: &mut Conn, steps: &[Step]) -> Res<()> {
    let tx = c.engine() == Engine::Postgres && steps.len() > 1;
    if tx {
        c.exec("BEGIN").await?;
    }
    for x in steps {
        if let Err(m) = c.exec(&x.sql).await {
            if tx {
                let _ = c.exec("ROLLBACK").await;
            }
            return Err(m);
        }
    }
    if tx { c.exec("COMMIT").await } else { Ok(()) }
}

async fn planned(app: &App, id: &str, act: &Act) -> Res<Vec<Step>> {
    let e = app.session(id).await?.cfg.engine;
    let db = place(e, act);
    with!(app, id, db, meta(db), |c| plan(c, act).await)
}

#[tauri::command]
pub async fn users(app: S<'_>, id: String) -> Res<Vec<Listed>> {
    again!(with!(app, id, "", meta(""), |c| list(c).await))
}

#[tauri::command]
pub async fn user_access(app: S<'_>, id: String, user: User) -> Res<Vec<Access>> {
    let app: &App = &app;
    let ses = app.session(&id).await?;
    if ses.cfg.engine == Engine::Mysql {
        return again!(with!(app, id, "", meta(""), |c| my_access(c, &user).await));
    }
    let mut out = vec![];
    for db in with!(app, id, "", meta(""), |c| schema::databases(c).await)? {
        // Una conexión por base, que se cierra al acabar
        let key = format!("users:{db}");
        let r: Res<Access> = async { with!(app, id, db, key, |c| pg_level(c, &user).await) }.await;
        ses.close(&key).await;
        out.push(r.unwrap_or_else(|m| Access { db, level: "custom", note: format!("no se pudo leer: {m}") }));
    }
    Ok(out)
}

/// El SQL de un cambio, con la contraseña tapada.
#[tauri::command]
pub async fn user_plan(app: S<'_>, id: String, mut act: Act) -> Res<Vec<String>> {
    if let Act::Create { password, .. } | Act::Password { password, .. } = &mut act {
        *password = "••••••".into();
    }
    Ok(planned(&app, &id, &act).await?.into_iter().map(|s| s.sql).collect())
}

#[tauri::command]
pub async fn user_apply(app: S<'_>, id: String, act: Act) -> Res<()> {
    let app: &App = &app;
    let ses = app.writable(&id).await?;
    if let Act::Drop { user } = &act {
        let me = with!(app, id, "", meta(""), |c| list(c).await)?.into_iter().any(|u| u.me && u.user == *user);
        if me {
            return Err("Es el usuario con el que has entrado: para eliminarlo, entra con otro.".into());
        }
    }
    let steps = planned(app, &id, &act).await?;
    for group in steps.chunk_by(|a, b| a.db == b.db) {
        let db = &group[0].db;
        let key = format!("users:{db}");
        let r: Res<()> = async { with!(app, id, db, key, |c| run(c, group).await) }.await;
        ses.close(&key).await;
        r?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::cfg;

    fn port(k: &str) -> Option<u16> {
        std::env::var(k).ok().map(|p| p.parse().unwrap())
    }

    #[test]
    fn patterns() {
        assert!(wild("mi\\_base", "mi_base") && !wild("mi\\_base", "mixbase") && wild("mi_base", "mixbase") && wild("app%", "app_1") && !wild("app%", "ap"));
    }

    #[tokio::test]
    async fn mysql() {
        let Some(p) = port("CASTORSIN_TEST_MYSQL") else { return };
        let mut c = Conn::open(&cfg(Engine::Mysql, p, "root", ""), "", "").await.unwrap();
        let c = &mut c;
        let user = User { name: "ana o'x\\".into(), host: "%".into() };
        let _ = c.exec(&format!("DROP USER {}", user.sql(Engine::Mysql))).await;
        c.exec("create database if not exists usr_t").await.unwrap();
        let db = "usr_t".to_string();
        let go = async |c: &mut Conn, a: Act| { let s = plan(c, &a).await.unwrap(); run(c, &s).await.unwrap_or_else(|m| panic!("{m} {s:?}")) };
        go(c, Act::Create { user: user.clone(), password: "a'b\\c".into(), admin: false }).await;
        let level = async |c: &mut Conn| my_access(c, &user).await.unwrap().into_iter().find(|a| a.db == db).unwrap().level;
        assert_eq!(level(c).await, "none");
        for (l, n) in [(Level::Read, "read"), (Level::Full, "full"), (Level::Write, "write"), (Level::None, "none"), (Level::Write, "write")] {
            go(c, Act::Access { user: user.clone(), db: db.clone(), level: l }).await;
            assert_eq!(level(c).await, n);
        }
        go(c, Act::Password { user: user.clone(), password: "otra'".into() }).await;
        assert!(Conn::open(&cfg(Engine::Mysql, p, &user.name, "usr_t"), "otra'", "").await.is_ok());
        assert!(Conn::open(&cfg(Engine::Mysql, p, &user.name, "usr_t"), "a'b\\c", "").await.is_err());
        go(c, Act::Admin { user: user.clone(), on: true }).await;
        assert!(list(c).await.unwrap().iter().any(|u| u.user == user && u.admin && !u.me));
        go(c, Act::Admin { user: user.clone(), on: false }).await;
        assert_eq!(level(c).await, "write");
        go(c, Act::Drop { user: user.clone() }).await;
        assert!(!list(c).await.unwrap().iter().any(|u| u.user == user));
        c.exec("drop database usr_t").await.unwrap();
    }

    #[tokio::test]
    async fn postgres() {
        let Some(p) = port("CASTORSIN_TEST_PG") else { return };
        let mut c = Conn::open(&cfg(Engine::Postgres, p, "postgres", "postgres"), "", "").await.unwrap();
        let _ = c.exec("drop database if exists usr_t").await;
        let _ = c.exec("drop role if exists \"Ana B\"").await;
        c.exec("create database usr_t").await.unwrap();
        let mut c = Conn::open(&cfg(Engine::Postgres, p, "postgres", "usr_t"), "", "").await.unwrap();
        let c = &mut c;
        let user = User { name: "Ana B".into(), ..Default::default() };
        let go = async |c: &mut Conn, a: Act| { let s = plan(c, &a).await.unwrap(); run(c, &s).await.unwrap_or_else(|m| panic!("{m} {s:?}")) };
        go(c, Act::Create { user: user.clone(), password: "x'\\".into(), admin: false }).await;
        for tables in [false, true] {
            if tables {
                c.exec("create table t(id serial primary key)").await.unwrap();
                c.exec("create schema otro").await.unwrap();
                c.exec("create table otro.u(a int)").await.unwrap();
            }
            for (l, n) in [(Level::Read, "read"), (Level::Full, "full"), (Level::Write, "write"), (Level::None, "none")] {
                go(c, Act::Access { user: user.clone(), db: "usr_t".into(), level: l }).await;
                assert_eq!(pg_level(c, &user).await.unwrap().level, n, "{tables}");
            }
        }
        go(c, Act::Access { user: user.clone(), db: "usr_t".into(), level: Level::Write }).await;
        c.exec("create table nueva(a int)").await.unwrap();
        assert_eq!(pg_level(c, &user).await.unwrap().level, "write", "las tablas nuevas también");
        assert!(Conn::open(&cfg(Engine::Postgres, p, "Ana B", "usr_t"), "x'\\", "").await.is_ok());
        c.exec("alter table nueva owner to \"Ana B\"").await.unwrap();
        go(c, Act::Drop { user: user.clone() }).await;
        assert!(!list(c).await.unwrap().iter().any(|u| u.user == user));
        assert_eq!(s(&c.texts("select tableowner from pg_tables where tablename = 'nueva'").await.unwrap()[0], 0), "postgres");
    }
}
