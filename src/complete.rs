//! Lo que necesita el autocompletado y lo que se puede guardar de una consulta.
use crate::{
    db::{Conn, Engine, Res},
    ddl::lit,
    meta, output, split, S,
};
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct Fk {
    cols: Vec<String>,
    schema: String,
    table: String,
    refs: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct Table {
    schema: String,
    name: String,
    view: bool,
    /// (nombre, tipo)
    cols: Vec<(String, String)>,
    fks: Vec<Fk>,
}

#[derive(Debug, Serialize)]
pub struct Catalog {
    tables: Vec<Table>,
}

const PG_USER: &str = "n.nspname NOT LIKE 'pg\\_%' AND n.nspname <> 'information_schema'";

/// Tablas, vistas, columnas y relaciones de una base, en dos lecturas.
#[tauri::command]
pub async fn completions(app: S<'_>, id: String, db: String) -> Res<Catalog> {
    with!(app, id, db, meta(&db), |c| catalog(c, &db).await)
}

pub(crate) async fn catalog(c: &mut Conn, db: &str) -> Res<Catalog> {
    let d = lit(c.engine(), db);
    let (cols, fks) = match c.engine() {
        Engine::Mysql => (
            format!("SELECT '', c.TABLE_NAME, t.TABLE_TYPE LIKE '%VIEW%', c.COLUMN_NAME, c.COLUMN_TYPE FROM information_schema.COLUMNS c JOIN information_schema.TABLES t ON t.TABLE_SCHEMA = {d} AND t.TABLE_NAME = c.TABLE_NAME WHERE c.TABLE_SCHEMA = {d} ORDER BY c.TABLE_NAME, c.ORDINAL_POSITION"),
            format!("SELECT '', TABLE_NAME, CONSTRAINT_NAME, COLUMN_NAME, REFERENCED_TABLE_SCHEMA, REFERENCED_TABLE_NAME, REFERENCED_COLUMN_NAME FROM information_schema.KEY_COLUMN_USAGE WHERE TABLE_SCHEMA = {d} AND REFERENCED_TABLE_NAME IS NOT NULL ORDER BY TABLE_NAME, CONSTRAINT_NAME, ORDINAL_POSITION"),
        ),
        Engine::Postgres => (
            format!("SELECT n.nspname, k.relname, k.relkind IN ('v','m'), a.attname, format_type(a.atttypid, a.atttypmod) FROM pg_attribute a JOIN pg_class k ON k.oid = a.attrelid JOIN pg_namespace n ON n.oid = k.relnamespace WHERE a.attnum > 0 AND NOT a.attisdropped AND k.relkind IN ('r','p','v','m','f') AND {PG_USER} ORDER BY n.nspname, k.relname, a.attnum"),
            format!("SELECT n.nspname, k.relname, x.conname, a.attname, y.nspname, f.relname, b.attname FROM pg_constraint x JOIN pg_class k ON k.oid = x.conrelid JOIN pg_namespace n ON n.oid = k.relnamespace JOIN pg_class f ON f.oid = x.confrelid JOIN pg_namespace y ON y.oid = f.relnamespace CROSS JOIN LATERAL unnest(x.conkey, x.confkey) WITH ORDINALITY j(l, r, o) JOIN pg_attribute a ON a.attrelid = x.conrelid AND a.attnum = j.l JOIN pg_attribute b ON b.attrelid = x.confrelid AND b.attnum = j.r WHERE x.contype = 'f' AND {PG_USER} ORDER BY n.nspname, k.relname, x.conname, j.o"),
        ),
        Engine::Sqlite => (
            "SELECT '', m.name, m.type = 'view', p.name, p.type FROM sqlite_master m JOIN pragma_table_info(m.name) p WHERE m.type IN ('table','view') AND m.name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY m.name, p.cid".into(),
            "SELECT '', m.name, f.id, f.\"from\", '', f.\"table\", COALESCE(f.\"to\", (SELECT name FROM pragma_table_info(f.\"table\") WHERE pk = f.seq + 1)) FROM sqlite_master m JOIN pragma_foreign_key_list(m.name) f WHERE m.type = 'table' ORDER BY m.name, f.id, f.seq".into(),
        ),
    };
    let s = |r: &[Option<String>], i: usize| r[i].clone().unwrap_or_default();
    let mut tables: Vec<Table> = vec![];
    for r in c.texts(&cols).await? {
        let (schema, name) = (s(&r, 0), s(&r, 1));
        if tables.last().map_or(true, |t| t.name != name || t.schema != schema) {
            tables.push(Table { schema, name, view: matches!(s(&r, 2).as_str(), "1" | "true"), cols: vec![], fks: vec![] });
        }
        tables.last_mut().unwrap().cols.push((s(&r, 3), s(&r, 4)));
    }
    let pos: std::collections::HashMap<_, _> = tables.iter().enumerate().map(|(i, t)| ((t.schema.clone(), t.name.clone()), i)).collect();
    let mut last = None;
    for r in c.texts(&fks).await? {
        let key = (s(&r, 0), s(&r, 1), s(&r, 2));
        let Some(&i) = pos.get(&(key.0.clone(), key.1.clone())) else { continue };
        if last.as_ref() != Some(&key) {
            tables[i].fks.push(Fk { cols: vec![], schema: s(&r, 4), table: s(&r, 5), refs: vec![] });
            last = Some(key);
        }
        let f = tables[i].fks.last_mut().unwrap();
        f.cols.push(s(&r, 3));
        f.refs.push(s(&r, 6));
    }
    Ok(Catalog { tables })
}

/// La consulta tal como se puede guardar: las que fijan contraseñas, solo hasta donde empieza la contraseña.
#[tauri::command]
pub fn redact(engine: Engine, sql: String) -> String {
    let (mut out, mut at) = (String::new(), 0);
    for (a, b) in split::split(engine, &sql) {
        if let Some(s) = output::secret(&split::keyword(&sql[a..b]), &sql[a..b]) {
            out += &sql[at..a];
            out += &s;
            at = b;
        }
    }
    out + &sql[at..]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{Config, Session};

    #[test]
    fn hides_only_the_secret_statement() {
        let q = "select 1; create user a identified by 's3c'; select 'x'";
        let r = redact(Engine::Mysql, q.into());
        assert!(!r.contains("s3c") && r.starts_with("select 1; create user a") && r.ends_with("; select 'x'"), "{r}");
        assert_eq!(redact(Engine::Postgres, "select password from u".into()), "select password from u");
    }

    async fn check(engine: &str, port: u16, user: &str, first: &str) {
        let db = "ed_cat";
        let cfg: Config = serde_json::from_value(serde_json::json!({"name": "t", "engine": engine, "host": "127.0.0.1", "port": port, "user": user, "database": first})).unwrap();
        let ses = Session::new(cfg, String::new());
        let lite = engine == "sqlite";
        let slot = ses.slot("a").await;
        let mut root = ses.ready(&slot, first).await.unwrap();
        if !lite {
            let c = &mut root.as_mut().unwrap().0;
            c.exec(&format!("DROP DATABASE IF EXISTS {db}")).await.unwrap();
            c.exec(&format!("CREATE DATABASE {db}")).await.unwrap();
        }
        let slot = ses.slot("b").await;
        let mut g = ses.ready(&slot, if lite { "" } else { db }).await.unwrap();
        let c = &mut g.as_mut().unwrap().0;
        for s in ["CREATE TABLE a (x int, y int, PRIMARY KEY (x, y))", "CREATE TABLE b (id int primary key, x int, y int, z varchar(9), FOREIGN KEY (x, y) REFERENCES a (x, y))", "CREATE VIEW v AS SELECT z FROM b"] {
            c.exec(s).await.unwrap();
        }
        let t = catalog(c, db).await.unwrap().tables;
        assert_eq!(t.iter().map(|t| (t.name.as_str(), t.view)).collect::<Vec<_>>(), [("a", false), ("b", false), ("v", true)]);
        assert_eq!(t[1].fks.len(), 1);
        assert_eq!((t[1].fks[0].cols.join(","), t[1].fks[0].refs.join(","), t[1].fks[0].table.as_str()), ("x,y".into(), "x,y".into(), "a"));
        assert_eq!(t[1].cols[3].0, "z");
        *g = None;
        if !lite {
            root.as_mut().unwrap().0.exec(&format!("DROP DATABASE {db}")).await.unwrap();
        }
    }

    #[tokio::test]
    async fn catalog_of_each_engine() {
        let f = std::env::temp_dir().join(format!("castorsin-{}.db", uuid::Uuid::new_v4()));
        std::fs::File::create(&f).unwrap();
        check("sqlite", 0, "", f.to_str().unwrap()).await;
        let _ = std::fs::remove_file(f);
        let port = |k: &str| std::env::var(k).ok().and_then(|p| p.parse().ok());
        if let Some(p) = port("CASTORSIN_TEST_MYSQL") {
            check("mysql", p, "root", "").await;
        }
        if let Some(p) = port("CASTORSIN_TEST_PG") {
            check("postgres", p, "postgres", "postgres").await;
        }
    }
}
