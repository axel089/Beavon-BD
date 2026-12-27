//! Cuánto ocupa cada tabla y cada base de datos, y los nombres de todas para el buscador de la barra lateral.
use crate::{
    db::{Conn, Engine, Res},
    ddl::lit,
    App, S,
};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Default, Serialize)]
pub struct Table {
    db: String,
    schema: String,
    name: String,
    view: bool,
    bytes: Option<u64>,
}

#[derive(Debug, Default, Serialize)]
pub struct Weight {
    tables: Vec<Table>,
    /// Total de cada base de datos, con lo que el motor guarda aparte de las tablas.
    dbs: BTreeMap<String, u64>,
}

/// shortcut: SQLite solo sabe lo que ocupa cada tabla leyendo el archivo entero; por encima de 1 GB no se pide.
const BIG: u64 = 1 << 30;

/// `db` vacía: todo el servidor. PostgreSQL solo ve las tablas de la base conectada, así que ahí da los totales.
async fn read(c: &mut Conn, db: &str) -> Res<Weight> {
    let (all, mut out) = (db.is_empty(), Weight::default());
    let sql = match c.engine() {
        Engine::Mysql => {
            if !all {
                // MySQL 8 recuerda los tamaños un día entero; preguntarlos de nuevo en todo el servidor sería lento
                let _ = c.exec("SET SESSION information_schema_stats_expiry = 0").await;
            }
            let only = if all { "TABLE_SCHEMA NOT IN ('information_schema','performance_schema')".into() } else { format!("TABLE_SCHEMA = {}", lit(Engine::Mysql, db)) };
            format!("SELECT TABLE_SCHEMA, '', TABLE_NAME, TABLE_TYPE LIKE '%VIEW%', DATA_LENGTH + INDEX_LENGTH FROM information_schema.TABLES WHERE {only} AND TABLE_TYPE <> 'SEQUENCE' ORDER BY 1, 3")
        }
        Engine::Postgres => {
            let which = if all { "NOT datistemplate AND datallowconn" } else { "datname = current_database()" };
            for r in c.texts(&format!("SELECT datname, pg_database_size(oid) FROM pg_database WHERE {which} AND has_database_privilege(oid, 'CONNECT')")).await? {
                out.dbs.insert(r[0].clone().unwrap_or_default(), num(&r[1]).unwrap_or(0));
            }
            if all {
                return Ok(out);
            }
            "SELECT current_database(), n.nspname, c.relname, c.relkind IN ('v','m'), CASE c.relkind WHEN 'v' THEN NULL WHEN 'f' THEN NULL WHEN 'p' THEN (SELECT sum(pg_total_relation_size(i.inhrelid)) FROM pg_inherits i WHERE i.inhparent = c.oid) ELSE pg_total_relation_size(c.oid) END FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind IN ('r','p','v','m','f') AND n.nspname NOT LIKE 'pg\\_%' AND n.nspname <> 'information_schema' ORDER BY n.nspname = 'public' DESC, 2, 3".into()
        }
        Engine::Sqlite => {
            let r = c.texts("SELECT page_count * page_size FROM pragma_page_count, pragma_page_size").await?;
            let total = r.first().and_then(|r| num(&r[0])).unwrap_or(0);
            out.dbs.insert("main".into(), total);
            let bytes = if total > BIG { "NULL" } else { "sum(s.pgsize)" };
            let join = if total > BIG { "" } else { " LEFT JOIN sqlite_master p ON p.tbl_name = m.name AND p.type IN ('table','index') LEFT JOIN (SELECT name, pgsize FROM dbstat WHERE aggregate = TRUE) s ON s.name = p.name" };
            format!("SELECT 'main', '', m.name, m.type = 'view', {bytes} FROM sqlite_master m{join} WHERE m.type IN ('table','view') AND m.name NOT LIKE 'sqlite\\_%' ESCAPE '\\' GROUP BY m.name ORDER BY m.name")
        }
    };
    for r in c.texts(&sql).await? {
        let s = |i: usize| r[i].clone().unwrap_or_default();
        let t = Table { db: s(0), schema: s(1), name: s(2), view: matches!(s(3).as_str(), "1" | "t" | "true"), bytes: num(&r[4]) };
        if c.engine() == Engine::Mysql {
            *out.dbs.entry(t.db.clone()).or_default() += t.bytes.unwrap_or(0);
        }
        out.tables.push(t);
    }
    Ok(out)
}

fn num(v: &Option<String>) -> Option<u64> {
    v.as_ref()?.split('.').next()?.parse().ok()
}

/// En una conexión propia que se cierra al terminar: no hace esperar a nada ni deja abiertas cientos.
#[tauri::command]
pub async fn weight(app: S<'_>, id: String, db: String) -> Res<Weight> {
    let app: &App = &app;
    let ses = app.session(&id).await?;
    let key = format!("weight:{db}");
    let r = async {
        let slot = ses.slot(&key).await;
        let mut g = ses.ready(&slot, &db).await?;
        read(&mut g.as_mut().unwrap().0, &db).await
    }
    .await;
    ses.close(&key).await;
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::cfg;

    async fn check(c: &mut Conn, db: &str, idx: &str) {
        for s in ["CREATE TABLE peso (id int PRIMARY KEY, t varchar(300))", "CREATE TABLE vacio (id int)", "CREATE VIEW v_peso AS SELECT id FROM peso", idx] {
            c.exec(s).await.unwrap();
        }
        let vals = |a: usize| (a..a + 1000).map(|i| format!("({i}, '{}')", "x".repeat(250))).collect::<Vec<_>>().join(",");
        for i in 0..3 {
            c.exec(&format!("INSERT INTO peso VALUES {}", vals(i * 1000))).await.unwrap();
        }
        if c.engine() == Engine::Mysql {
            c.texts("ANALYZE TABLE peso").await.unwrap();
        }
        let w = read(c, db).await.unwrap();
        let of = |n: &str| w.tables.iter().find(|t| t.name == n).unwrap();
        assert_eq!(w.tables.len(), 3, "{w:?}");
        assert!(of("peso").bytes.unwrap() > 750_000, "{w:?}");
        assert!(of("vacio").bytes.unwrap() < 100_000 && of("v_peso").view && of("v_peso").bytes.is_none(), "{w:?}");
        assert!(w.dbs[db] >= of("peso").bytes.unwrap(), "{w:?}");
    }

    #[tokio::test]
    async fn weight_of_each_engine() {
        let f = std::env::temp_dir().join(format!("castorsin-peso-{}.db", uuid::Uuid::new_v4()));
        std::fs::File::create(&f).unwrap();
        let mut c = Conn::open(&cfg(Engine::Sqlite, 0, "", &f.to_string_lossy()), "", "main").await.unwrap();
        check(&mut c, "main", "CREATE INDEX ix_peso ON peso (t)").await;
        drop(c);
        let _ = std::fs::remove_file(&f);
        for (e, var, user, home) in [(Engine::Mysql, "CASTORSIN_TEST_MYSQL", "root", "mysql"), (Engine::Postgres, "CASTORSIN_TEST_PG", "postgres", "postgres")] {
            let Ok(port) = std::env::var(var) else { continue };
            let k = cfg(e, port.parse().unwrap(), user, home);
            let mut root = Conn::open(&k, "", home).await.unwrap();
            let _ = root.exec("DROP DATABASE IF EXISTS t_peso").await;
            root.exec("CREATE DATABASE t_peso").await.unwrap();
            let mut c = Conn::open(&k, "", "t_peso").await.unwrap();
            check(&mut c, "t_peso", "CREATE INDEX ix_peso ON peso (id)").await;
            let all = read(&mut root, "").await.unwrap();
            assert!(all.dbs["t_peso"] > 0 && all.tables.is_empty() == (e == Engine::Postgres), "{e:?}");
            drop(c);
            let _ = root.exec("DROP DATABASE t_peso").await;
        }
    }
}
