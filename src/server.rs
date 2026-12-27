//! Procesos del servidor y mantenimiento de tablas.
use crate::{
    db::{Conn, Engine, Res},
    ddl::{lit, qualified},
    schema::{self, TableRef},
    App, S,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Proc {
    pub id: u64,
    pub user: String,
    pub host: String,
    pub db: String,
    /// Qué está haciendo, tal como lo dice el servidor.
    pub state: String,
    pub sql: String,
    /// Segundos en ese estado.
    pub secs: Option<i64>,
    /// run, idle o tx (sin hacer nada, con una transacción abierta).
    pub what: &'static str,
    /// Procesos a los que espera.
    pub waits: Vec<u64>,
    /// La abrió esta misma aplicación.
    pub own: bool,
}

fn s(r: &[Option<String>], i: usize) -> String {
    r.get(i).cloned().flatten().unwrap_or_default()
}

pub async fn processes(c: &mut Conn) -> Res<Vec<Proc>> {
    let mut out = vec![];
    if c.engine() == Engine::Postgres {
        // pg_blocking_pids llegó con la 9.6, y con ella wait_event
        let q = |block: &str, wait: &str| {
            format!("SELECT a.pid, coalesce(a.usename::text, ''), coalesce(a.client_addr::text, 'local'), coalesce(a.datname::text, ''), coalesce(a.state, ''), coalesce(a.query, ''), floor(extract(epoch FROM now() - coalesce(CASE WHEN a.state = 'active' THEN a.query_start ELSE a.state_change END, a.backend_start)))::bigint, {block}, {wait} FROM pg_stat_activity a WHERE a.datname IS NOT NULL AND a.pid <> pg_backend_pid() ORDER BY 7 DESC")
        };
        let r = match c.texts(&q("array_to_string(pg_blocking_pids(a.pid), ',')", "coalesce(a.wait_event_type, '')")).await {
            Ok(r) => r,
            Err(_) => c.texts(&q("''", "CASE WHEN a.waiting THEN 'Lock' ELSE '' END")).await?,
        };
        for r in r {
            let state = s(&r, 4);
            out.push(Proc {
                id: s(&r, 0).parse().unwrap_or(0),
                user: s(&r, 1),
                host: s(&r, 2),
                db: s(&r, 3),
                sql: s(&r, 5),
                secs: s(&r, 6).parse().ok(),
                what: if state.starts_with("idle in transaction") { "tx" } else if state == "idle" || state.is_empty() { "idle" } else { "run" },
                waits: s(&r, 7).split(',').filter_map(|x| x.parse().ok()).collect(),
                state: if s(&r, 8) == "Lock" { "Espera un bloqueo".into() } else { state },
                own: false,
            });
        }
        return Ok(out);
    }
    let me = s(&c.texts("SELECT CONNECTION_ID()").await?[0], 0);
    let list = c.texts("SHOW FULL PROCESSLIST").await?;
    // Con transacción abierta y sin hacer nada: es lo que suele bloquear a los demás
    let open: Vec<String> = c.texts("SELECT trx_mysql_thread_id FROM information_schema.INNODB_TRX").await.unwrap_or_default().iter().map(|r| s(r, 0)).collect();
    let mut waits = vec![];
    // Cada versión lo cuenta en un sitio; el que no exista, se salta
    let old = "SELECT r.trx_mysql_thread_id, b.trx_mysql_thread_id FROM information_schema.INNODB_LOCK_WAITS w JOIN information_schema.INNODB_TRX r ON r.trx_id = w.requesting_trx_id JOIN information_schema.INNODB_TRX b ON b.trx_id = w.blocking_trx_id";
    let new = "SELECT r.trx_mysql_thread_id, b.trx_mysql_thread_id FROM performance_schema.data_lock_waits w JOIN information_schema.INNODB_TRX r ON r.trx_id = w.REQUESTING_ENGINE_TRANSACTION_ID JOIN information_schema.INNODB_TRX b ON b.trx_id = w.BLOCKING_ENGINE_TRANSACTION_ID";
    if list.iter().any(|r| s(r, 4) != "Sleep" && s(r, 0) != me) {
        match c.texts(new).await {
            Ok(r) => waits.extend(r),
            Err(_) => waits.extend(c.texts(old).await.unwrap_or_default()),
        }
        if list.iter().any(|r| s(r, 6).contains("metadata lock")) {
            waits.extend(c.texts("SELECT waiting_pid, blocking_pid FROM sys.schema_table_lock_waits").await.unwrap_or_default());
        }
    }
    for r in list.iter().filter(|r| s(r, 0) != me && s(r, 4) != "Daemon") {
        let id = s(r, 0);
        let mut w: Vec<u64> = waits.iter().filter(|x| s(x, 0) == id && s(x, 1) != id).filter_map(|x| s(x, 1).parse().ok()).collect();
        w.sort_unstable();
        w.dedup();
        out.push(Proc {
            what: if s(r, 4) != "Sleep" { "run" } else if open.contains(&id) { "tx" } else { "idle" },
            id: id.parse().unwrap_or(0),
            user: s(r, 1),
            host: s(r, 2),
            db: s(r, 3),
            state: s(r, 6),
            sql: s(r, 7),
            secs: s(r, 5).parse().ok(),
            waits: w,
            own: false,
        });
    }
    out.sort_by_key(|p| std::cmp::Reverse(p.secs));
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Care {
    Check,
    Optimize,
    Analyze,
    Repair,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Cared {
    pub name: String,
    pub ok: bool,
    pub text: String,
}

/// Una tabla. En SQLite, compactar es cosa del archivo entero y no de cada tabla.
pub async fn care(c: &mut Conn, t: &TableRef, op: Care) -> Res<Cared> {
    let e = c.engine();
    let q = qualified(e, t);
    let done = |ok: bool, text: &str| Ok(Cared { name: t.name.clone(), ok, text: text.into() });
    let sql = match (e, op) {
        (Engine::Mysql, _) => {
            let kw = match op { Care::Check => "CHECK", Care::Optimize => "OPTIMIZE", Care::Analyze => "ANALYZE", Care::Repair => "REPAIR" };
            // Devuelven filas: (tabla, orden, clase de mensaje, mensaje)
            let r = c.texts(&format!("{kw} TABLE {q}")).await?;
            let bad: Vec<String> = r.iter().filter(|r| ["error", "warning"].contains(&s(r, 2).to_lowercase().as_str())).map(|r| s(r, 3)).collect();
            if r.iter().any(|r| s(r, 3).contains("doesn't support")) {
                return done(true, if op == Care::Repair { "No lo necesita: su motor se repara solo al arrancar" } else { "Su motor no admite esta operación" });
            }
            return if bad.is_empty() { done(true, "") } else { done(false, &bad.join(" ")) };
        }
        (Engine::Postgres, Care::Optimize) => format!("VACUUM (FULL, ANALYZE) {q}"),
        (_, Care::Analyze) => format!("ANALYZE {q}"),
        (_, Care::Repair) => format!("REINDEX {}{q}", if e == Engine::Sqlite { "" } else { "TABLE " }),
        (Engine::Postgres, Care::Check) => return Err("PostgreSQL no tiene una revisión de tablas sin instalar una extensión.".into()),
        (Engine::Sqlite, Care::Check) => {
            let r = c.texts(&format!("PRAGMA integrity_check({})", lit(e, &t.name))).await?;
            let bad: Vec<String> = r.iter().map(|r| s(r, 0)).filter(|x| x != "ok").collect();
            let lost = c.texts(&format!("PRAGMA foreign_key_check({})", lit(e, &t.name))).await?.len();
            return if !bad.is_empty() {
                done(false, &bad.join(" "))
            } else if lost > 0 {
                done(false, &format!("{lost} filas apuntan a un registro que no existe"))
            } else {
                done(true, "")
            };
        }
        (Engine::Sqlite, Care::Optimize) => "VACUUM".into(),
    };
    c.exec(&sql).await?;
    done(true, "")
}

#[tauri::command]
pub async fn procs(app: S<'_>, id: String) -> Res<Vec<Proc>> {
    let mut l = again!(with!(app, id, "", "procs", |c| processes(c).await))?;
    let own = app.session(&id).await?.pids().await;
    for p in &mut l {
        p.own = own.contains(&p.id);
    }
    Ok(l)
}

/// Detiene lo que ejecuta un proceso o, con `close`, cierra su conexión.
#[tauri::command]
pub async fn proc_kill(app: S<'_>, id: String, pid: u64, close: bool) -> Res<()> {
    app.writable(&id).await?;
    with!(app, id, "", "procs", |c| {
        if c.engine() == Engine::Mysql {
            return c.exec(&format!("KILL {}{pid}", if close { "" } else { "QUERY " })).await;
        }
        let r = c.texts(&format!("SELECT pg_{}_backend({pid})", if close { "terminate" } else { "cancel" })).await?;
        if s(&r[0], 0) == "true" { Ok(()) } else { Err("Ese proceso ya había terminado.".into()) }
    })
}

/// Sin tablas, todas las de la base.
#[tauri::command]
pub async fn maintain(app: S<'_>, win: tauri::Window, id: String, job: String, db: String, tables: Vec<TableRef>, op: Care) -> Res<Vec<Cared>> {
    let app: &App = &app;
    let ses = app.writable(&id).await?;
    let slot = ses.slot(&job).await;
    let r = with!(app, id, db, job, |c| {
        let e = c.engine();
        let mut list = tables;
        if list.is_empty() {
            list = schema::objects(c, &db).await?.into_iter().filter(|o| !o.view && o.note != "externa").map(|o| TableRef { db: db.clone(), schema: o.schema, name: o.name }).collect();
        }
        if e == Engine::Sqlite && op == Care::Optimize {
            list.truncate(1);
        }
        let mut out = vec![];
        for (i, t) in list.iter().enumerate() {
            let _ = tauri::Emitter::emit(&win, "care", serde_json::json!({ "job": job, "done": i, "total": list.len(), "name": t.name }));
            let r = care(c, t, op).await;
            if slot.stopped() {
                break;
            }
            out.push(r.unwrap_or_else(|m| Cared { name: t.name.clone(), ok: false, text: m }));
        }
        if slot.stopped() { Err("Detenido.".into()) } else { Ok(out) }
    });
    ses.close(&job).await;
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{db::Session, tests::cfg};

    async fn waits(e: Engine, port: &str, user: &str, db: &str) {
        let Some(p) = std::env::var(port).ok().map(|p| p.parse().unwrap()) else { return };
        let ses = Session::new(cfg(e, p, user, db), String::new());
        let (a, b, m) = (ses.slot("a").await, ses.slot("b").await, ses.slot("m").await);
        let (mut a, mut m) = (ses.ready(&a, db).await.unwrap(), ses.ready(&m, db).await.unwrap());
        let (a, m) = (&mut a.as_mut().unwrap().0, &mut m.as_mut().unwrap().0);
        for q in ["drop table if exists espera", "create table espera(a int primary key, b int)", "insert into espera values (1, 1)", "begin", "update espera set b = 2 where a = 1"] {
            a.exec(q).await.unwrap();
        }
        let mut gb = ses.ready(&b, db).await.unwrap();
        let cb = &mut gb.as_mut().unwrap().0;
        let blocked = cb.exec("update espera set b = 3 where a = 1");
        let look = async {
            for _ in 0..40 {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                let l = processes(m).await.unwrap();
                if let Some(p) = l.iter().find(|p| !p.waits.is_empty()) {
                    let by = l.iter().find(|x| x.id == p.waits[0]).unwrap();
                    assert!(p.sql.contains("b = 3") && by.what == "tx" && p.what == "run", "{p:?} {by:?}");
                    a.exec("rollback").await.unwrap();
                    return;
                }
            }
            panic!("nadie espera");
        };
        let (r, _) = tokio::join!(blocked, look);
        r.unwrap();
        assert!(ses.pids().await.len() == 3);
        let t = TableRef { db: db.into(), schema: if e == Engine::Postgres { "public".into() } else { String::new() }, name: "espera".into() };
        for op in [Care::Check, Care::Optimize, Care::Analyze, Care::Repair] {
            let r = care(m, &t, op).await;
            assert!(r.as_ref().is_ok_and(|r| r.ok) || (e, op) == (Engine::Postgres, Care::Check), "{op:?} {r:?}");
        }
        m.exec("drop table espera").await.unwrap();
    }

    #[tokio::test]
    async fn mysql() {
        let Some(p) = std::env::var("CASTORSIN_TEST_MYSQL").ok().map(|p| p.parse().unwrap()) else { return };
        let mut c = Conn::open(&cfg(Engine::Mysql, p, "root", ""), "", "").await.unwrap();
        c.exec("create database if not exists srv_t").await.unwrap();
        waits(Engine::Mysql, "CASTORSIN_TEST_MYSQL", "root", "srv_t").await;
        c.exec("drop database srv_t").await.unwrap();
    }

    #[tokio::test]
    async fn postgres() {
        waits(Engine::Postgres, "CASTORSIN_TEST_PG", "postgres", "postgres").await;
    }

    #[tokio::test]
    async fn sqlite() {
        let f = std::env::temp_dir().join(format!("beavon-{}.db", uuid::Uuid::new_v4()));
        std::fs::File::create(&f).unwrap();
        let mut c = Conn::open(&cfg(Engine::Sqlite, 0, "", f.to_str().unwrap()), "", "").await.unwrap();
        for q in ["pragma foreign_keys = off", "create table a(id integer primary key)", "create table b(a_id int references a(id))", "insert into b values (9)"] {
            c.exec(q).await.unwrap();
        }
        let t = |n: &str| TableRef { db: "main".into(), name: n.into(), ..Default::default() };
        assert!(care(&mut c, &t("a"), Care::Check).await.unwrap().ok);
        assert!(!care(&mut c, &t("b"), Care::Check).await.unwrap().ok);
        for op in [Care::Optimize, Care::Analyze, Care::Repair] {
            assert!(care(&mut c, &t("b"), op).await.unwrap().ok);
        }
    }
}
