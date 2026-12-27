//! Lo que necesita el editor SQL alrededor de una consulta: sus parámetros y de qué tabla sale cada columna del resultado.
use crate::{
    db::{Conn, Engine, Res},
    ddl::{lit, RowChange},
    meta,
    schema::{self, Column, TableRef},
    split, write_rows, S,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Una tabla del resultado cuyas filas se pueden identificar y, por tanto, cambiar.
#[derive(Debug, Serialize)]
pub struct Source {
    pub table: TableRef,
    pub columns: Vec<Column>,
    pub key: Vec<String>,
    /// Para cada columna del resultado, el campo de esta tabla que enseña.
    pub names: Vec<Option<String>>,
}

/// `from`: tabla y campo de cada columna, como los dio el servidor.
pub async fn sources(c: &mut Conn, db: &str, from: &[Option<(String, String)>]) -> Res<Vec<Source>> {
    let e = c.engine();
    let mut at: Vec<Option<(TableRef, String)>> = vec![];
    if e == Engine::Postgres {
        // Llegan como número de tabla y de columna
        let ids: Vec<String> = from.iter().flatten().filter(|x| x.0.parse::<u32>().is_ok() && x.1.parse::<i16>().is_ok()).map(|x| format!("({}, {})", x.0, x.1)).collect();
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let r = c.texts(&format!("SELECT a.attrelid, a.attnum, n.nspname, k.relname, a.attname FROM pg_attribute a JOIN pg_class k ON k.oid = a.attrelid JOIN pg_namespace n ON n.oid = k.relnamespace WHERE (a.attrelid, a.attnum) IN ({}) AND n.nspname NOT LIKE 'pg\\_%' AND n.nspname <> 'information_schema'", ids.join(", "))).await?;
        let get = |r: &[Option<String>], i: usize| r[i].clone().unwrap_or_default();
        for f in from {
            at.push(f.as_ref().and_then(|f| r.iter().find(|r| get(r, 0) == f.0 && get(r, 1) == f.1)).map(|r| (TableRef { db: db.into(), schema: get(r, 2), name: get(r, 3) }, get(r, 4))));
        }
    } else {
        for f in from {
            at.push(f.as_ref().map(|(t, n)| {
                let (d, t) = if e == Engine::Mysql { t.split_once('.').unwrap_or((db, t)) } else { (db, t.as_str()) };
                (TableRef { db: d.into(), schema: String::new(), name: t.into() }, n.clone())
            }));
        }
    }
    let same = |a: &TableRef, b: &TableRef| (&a.db, &a.schema, &a.name) == (&b.db, &b.schema, &b.name);
    let mut tables: Vec<TableRef> = vec![];
    for (t, _) in at.iter().flatten() {
        if !tables.iter().any(|x| same(x, t)) {
            tables.push(t.clone());
        }
    }
    let mut out = vec![];
    for t in tables {
        let names: Vec<Option<String>> = at.iter().map(|x| x.as_ref().filter(|x| same(&x.0, &t)).map(|x| x.1.clone())).collect();
        // Un campo repetido puede venir de unir la tabla consigo misma: no se sabría qué fila es
        let twice = names.iter().flatten().any(|n| names.iter().flatten().filter(|m| *m == n).count() > 1);
        if twice {
            continue;
        }
        let Ok(info) = schema::table(c, &t).await else { continue };
        // El rowid de SQLite no está en el resultado: hace falta una clave que se vea
        let key = schema::key_of(e, &info.columns, &info.indexes);
        if !info.view && !key.is_empty() && key.iter().all(|k| names.iter().flatten().any(|n| n == k)) {
            out.push(Source { table: t, columns: info.columns, key, names });
        }
    }
    Ok(out)
}

/// Cambios hechos sobre un resultado, agrupados por tabla.
#[derive(Debug, Deserialize)]
pub struct Group {
    pub table: TableRef,
    pub changes: Vec<RowChange>,
}

/// Guarda todo o nada. Si la persona tiene una transacción abierta, los cambios quedan dentro de ella.
pub async fn save(c: &mut Conn, groups: &[Group]) -> Res<bool> {
    let open = c.in_tx() || c.engine() == Engine::Mysql && c.texts("SELECT @@autocommit").await?[0][0].as_deref() == Some("0");
    let (start, end, back) = if open { ("SAVEPOINT beavon", "RELEASE SAVEPOINT beavon", "ROLLBACK TO SAVEPOINT beavon") } else { ("BEGIN", "COMMIT", "ROLLBACK") };
    c.exec(start).await?;
    for g in groups {
        if let Err(m) = write_rows(c, &g.table, &g.changes).await {
            let _ = c.exec(back).await;
            return Err(m);
        }
    }
    c.exec(end).await?;
    Ok(open)
}

#[tauri::command]
pub async fn result_sources(app: S<'_>, id: String, db: String, from: Vec<Option<(String, String)>>) -> Res<Vec<Source>> {
    again!(with!(app, id, db, meta(&db), |c| sources(c, &db, &from).await))
}

/// Devuelve si los cambios quedaron pendientes de un COMMIT de la persona.
#[tauri::command]
pub async fn result_save(app: S<'_>, id: String, tab: String, db: String, groups: Vec<Group>) -> Res<bool> {
    app.writable(&id).await?;
    with!(app, id, db, tab, |c| save(c, &groups).await)
}

/// Parámetros `:nombre` de lo que se va a ejecutar, sin repetir y en su orden.
#[tauri::command]
pub fn sql_params(engine: Engine, sql: String, cursor: Option<usize>) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for (a, b) in split::pick(engine, &sql, cursor) {
        for p in split::params(engine, &sql[a..b]) {
            let n = sql[a..b][p.at + 1..p.end].to_string();
            if !out.contains(&n) {
                out.push(n);
            }
        }
    }
    out
}

/// La consulta con los valores puestos. `None` es NULL. Con `cursor`, solo la sentencia que hay debajo.
#[tauri::command]
pub fn bind_sql(engine: Engine, sql: String, cursor: Option<usize>, values: HashMap<String, Option<String>>) -> String {
    let (mut out, mut last) = (String::new(), 0);
    let picked = split::pick(engine, &sql, cursor);
    let (from, to) = if cursor.is_some() { picked.first().copied().unwrap_or((0, sql.len())) } else { (0, sql.len()) };
    last += from;
    for (a, b) in picked {
        for p in split::params(engine, &sql[a..b]) {
            let Some(v) = values.get(&sql[a..b][p.at + 1..p.end]) else { continue };
            out += &sql[last..a + p.at];
            out += &match v {
                None => "NULL".into(),
                // MySQL no admite un texto en LIMIT
                Some(v) if p.count && !v.trim().is_empty() && v.trim().bytes().all(|c| c.is_ascii_digit()) => v.trim().to_string(),
                Some(v) => lit(engine, v),
            };
            last = a + p.end;
        }
    }
    out + &sql[last..to]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{db::Cell, tests::cfg};

    #[test]
    fn params() {
        let v = |l: &[(&str, Option<&str>)]| l.iter().map(|(k, v)| (k.to_string(), v.map(String::from))).collect::<HashMap<_, _>>();
        let q = "select ':no', a::text, b[1:n] from t -- :tampoco\nwhere a = :uno and b = :dos or a=:uno limit :n";
        assert_eq!(sql_params(Engine::Postgres, q.into(), None), ["uno", "dos", "n"]);
        assert_eq!(bind_sql(Engine::Postgres, "select :a; select :b, :a".into(), Some(14), v(&[("a", Some("O'x")), ("b", None)])), "select NULL, 'O''x'");
        assert_eq!(bind_sql(Engine::Mysql, "select :a; select 1 limit :n, :n;".into(), None, v(&[("a", Some("5")), ("n", Some("5"))])), "select '5'; select 1 limit 5, 5;");
        assert_eq!(sql_params(Engine::Mysql, "set @a := 1; select '10:30', a:b".into(), None), Vec::<String>::new());
        assert_eq!(sql_params(Engine::Mysql, "delimiter $$\ncreate procedure p() begin x: loop leave x; end loop; select :a; end$$".into(), None), Vec::<String>::new());
    }

    async fn tour(e: Engine, port: &str, user: &str, db: &str) {
        let p = match std::env::var(port) { Ok(p) => p.parse().unwrap(), _ if e == Engine::Sqlite => 0, _ => return };
        let mut c = Conn::open(&cfg(e, p, user, db), "", "").await.unwrap();
        let c = &mut c;
        for q in ["drop table if exists res_p", "drop table if exists res_c", "create table res_c(id int primary key, nombre varchar(20))", "create table res_p(id int primary key, c_id int, total int)", "insert into res_c values (1, 'Ana'), (2, 'Luis')", "insert into res_p values (10, 1, 5), (11, 2, 6)"] {
            c.exec(q).await.unwrap();
        }
        let base = if e == Engine::Sqlite { "main" } else { db };
        let from = async |c: &mut Conn, q: &str| { let r = c.run(q, 9).await.unwrap(); let f: Vec<_> = r.columns.iter().map(|k| k.from.clone()).collect(); (r, f) };
        let (r, f) = from(c, "select p.id, p.total as t, c.id as cid, c.nombre as quien, p.total * 2 as doble from res_p p join res_c c on c.id = p.c_id order by p.id").await;
        let s = sources(c, base, &f).await.unwrap();
        assert_eq!(s.len(), 2, "{f:?}");
        assert_eq!(s[1].names, [None, None, Some("id".into()), Some("nombre".into()), None]);
        let set = |k: &Cell, n: &str, v: &str| vec![RowChange::Update { key: vec![("id".into(), k.clone())], set: vec![(n.into(), Cell::Text(v.into()))] }];
        let g = |a: &str, b: &str| vec![Group { table: s[0].table.clone(), changes: set(&r.rows[0][0], "total", a) }, Group { table: s[1].table.clone(), changes: set(&r.rows[0][2], b, "Eva") }];
        assert!(!save(c, &g("9", "nombre")).await.unwrap());
        assert!(save(c, &g("77", "no_existe")).await.is_err());
        let (r2, _) = from(c, "select total, nombre from res_p p join res_c c on c.id = p.c_id where p.id = 10").await;
        assert_eq!((r2.rows[0][0].text().unwrap(), r2.rows[0][1].text().unwrap()), ("9".to_string(), "Eva".to_string()));
        // Dentro de una transacción abierta se puede deshacer
        c.exec("BEGIN").await.unwrap();
        assert!(save(c, &g("50", "nombre")).await.unwrap() && c.in_tx());
        c.exec("ROLLBACK").await.unwrap();
        assert_eq!(c.texts("select total from res_p where id = 10").await.unwrap()[0][0].as_deref(), Some("9"));
        for q in ["select nombre from res_c", "select a.id, b.id, a.nombre from res_c a, res_c b", "select count(*) from res_c", "select id + 1 as id, nombre from res_c"] {
            let (_, f) = from(c, q).await;
            assert!(sources(c, base, &f).await.unwrap().is_empty(), "{q} {f:?}");
        }
        for q in ["drop table res_p", "drop table res_c"] {
            c.exec(q).await.unwrap();
        }
    }

    #[tokio::test]
    async fn engines() {
        let f = std::env::temp_dir().join(format!("beavon-{}.db", uuid::Uuid::new_v4()));
        std::fs::File::create(&f).unwrap();
        tour(Engine::Sqlite, "-", "", f.to_str().unwrap()).await;
        tour(Engine::Postgres, "CASTORSIN_TEST_PG", "postgres", "postgres").await;
        if let Ok(p) = std::env::var("CASTORSIN_TEST_MYSQL") {
            let mut c = Conn::open(&cfg(Engine::Mysql, p.parse().unwrap(), "root", ""), "", "").await.unwrap();
            c.exec("create database if not exists res_t").await.unwrap();
            tour(Engine::Mysql, "CASTORSIN_TEST_MYSQL", "root", "res_t").await;
            c.exec("drop database res_t").await.unwrap();
        }
    }
}
